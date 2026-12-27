#![no_std]
#![no_main]

use aya_ebpf::bindings::TC_ACT_UNSPEC;
use aya_ebpf::macros::{cgroup_skb, classifier, map};
use aya_ebpf::maps::{Array, LruPerCpuHashMap, PerCpuArray, PerCpuHashMap, RingBuf};
use aya_ebpf::programs::{SkBuffContext, TcContext};
use pilotd_ebpf_common::{
    CgroupFlowKey, CgroupMetaStats, DomainEvent, FlowKey, FlowStats, TcMetaStats, ENCRYPTED_DNS,
    HOOK_CGROUP_EGRESS, HOOK_CGROUP_INGRESS, HOOK_FORWARD_UPLOAD, HOOK_LAN_EGRESS,
    HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS, MAX_CGROUP_KEYS, MAX_EVIDENCE_BYTES,
    MAX_FLOW_KEYS, QUIC,
};

#[map]
static FLOW_MAP: LruPerCpuHashMap<FlowKey, FlowStats> =
    LruPerCpuHashMap::with_max_entries(MAX_FLOW_KEYS, 0);

#[map]
static DOMAIN_ENABLED: Array<u32> = Array::with_max_entries(1, 0);

#[map]
static DOMAIN_EVENTS: RingBuf = RingBuf::with_byte_size(512 * 1024, 0);

#[map]
static TC_META: PerCpuArray<TcMetaStats> = PerCpuArray::with_max_entries(1, 0);

#[map]
static CGROUP_FLOW_MAP: PerCpuHashMap<CgroupFlowKey, FlowStats> =
    PerCpuHashMap::with_max_entries(MAX_CGROUP_KEYS, 0);

#[map]
static CGROUP_META: PerCpuArray<CgroupMetaStats> = PerCpuArray::with_max_entries(1, 0);

#[no_mangle]
static PILOTD_CGROUP_ID: u64 = 0;

#[no_mangle]
static PILOTD_PATHS: u32 = 0;

const ETH_HLEN: usize = 14;
const ETH_P_IP: u16 = 0x0800;
const ETH_P_IPV6: u16 = 0x86DD;
const ETH_P_8021Q: u16 = 0x8100;
const ETH_P_8021AD: u16 = 0x88A8;

#[inline(always)]
fn bump_meta(field: u8) {
    if let Some(meta) = TC_META.get_ptr_mut(0) {
        unsafe {
            match field {
                0 => (*meta).insert_failed += 1,
                1 => (*meta).non_ip_packets += 1,
                2 => (*meta).parse_errors += 1,
                3 => (*meta).vlan_packets += 1,
                4 => (*meta).evidence_drops += 1,
                _ => {}
            }
        }
    }
}

