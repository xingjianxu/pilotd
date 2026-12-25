#![no_std]
#![no_main]

use aya_ebpf::bindings::TC_ACT_OK;
use aya_ebpf::macros::{cgroup_skb, classifier, map};
use aya_ebpf::maps::{PerCpuArray, PerCpuHashMap};
use aya_ebpf::programs::{SkBuffContext, TcContext};
use pilotd_ebpf_common::{
    CgroupFlowKey, CgroupMetaStats, FlowKey, FlowStats, TcMetaStats, HOOK_CGROUP_EGRESS,
    HOOK_CGROUP_INGRESS, HOOK_LAN_EGRESS, HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS,
    MAX_CGROUP_KEYS, MAX_FLOW_KEYS,
};

#[map]
static FLOW_MAP: PerCpuHashMap<FlowKey, FlowStats> =
    PerCpuHashMap::with_max_entries(MAX_FLOW_KEYS, 0);

#[map]
static TC_META: PerCpuArray<TcMetaStats> = PerCpuArray::with_max_entries(1, 0);

#[map]
static CGROUP_FLOW_MAP: PerCpuHashMap<CgroupFlowKey, FlowStats> =
    PerCpuHashMap::with_max_entries(MAX_CGROUP_KEYS, 0);

#[map]
static CGROUP_META: PerCpuArray<CgroupMetaStats> = PerCpuArray::with_max_entries(1, 0);

#[no_mangle]
static PILOTD_CGROUP_ID: u64 = 0;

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
                _ => {}
            }
        }
    }
}

#[inline(always)]
fn account(ctx: &TcContext, hook_id: u8) -> Result<(), ()> {
    let mut off = ETH_HLEN;
    let eth_proto_bytes: [u8; 2] = ctx.load(12).map_err(|_| {
        bump_meta(2);
    })?;
    let mut eth_proto = u16::from_be_bytes(eth_proto_bytes);
    let mut vlan_tagged = 0u8;

    if eth_proto == ETH_P_8021Q || eth_proto == ETH_P_8021AD {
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

    let pkt_len = ctx.len() as u64;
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
    Ok(())
}

#[classifier]
pub fn pilotd_tc_lan_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_LAN_INGRESS);
    TC_ACT_OK
}

#[classifier]
pub fn pilotd_tc_lan_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_LAN_EGRESS);
    TC_ACT_OK
}

#[classifier]
pub fn pilotd_tc_wan_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_INGRESS);
    TC_ACT_OK
}

#[classifier]
pub fn pilotd_tc_wan_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_EGRESS);
    TC_ACT_OK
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
