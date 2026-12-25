pub const PROTOCOL_VERSION: u32 = 1;
pub const MIN_SUPPORTED_PROTOCOL_VERSION: u32 = 1;
pub const MAX_SUPPORTED_PROTOCOL_VERSION: u32 = 1;

pub const SESSION_ID_LEN: usize = 16;
pub const MAX_LOSS_PPM: u32 = 1_000_000;
pub const MAX_CPU_DETAIL_CORES: usize = 4096;

pub fn is_cpu_detail_metric(metric_id: &str) -> bool {
    matches!(
        metric_id,
        "sys.cpu.utilization"
            | "sys.cpu.softirq_pct"
            | "sys.cpu.iowait_pct"
            | "sys.softirq.net_rx_rate"
            | "sys.softirq.net_tx_rate"
    )
}

pub fn is_per_core_cpu_metric(metric_id: &str, cpu: &str) -> bool {
    is_cpu_detail_metric(metric_id)
        && cpu
            .strip_prefix("cpu")
            .is_some_and(|index| index.parse::<u32>().is_ok())
}

pub const META_NODE_ID: &str = "x-node-id";
pub const META_CONN_ID: &str = "x-conn-id";
pub const META_AUTHORIZATION: &str = "authorization";

pub const FILE_DESCRIPTOR_SET: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/pilotd_descriptor.bin"));

#[allow(clippy::result_large_err)]
pub mod v1 {
    tonic::include_proto!("pilotd.v1");
}

pub mod validate;
