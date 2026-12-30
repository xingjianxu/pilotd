pub mod conntrack;
mod dae;
mod disk_io;
pub mod domain_attr;
pub mod ebpf_net;
pub mod lan_clients;
pub mod mock_flow;
pub mod net_if;
pub mod probe;
pub mod sys;

use std::{future::Future, pin::Pin, time::Instant};

use pilotd_proto::v1::{
    CoverageState, DataQuality, Label, MetricKind, MetricSample, MetricUnit, ModuleCapability,
    ModuleState, TopologySnapshot,
};
use thiserror::Error;

use crate::source::SystemSources;

pub use conntrack::ConntrackCollector;
pub use dae::DaeCollector;
pub use domain_attr::DomainAttrCollector;
pub use ebpf_net::EbpfNetCollector;
pub use lan_clients::LanClientsCollector;
pub use net_if::NetIfCollector;
pub use probe::ProbeCollector;
pub use sys::SysCollector;

pub mod metrics {
    pub const SYS_CPU_UTILIZATION: &str = "sys.cpu.utilization";
    pub const SYS_CPU_SOFTIRQ_PCT: &str = "sys.cpu.softirq_pct";
    pub const SYS_CPU_IOWAIT_PCT: &str = "sys.cpu.iowait_pct";
    pub const SYS_SOFTIRQ_NET_RX_RATE: &str = "sys.softirq.net_rx_rate";
    pub const SYS_SOFTIRQ_NET_TX_RATE: &str = "sys.softirq.net_tx_rate";
    pub const SYS_MEM_TOTAL_BYTES: &str = "sys.mem.total_bytes";
    pub const SYS_MEM_AVAILABLE_BYTES: &str = "sys.mem.available_bytes";
    pub const SYS_MEM_USED_BYTES: &str = "sys.mem.used_bytes";
    pub const SYS_MEM_USED_PCT: &str = "sys.mem.used_pct";
    pub const SYS_SWAP_TOTAL_BYTES: &str = "sys.swap.total_bytes";
    pub const SYS_SWAP_USED_BYTES: &str = "sys.swap.used_bytes";
    pub const SYS_LOAD_1M: &str = "sys.load.1m";
    pub const SYS_LOAD_5M: &str = "sys.load.5m";
    pub const SYS_LOAD_15M: &str = "sys.load.15m";
    pub const SYS_TEMP_MILLICELSIUS: &str = "sys.temp.millicelsius";
    pub const SYS_HWMON_FAN_RPM: &str = "sys.hwmon.fan_rpm";
    pub const SYS_HWMON_TEMP_LIMIT_MILLICELSIUS: &str = "sys.hwmon.temp_limit_millicelsius";
    pub const SYS_HWMON_FAN_LIMIT_RPM: &str = "sys.hwmon.fan_limit_rpm";
    pub const SYS_HWMON_ALARM: &str = "sys.hwmon.alarm";
    pub const SYS_SYSTEMD_UNIT_STATE: &str = "sys.systemd.unit_state";

    pub const NET_IF_RX_BYTES_RATE: &str = "net_if.rx_bytes_rate";
    pub const NET_IF_TX_BYTES_RATE: &str = "net_if.tx_bytes_rate";
    pub const NET_IF_RX_PACKETS_RATE: &str = "net_if.rx_packets_rate";
    pub const NET_IF_TX_PACKETS_RATE: &str = "net_if.tx_packets_rate";
    pub const NET_IF_RX_DROPPED: &str = "net_if.rx_dropped";
    pub const NET_IF_TX_DROPPED: &str = "net_if.tx_dropped";
    pub const NET_IF_RX_ERRORS: &str = "net_if.rx_errors";
    pub const NET_IF_TX_ERRORS: &str = "net_if.tx_errors";
    pub const NET_IF_OPERSTATE: &str = "net_if.operstate";
    pub const NET_IF_PPPOE_UPTIME_SECS: &str = "net_if.pppoe.uptime_secs";

    pub const PROBE_RTT_MS: &str = "probe.rtt_ms";
    pub const PROBE_JITTER_MS: &str = "probe.jitter_ms";
    pub const PROBE_LOSS_PPM: &str = "probe.loss_ppm";
    pub const PROBE_SENT: &str = "probe.sent";
    pub const PROBE_LOST: &str = "probe.lost";
    pub const PROBE_DNS_DURATION_MS: &str = "probe.dns_duration_ms";

    pub const CONNTRACK_COUNT: &str = "conntrack.count";
    pub const CONNTRACK_MAX: &str = "conntrack.max";
    pub const CONNTRACK_UTILIZATION_PCT: &str = "conntrack.utilization_pct";
    pub const CONNTRACK_INSERT_FAILED: &str = "conntrack.insert_failed";
    pub const CONNTRACK_DROP: &str = "conntrack.drop";
    pub const CONNTRACK_EARLY_DROP: &str = "conntrack.early_drop";