#[inline(always)]
fn account(ctx: &TcContext, hook_id: u8, ppp: bool) -> Result<(), ()> {
    // The PPP netdevice exposes the IP packet before encapsulation / after
    // decapsulation. Never guess its framing from bytes in an Ethernet address.
    let mut off = if ppp { 0 } else { ETH_HLEN };
    let mut eth_proto = if ppp {
        u16::from_be(unsafe { (*ctx.skb.skb).protocol } as u16)
    } else {
        u16::from_be(ctx.load::<u16>(12).map_err(|_| bump_meta(2))?)
    };
    let mut vlan_tagged = 0u8;

    if !ppp && (eth_proto == ETH_P_8021Q || eth_proto == ETH_P_8021AD) {
        let inner: [u8; 2] = ctx.load(off + 2).map_err(|_| {
            bump_meta(2);
        })?;
        eth_proto = u16::from_be_bytes(inner);
        off += 4;
        vlan_tagged = 1;
        if eth_proto == ETH_P_8021Q || eth_proto == ETH_P_8021AD {
            let inner2: [u8; 2] = ctx.load(off + 2).map_err(|_| {
                bump_meta(2);
            })?;
            eth_proto = u16::from_be_bytes(inner2);
            off += 4;
        }
        bump_meta(3);
    }

    let mut key = FlowKey {
        hook_id,
        ip_version: 0,
        proto: 0,
        vlan_tagged,
        // Records packet skb->mark (fwmark) only; independent from conntrack mark (ctmark).
        ifindex: unsafe { (*ctx.skb.skb).ifindex },
        transport: 0,
        path_ifindex: 0,
        mark: unsafe { (*ctx.skb.skb).mark },
        src_ip: [0u8; 16],
        dst_ip: [0u8; 16],
    };

    if eth_proto == ETH_P_IP {
        key.ip_version = 4;
        key.proto = ctx.load(off + 9).map_err(|_| {
            bump_meta(2);
        })?;
        let src: [u8; 4] = ctx.load(off + 12).map_err(|_| {
            bump_meta(2);
        })?;
        let dst: [u8; 4] = ctx.load(off + 16).map_err(|_| {
            bump_meta(2);
        })?;
        key.src_ip[12..16].copy_from_slice(&src);
        key.dst_ip[12..16].copy_from_slice(&dst);
    } else if eth_proto == ETH_P_IPV6 {
        key.ip_version = 6;
        key.proto = ctx.load(off + 6).map_err(|_| {
            bump_meta(2);
        })?;
        key.src_ip = ctx.load(off + 8).map_err(|_| {
            bump_meta(2);
        })?;
        key.dst_ip = ctx.load(off + 24).map_err(|_| {
            bump_meta(2);
        })?;
    } else {
        bump_meta(1);
        return Ok(());
    }

    if matches!(hook_id, HOOK_LAN_INGRESS | HOOK_LAN_EGRESS)
        && matches!(key.proto, 6 | 17)
        && DOMAIN_ENABLED.get(0).copied() == Some(1)
    {
        let _ = observe(ctx, off, &mut key);
    }
    let pkt_len = ctx.len() as u64;
    if unsafe { core::ptr::read_volatile(&PILOTD_PATHS) } != 0 {
        let input = unsafe { (*ctx.skb.skb).ingress_ifindex };
        if hook_id == HOOK_LAN_EGRESS && input != key.ifindex {
            key.path_ifindex = input;
        }
        if hook_id == HOOK_LAN_INGRESS {
            remember(ctx, off, key);
        } else if matches!(hook_id, HOOK_WAN_EGRESS | HOOK_LAN_EGRESS)
            && input != 0
            && input != key.ifindex
        {
            correlate(ctx, off, &key, input);
        }
    }
    count(key, pkt_len);
    Ok(())
}

// Routing normally runs synchronously on the receiving CPU. Keep only the
// most recent LAN packet, without changing skb fields or retaining payload.
// An intervening packet, CPU migration or changed fingerprint loses evidence.
#[repr(C)]
struct Pending {
    at: u64,
    key: FlowKey,
    len: u32,
    ip_len: u32,
    signature: u64,
}

#[map]
static PENDING: PerCpuArray<Pending> = PerCpuArray::with_max_entries(1, 0);

// Source address, source port, TTL and checksums can change during SNAT.
#[inline(always)]
fn signature(ctx: &TcContext, off: usize, key: &FlowKey) -> Option<u64> {
    let (l4, id) = if key.ip_version == 4 {
        let ihl = (ctx.load::<u8>(off).ok()? & 15) as usize * 4;
        if ihl < 20 || u16::from_be(ctx.load::<u16>(off + 6).ok()?) & 0x3fff != 0 {
            return None;
        }
        (off + ihl, ctx.load::<u16>(off + 4).ok()?)
    } else {
        (off + 40, ctx.load::<u16>(off + 2).ok()?)
    };
    let discriminator = match key.proto {
        6 => ctx.load::<u32>(l4 + 4).ok()?,
        17 => ctx.load::<u16>(l4 + 4).ok()? as u32,
        _ => return None,
    };
    Some(
        ((id as u64) << 48) | ((ctx.load::<u16>(l4 + 2).ok()? as u64) << 32) | discriminator as u64,
    )
}

