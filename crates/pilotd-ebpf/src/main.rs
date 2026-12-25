#![no_std]
#![no_main]

use aya_ebpf::bindings::TC_ACT_OK;
use aya_ebpf::macros::{classifier, map};
use aya_ebpf::maps::PerCpuHashMap;
use aya_ebpf::programs::TcContext;
use pilotd_ebpf_common::{FlowKey, FlowStats, MAX_FLOW_KEYS};

#[map]
static FLOW_MAP: PerCpuHashMap<FlowKey, FlowStats> =
    PerCpuHashMap::with_max_entries(MAX_FLOW_KEYS, 0);

#[classifier]
pub fn pilotd_tc_stub(_ctx: TcContext) -> i32 {
    let _ = &FLOW_MAP;
    TC_ACT_OK
}

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
