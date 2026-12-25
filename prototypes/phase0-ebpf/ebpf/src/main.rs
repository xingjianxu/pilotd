#![no_std]
#![no_main]

use aya_ebpf::bindings::TC_ACT_OK;
use aya_ebpf::macros::{classifier, map};
use aya_ebpf::maps::PerCpuHashMap;
use aya_ebpf::programs::TcContext;
use pilotd_ebpf_common_p0::{
    FlowKey, FlowStats, HOOK_LAN_EGRESS, HOOK_LAN_INGRESS, HOOK_WAN_EGRESS, HOOK_WAN_INGRESS,
    MAX_FLOW_KEYS,
};

#[map]
static FLOW_MAP: PerCpuHashMap<FlowKey, FlowStats> =
    PerCpuHashMap::with_max_entries(MAX_FLOW_KEYS, 0);

const ETH_HLEN: usize = 14;
const ETH_P_IP: u16 = 0x0800;
const ETH_P_IPV6: u16 = 0x86DD;
const ETH_P_8021Q: u16 = 0x8100;
const ETH_P_8021AD: u16 = 0x88A8;

#[inline(always)]
fn account(ctx: &TcContext, hook_id: u8) -> Result<(), ()> {
    let mut off = ETH_HLEN;
    let eth_proto_bytes: [u8; 2] = ctx.load(12).map_err(|_| ())?;
    let mut eth_proto = u16::from_be_bytes(eth_proto_bytes);
    let mut vlan_tagged = 0u8;

    if eth_proto == ETH_P_8021Q || eth_proto == ETH_P_8021AD {
        let inner: [u8; 2] = ctx.load(16).map_err(|_| ())?;
        eth_proto = u16::from_be_bytes(inner);
        off += 4;
        vlan_tagged = 1;
    }

    let mut key = FlowKey {
        hook_id,
        ip_version: 0,
        proto: 0,
        vlan_tagged,
        mark: unsafe { (*ctx.skb.skb).mark },
        src_ip: [0u8; 16],
        dst_ip: [0u8; 16],
    };

    if eth_proto == ETH_P_IP {
        key.ip_version = 4;
        key.proto = ctx.load(off + 9).map_err(|_| ())?;
        let src: [u8; 4] = ctx.load(off + 12).map_err(|_| ())?;
        let dst: [u8; 4] = ctx.load(off + 16).map_err(|_| ())?;
        key.src_ip[12..16].copy_from_slice(&src);
        key.dst_ip[12..16].copy_from_slice(&dst);
    } else if eth_proto == ETH_P_IPV6 {
        key.ip_version = 6;
        key.proto = ctx.load(off + 6).map_err(|_| ())?;
        key.src_ip = ctx.load(off + 8).map_err(|_| ())?;
        key.dst_ip = ctx.load(off + 24).map_err(|_| ())?;
    } else {
        return Ok(());
    }

    let pkt_len = ctx.len() as u64;
    if let Some(stats) = FLOW_MAP.get_ptr_mut(&key) {
        unsafe {
            (*stats).packets += 1;
            (*stats).bytes += pkt_len;
        }
    } else {
        let _ = FLOW_MAP.insert(
            &key,
            &FlowStats {
                packets: 1,
                bytes: pkt_len,
            },
            0,
        );
    }
    Ok(())
}

#[classifier]
pub fn lan_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_LAN_INGRESS);
    TC_ACT_OK
}

#[classifier]
pub fn lan_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_LAN_EGRESS);
    TC_ACT_OK
}

#[classifier]
pub fn wan_ingress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_INGRESS);
    TC_ACT_OK
}

#[classifier]
pub fn wan_egress(ctx: TcContext) -> i32 {
    let _ = account(&ctx, HOOK_WAN_EGRESS);
    TC_ACT_OK
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
