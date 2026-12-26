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

/// Shared bounds for the read-only IPv4 lease snapshot.
pub mod dhcp_limits {
    pub const MAX_RESPONSE_BYTES: usize = 3 * 1024 * 1024;
    pub const MAX_LEASES: usize = 4096;
    pub const MAX_HOSTNAME_BYTES: usize = 255;
    pub const MAX_CLIENT_ID_BYTES: usize = 512;
    /// Largest timestamp representable by a JavaScript Date, in seconds.
    pub const MAX_DATE_SECS: i64 = 8_640_000_000_000;
}

pub mod disk_limits {
    pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
    pub const MAX_ITEMS: usize = 2048;
    pub const MAX_PATH_BYTES: usize = 4096;
    pub const MAX_NAME_BYTES: usize = 255;
}