#[inline(always)]
fn remember(ctx: &TcContext, off: usize, key: FlowKey) {
    let Some(p) = PENDING.get_ptr_mut(0) else {
        return;
    };
    unsafe {
        (*p).at = 0;
    }
    let Some(sig) = signature(ctx, off, &key) else {
        return;
    };
    unsafe {
        (*p).key = key;
        (*p).len = ctx.len();
        (*p).ip_len = ctx.len().saturating_sub(off as u32);
        (*p).signature = sig;
        (*p).at = aya_ebpf::helpers::bpf_ktime_get_ns();
    }
}

#[inline(always)]
fn correlate(ctx: &TcContext, off: usize, key: &FlowKey, input: u32) {
    let Some(p) = PENDING.get_ptr_mut(0) else {
        return;
    };
    let (at, mut original, len, ip_len, sig) = unsafe {
        let at = (*p).at;
        (*p).at = 0;
        (at, (*p).key, (*p).len, (*p).ip_len, (*p).signature)
    };
    if at == 0
        || unsafe { aya_ebpf::helpers::bpf_ktime_get_ns() }.wrapping_sub(at) > 1_000_000
        || original.ifindex != input
        || original.ip_version != key.ip_version
        || original.proto != key.proto
        || original.dst_ip != key.dst_ip
        // Match IP lengths across Ethernet/PPP, but count the original LAN bytes.
        || ip_len != ctx.len().saturating_sub(off as u32)
        || (key.ip_version == 6 && original.src_ip != key.src_ip)
        || signature(ctx, off, key) != Some(sig)
    {
        return;
    }
    original.hook_id = HOOK_FORWARD_UPLOAD;
    original.path_ifindex = key.ifindex;
    count(original, len as u64);
}

#[inline(always)]
fn count(key: FlowKey, pkt_len: u64) {
    if let Some(stats) = FLOW_MAP.get_ptr_mut(&key) {
        unsafe {
            (*stats).packets += 1;
            (*stats).bytes += pkt_len;
        }
    } else if FLOW_MAP
        .insert(
            &key,
            &FlowStats {
                packets: 1,
                bytes: pkt_len,
            },
            0,
        )
        .is_err()
    {
        bump_meta(0);
    }
}

// Copy only a DNS response or the first TLS ClientHello record. Never steer traffic.
#[inline(always)]
fn observe(ctx: &TcContext, ip: usize, key: &mut FlowKey) -> Result<(), i64> {
    let l4 = if key.ip_version == 4 {
        let ihl = (ctx.load::<u8>(ip)? & 15) as usize * 4;
        if ihl < 20 || u16::from_be(ctx.load::<u16>(ip + 6)?) & 0x3fff != 0 {
            return Ok(());
        }
        ip + ihl
    } else {
        ip + 40
    };
    let upload = key.hook_id == HOOK_LAN_INGRESS;
    let remote = u16::from_be(ctx.load::<u16>(l4 + if upload { 2 } else { 0 })?);
    if remote == 853 {
        key.transport = ENCRYPTED_DNS;
        return Ok(());
    }
    let (offset, len) = if key.proto == 17 {
        if remote == 443 {
            key.transport = QUIC;
        }
        if upload || remote != 53 || ctx.load::<u8>(l4 + 10)? & 0x80 == 0 {
            return Ok(());
        }
        let udp = u16::from_be(ctx.load::<u16>(l4 + 4)?) as usize;
        if udp < 20 {
            return Ok(());
        }
        (l4 + 8, udp - 8)
    } else {
        if !upload {
            return Ok(());
        }
        let hdr = (ctx.load::<u8>(l4 + 12)? >> 4) as usize * 4;
        let start = l4 + hdr;
        if hdr < 20
            || ctx.load::<u8>(start)? != 22
            || ctx.load::<u8>(start + 1)? != 3
            || ctx.load::<u8>(start + 5)? != 1
        {
            return Ok(());
        }
        (
            start,
            5 + u16::from_be(ctx.load::<u16>(start + 3)?) as usize,
        )
    };
    if len > MAX_EVIDENCE_BYTES {
        return Ok(());
    }
    let Some(mut entry) = DOMAIN_EVENTS.reserve::<DomainEvent>(0) else {
        bump_meta(4);
        return Ok(());
    };
    // The verifier tracks this reservation until exactly one submit/discard.
    let dst = entry.as_mut_ptr();
    unsafe {
        (*dst).key = *key;
        (*dst).len = len as u32;
        (*dst).time_ns = aya_ebpf::helpers::bpf_ktime_get_ns();
        if aya_ebpf::helpers::bpf_skb_load_bytes(
            ctx.skb.skb.cast(),
            offset as u32,
            core::ptr::addr_of_mut!((*dst).payload).cast(),
            len as u32,
        ) != 0
        {
            entry.discard(0);
            return Ok(());
        }
    }
    entry.submit(0);
    Ok(())
}