    pub const EBPF_TC_TRAFFIC_BYTES: &str = "ebpf.tc.traffic_bytes";
    pub const EBPF_CGROUP_TRAFFIC_BYTES: &str = "ebpf.cgroup.traffic_bytes";
    pub const EBPF_MAP_ENTRIES_USED: &str = "ebpf.map.entries_used";
    pub const EBPF_MAP_ENTRIES_MAX: &str = "ebpf.map.entries_max";
    pub const EBPF_MAP_INSERT_FAILED: &str = "ebpf.map.insert_failed";
    pub const EBPF_MAP_EVICTIONS: &str = "ebpf.map.evictions";
    pub const EBPF_COUNTER_RESETS: &str = "ebpf.counter_resets";

    pub const LAN_CLIENTS_UPLOAD_BYTES_DELTA: &str = "lan_clients.upload_bytes_delta";
    pub const LAN_CLIENTS_DOWNLOAD_BYTES_DELTA: &str = "lan_clients.download_bytes_delta";

    pub const DOMAIN_ATTR_TRAFFIC_BYTES_DELTA: &str = "domain_attr.traffic_bytes_delta";
    pub const DOMAIN_ATTR_ATTRIBUTION_COVERAGE: &str = "domain_attr.attribution_coverage";
}

#[derive(Debug, Error)]
pub enum CollectorError {
    #[error("collector source error: {0}")]
    Source(#[from] crate::source::SourceError),
    #[error("collector configuration error: {0}")]
    Config(String),
    #[error("collector failure: {0}")]
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct CollectorMeta {
    pub module_id: &'static str,
    pub min_interval_ms: u32,
    pub default_interval_ms: u32,
    pub supports_details: bool,
    pub required_caps: u64,
}

#[derive(Debug, Clone)]
pub struct EffectiveModuleConfig {
    pub enabled: bool,
    pub interval_ms: u32,
    pub topology_every_n: u32,
    pub include_details: bool,
    pub probe_targets: Vec<String>,
}

pub struct InitContext {
    pub sources: SystemSources,
    pub cap_eff_mask: u64,
    pub systemd_units: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct CollectContext {
    pub collected_at_ms: i64,
    pub now: Instant,
    pub expected_interval_ms: u64,
    pub include_details: bool,
}

#[derive(Debug, Clone)]
pub struct CollectOutput {
    pub samples: Vec<MetricSample>,
    pub topologies: Vec<TopologySnapshot>,
    pub peer_windows: Vec<pilotd_proto::v1::LanPeerWindow>,
    pub state: ModuleState,
    pub coverage: CoverageState,
    pub reason: String,
    pub map_entries_used: u64,
    pub map_entries_max: u64,
    pub map_evictions: u64,
    pub kernel_ring_drops: u64,
}

impl CollectOutput {
    pub fn ok(samples: Vec<MetricSample>) -> Self {
        Self {
            samples,
            peer_windows: Vec::new(),
            topologies: Vec::new(),
            state: ModuleState::Ok,
            coverage: CoverageState::Full,
            reason: String::new(),
            map_entries_used: 0,
            map_entries_max: 0,
            map_evictions: 0,
            kernel_ring_drops: 0,
        }
    }

    pub fn degraded(samples: Vec<MetricSample>, reason: String) -> Self {
        Self {
            samples,
            peer_windows: Vec::new(),
            topologies: Vec::new(),
            state: ModuleState::Degraded,
            coverage: CoverageState::Partial,
            reason,
            map_entries_used: 0,
            map_entries_max: 0,
            map_evictions: 0,
            kernel_ring_drops: 0,
        }
    }

    pub fn with_topologies(mut self, topologies: Vec<TopologySnapshot>) -> Self {
        self.topologies = topologies;
        self
    }

    pub fn with_map_stats(
        mut self,
        entries_used: u64,
        entries_max: u64,
        evictions: u64,
        kernel_ring_drops: u64,
    ) -> Self {
        self.map_entries_used = entries_used;
        self.map_entries_max = entries_max;
        self.map_evictions = evictions;
        self.kernel_ring_drops = kernel_ring_drops;
        self
    }
}

pub type AsyncCollection =
    Pin<Box<dyn Future<Output = Result<CollectOutput, CollectorError>> + Send>>;

pub trait Collector: Send + 'static {
    fn meta(&self) -> CollectorMeta;
    fn init(&mut self, ctx: &InitContext) -> ModuleCapability;
    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError>;
    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError>;
    /// Async collectors own the tick inputs and bound their I/O. Dropping
    /// the future stops the tick on cancellation or a change to its targets.
    fn collect_async(&mut self, _ctx: &CollectContext) -> Option<AsyncCollection> {
        None
    }
    fn shutdown(&mut self);
}

pub(crate) fn label(key: &str, value: impl Into<String>) -> Label {
    Label {
        key: key.to_string(),
        value: value.into(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_sample(
    collected_at_ms: i64,
    metric_id: &str,
    unit: MetricUnit,
    kind: MetricKind,
    labels: Vec<Label>,
    covered_duration_ms: Option<u64>,
    quality: DataQuality,
    coverage: CoverageState,
    value: Option<pilotd_proto::v1::metric_sample::Value>,
) -> MetricSample {
    MetricSample {
        collected_at_ms,
        metric_id: metric_id.to_string(),
        unit: unit as i32,
        kind: kind as i32,
        labels,
        covered_duration_ms,
        quality: quality as i32,
        coverage: coverage as i32,
        value,
    }
}