#[classifier]
pub fn pilotd_tc_lan_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_LAN_INGRESS, false);
    TC_ACT_UNSPEC
}

#[classifier]
pub fn pilotd_tc_lan_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_LAN_EGRESS, false);
    TC_ACT_UNSPEC
}

#[classifier]
pub fn pilotd_tc_wan_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_INGRESS, false);
    TC_ACT_UNSPEC
}

#[classifier]
pub fn pilotd_tc_wan_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_EGRESS, false);
    TC_ACT_UNSPEC
}

#[classifier]
pub fn pilotd_tc_ppp_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_INGRESS, true);
    TC_ACT_UNSPEC
}

#[classifier]
pub fn pilotd_tc_ppp_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_EGRESS, true);
    TC_ACT_UNSPEC
}

#[inline(always)]
fn bump_cg_meta(field: u8) {
    if let Some(meta) = CGROUP_META.get_ptr_mut(0) {
        unsafe {
            match field {
                0 => (*meta).insert_failed += 1,
                1 => (*meta).parse_errors += 1,
                _ => {}
            }
        }
    }
}

#[inline(always)]
fn account_cgroup(ctx: &SkBuffContext, direction: u8) -> Result<(), ()> {
    let first: u8 = ctx.load(0).map_err(|_| {
        bump_cg_meta(1);
    })?;
    let ip_version = first >> 4;
    let proto: u8 = match ip_version {
        4 => ctx.load(9).map_err(|_| {
            bump_cg_meta(1);
        })?,
        6 => ctx.load(6).map_err(|_| {
            bump_cg_meta(1);
        })?,
        _ => return Ok(()),
    };
    let cgroup_id = unsafe { core::ptr::read_volatile(&PILOTD_CGROUP_ID) };
    let key = CgroupFlowKey {
        cgroup_id,
        direction,
        ip_version,
        proto,
        _pad: [0u8; 5],
    };
    let pkt_len = ctx.len() as u64;
    if let Some(stats) = CGROUP_FLOW_MAP.get_ptr_mut(&key) {
        unsafe {
            (*stats).packets += 1;
            (*stats).bytes += pkt_len;
        }
    } else if CGROUP_FLOW_MAP
        .insert(
            &key,
            &FlowStats {
                packets: 1,
                bytes: pkt_len,
            },
            0,
        )
        .is_err()
    {
        bump_cg_meta(0);
    }
    Ok(())
}

#[cgroup_skb]
pub fn pilotd_cgroup_ingress(ctx: SkBuffContext) -> i32 {
    let _ = account_cgroup(&ctx, HOOK_CGROUP_INGRESS);
    1
}

#[cgroup_skb]
pub fn pilotd_cgroup_egress(ctx: SkBuffContext) -> i32 {
    let _ = account_cgroup(&ctx, HOOK_CGROUP_EGRESS);
    1
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
