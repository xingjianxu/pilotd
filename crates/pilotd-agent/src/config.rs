use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("failed to parse config TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
    #[serde(default)]
    pub node: NodeConfig,
    pub hub: HubLinkConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub systemd: SystemdConfig,
    #[serde(default)]
    pub process: ProcessConfig,
    #[serde(default)]
    pub dae: DaeConfig,
    #[serde(default)]
    pub packages: pilotd_packages::Policy,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub probe: ProbeConfig,
    #[serde(default)]
    pub ebpf: EbpfConfig,
    #[serde(default)]
    pub collector: CollectorSection,
    #[serde(default)]
    pub transport: TransportBufferConfig,
    #[serde(default)]
    pub runtime: RuntimeConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaeConfig {
    /// None discovers the local API, true uses an explicitly trusted endpoint,
    /// false forbids both discovery and monitoring.
    pub enabled: Option<bool>,
    pub address: SocketAddr,
    pub token_file: Option<PathBuf>,
    pub allow_details: bool,
    // Derived from the local process/service policies, never a TOML option.
    #[serde(skip)]
    pub(crate) process_policy: Option<SystemdConfig>,
}

impl Default for DaeConfig {
    fn default() -> Self {
        Self {
            enabled: None,
            address: SocketAddr::from((Ipv4Addr::LOCALHOST, 9527)),
            token_file: None,
            allow_details: false,
            process_policy: None,
        }
    }
}

impl DaeConfig {
    pub(crate) fn has_local_address(&self) -> bool {
        self.address.ip().is_loopback() && self.address.port() != 0
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeConfig {
    #[serde(default = "default_probe_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_probe_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_probe_count_per_cycle")]
    pub count_per_cycle: u32,
    #[serde(default = "default_probe_max_targets")]
    pub max_targets: usize,
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            max_concurrency: default_probe_max_concurrency(),
            timeout_ms: default_probe_timeout_ms(),
            count_per_cycle: default_probe_count_per_cycle(),
            max_targets: default_probe_max_targets(),
        }
    }
}

fn default_probe_max_concurrency() -> usize {
    4
}
fn default_probe_timeout_ms() -> u64 {
    1_000
}
fn default_probe_count_per_cycle() -> u32 {
    3
}
fn default_probe_max_targets() -> usize {
    16
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EbpfConfig {
    /// Explicit [ebpf] sections opt in to auto-discovery separately.
    #[serde(default)]
    pub auto_detect: bool,
    #[serde(default)]
    pub obj_path: Option<PathBuf>,
    #[serde(default)]
    pub tc_lan_ifaces: Vec<String>,
    #[serde(default)]
    pub tc_wan_ifaces: Vec<String>,
    #[serde(default)]
    pub cgroup_paths: Vec<String>,
    #[serde(default = "default_ebpf_max_map_entries")]
    pub max_map_entries: u32,
    #[serde(default = "default_ebpf_max_map_bytes")]
    pub max_map_bytes: u64,
    #[serde(default)]
    pub software_offload_active: Option<bool>,
}

impl Default for EbpfConfig {
    fn default() -> Self {
        Self {
            auto_detect: true,
            obj_path: None,
            tc_lan_ifaces: Vec::new(),
            tc_wan_ifaces: Vec::new(),
            cgroup_paths: Vec::new(),
            max_map_entries: default_ebpf_max_map_entries(),
            max_map_bytes: default_ebpf_max_map_bytes(),
            software_offload_active: None,
        }
    }
}

impl EbpfConfig {
    /// Return true when LAN traffic is seen from the client rather than the router.
    pub(crate) fn resolve_sources(&mut self) -> bool {
        if !cfg!(feature = "ebpf") {
            return false;
        }
        self.obj_path
            .get_or_insert_with(|| "/usr/lib/pilotd/pilotd-ebpf.o".into());
        if !self.auto_detect {
            return false;
        }
        if self.cgroup_paths.is_empty() && Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            self.cgroup_paths.push("/sys/fs/cgroup/system.slice".into());
        }
        if !self.tc_lan_ifaces.is_empty() || !self.tc_wan_ifaces.is_empty() {
            return false;
        }
        crate::source::tc_discovery::detect(self)
    }
}

fn default_ebpf_max_map_entries() -> u32 {
    pilotd_ebpf_common::MAX_FLOW_KEYS
}

fn default_ebpf_max_map_bytes() -> u64 {
    16 * 1024 * 1024
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportBufferConfig {
    #[serde(default = "default_flush_window_ms")]
    pub flush_window_ms: u64,
    #[serde(default = "default_max_samples_per_batch")]
    pub max_samples_per_batch: usize,
    #[serde(default = "default_max_batch_bytes")]
    pub max_batch_bytes: usize,
    #[serde(default = "default_ring_buffer_bytes")]
    pub ring_buffer_bytes: usize,
    #[serde(default = "default_max_buffered_batches")]
    pub max_buffered_batches: usize,
    #[serde(default = "default_max_in_flight_batches")]
    pub max_in_flight_batches: u32,
    #[serde(default = "default_max_in_flight_bytes")]
    pub max_in_flight_bytes: u64,
    #[serde(default = "default_backfill_max_batches_per_sec")]
    pub backfill_max_batches_per_sec: u32,
    #[serde(default = "default_reconnect_backoff_min_ms")]
    pub reconnect_backoff_min_ms: u64,
    #[serde(default = "default_reconnect_backoff_max_ms")]
    pub reconnect_backoff_max_ms: u64,
}

impl Default for TransportBufferConfig {
    fn default() -> Self {
        Self {
            flush_window_ms: default_flush_window_ms(),
            max_samples_per_batch: default_max_samples_per_batch(),
            max_batch_bytes: default_max_batch_bytes(),
            ring_buffer_bytes: default_ring_buffer_bytes(),
            max_buffered_batches: default_max_buffered_batches(),
            max_in_flight_batches: default_max_in_flight_batches(),
            max_in_flight_bytes: default_max_in_flight_bytes(),
            backfill_max_batches_per_sec: default_backfill_max_batches_per_sec(),
            reconnect_backoff_min_ms: default_reconnect_backoff_min_ms(),
            reconnect_backoff_max_ms: default_reconnect_backoff_max_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    #[serde(default = "default_node_id")]
    pub node_id: String,
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            node_id: default_node_id(),
            state_dir: default_state_dir(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HubLinkConfig {
    pub transport: String,
    #[serde(default)]
    pub uds_path: Option<PathBuf>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub ca_cert: Option<PathBuf>,
    #[serde(default)]
    pub server_name: Option<String>,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default = "default_keepalive_secs")]
    pub http2_keepalive_secs: u64,
    #[serde(default = "default_keepalive_timeout_secs")]
    pub http2_keepalive_timeout_secs: u64,
}

impl HubLinkConfig {
    pub(crate) fn remote_uri(&self) -> Result<tonic::transport::Uri, String> {
        let scheme = match self.transport.as_str() {
            "http" => {
                if self.ca_cert.is_some() || self.server_name.is_some() {
                    return Err("hub.ca_cert and hub.server_name require transport = 'tls'".into());
                }
                "http"
            }
            "tls" => "https",
            _ => return Err("expected a remote Hub transport".into()),
        };
        self.url
            .as_deref()
            .and_then(|url| url.parse::<tonic::transport::Uri>().ok())
            .filter(|uri| {
                uri.scheme_str() == Some(scheme)
                    && uri.host().is_some_and(|host| !host.is_empty())
                    && uri.authority().is_some_and(|a| !a.as_str().contains('@'))
                    && uri.path() == "/"
                    && uri.query().is_none()
            })
            .ok_or_else(|| {
                format!(
                    "hub.url must be a {scheme}://host[:port] endpoint for transport = '{}'",
                    self.transport
                )
            })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    pub allow_users_query: bool,
    pub allow_shell: bool,
    pub shell_socket: PathBuf,
    pub terminal_ssh_port: Option<std::num::NonZeroU16>,
    pub allow_disk_query: bool,
    pub allow_hardware_query: bool,
    pub allow_hardware_identifiers: bool,
    pub allow_ports_query: bool,
    pub allow_firewall: bool,
    pub allow_firewall_management: bool,
    pub allow_firewall_logs: bool,
    pub firewall_log_prefixes: Vec<String>,
    pub allow_ebpf_tc: bool,
    pub allow_ebpf_cgroup: bool,
    pub allow_conntrack_details: bool,
    pub allow_domain_tracking: bool,
    pub allow_lan_peers: bool,
    pub allow_dhcp_leases: bool,
    pub allow_dhcp_query: bool,
    pub dhcp_lease_file: Option<PathBuf>,
    pub probe_targets: Vec<String>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            allow_users_query: true,
            allow_shell: true,
            shell_socket: "/run/pilotd-shell.sock".into(),
            terminal_ssh_port: None,
            allow_disk_query: true,
            allow_hardware_query: true,
            allow_hardware_identifiers: false,
            allow_ports_query: true,
            allow_firewall: true,
            allow_firewall_management: false,
            allow_firewall_logs: false,
            firewall_log_prefixes: vec!["pilotd-drop".into(), "pilotd-reject".into()],
            allow_ebpf_tc: true,
            allow_ebpf_cgroup: true,
            allow_conntrack_details: true,
            allow_domain_tracking: true,
            allow_lan_peers: true,
            allow_dhcp_leases: true,
            allow_dhcp_query: true,
            dhcp_lease_file: None,
            probe_targets: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProcessConfig {
    pub allow_list: bool,
    pub allow_io_table: bool,
    pub allow_agent_diagnostics: bool,
    pub allow_memory_inspect: bool,
    pub allow_fd_summary: bool,
    pub allow_actions: bool,
    pub allowed_target_uids: Vec<u32>,
    pub allowed_signals: Vec<String>,
    pub min_interval_ms: u64,
    pub max_rows: usize,
}

impl Default for ProcessConfig {
    fn default() -> Self {
        Self {
            allow_list: true,
            allow_io_table: true,
            allow_agent_diagnostics: true,
            allow_memory_inspect: true,
            allow_fd_summary: true,
            allow_actions: false,
            allowed_target_uids: vec![],
            allowed_signals: vec![],
            min_interval_ms: 1000,
            max_rows: 2000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SystemdConfig {
    pub exclude: Vec<String>,
    pub control_allowlist: Vec<String>,
    pub log_allowlist: Vec<String>,
    pub system_logs_enabled: bool,
}

impl Default for SystemdConfig {
    fn default() -> Self {
        Self {
            exclude: Vec::new(),
            control_allowlist: vec!["*.service".into()],
            log_allowlist: vec!["*.service".into()],
            system_logs_enabled: true,
        }
    }
}

impl SystemdConfig {
    pub fn excluded(&self, unit: &str) -> bool {
        crate::systemd::pattern::any(&self.exclude, unit)
    }

    pub fn can_control(&self, unit: &str) -> bool {
        crate::systemd::service_name(unit, false)
            && !self.excluded(unit)
            && crate::systemd::pattern::any(&self.control_allowlist, unit)
    }

    pub fn can_log(&self, unit: &str) -> bool {
        crate::systemd::service_name(unit, false)
            && !self.excluded(unit)
            && crate::systemd::pattern::any(&self.log_allowlist, unit)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    #[serde(default = "default_min_interval_ms")]
    pub min_interval_ms: u64,
    #[serde(default = "default_max_boost_ttl_secs")]
    pub max_boost_ttl_secs: u64,
    #[serde(default = "default_max_flow_entries")]
    pub max_flow_entries: u32,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            min_interval_ms: default_min_interval_ms(),
            max_boost_ttl_secs: default_max_boost_ttl_secs(),
            max_flow_entries: default_max_flow_entries(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CollectorSection {
    pub realtime_interval_ms: u32,
    pub modules: HashMap<String, ModuleIntervals>,
    pub enable_all_by_default: bool,
    pub default_interval_ms: Option<u32>,
    pub systemd_units: Vec<String>,
    pub dbus_socket: Option<PathBuf>,
    pub proc_root: Option<PathBuf>,
    pub sys_root: Option<PathBuf>,
    pub use_netlink: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModuleIntervals {
    pub interval_ms: Option<u32>,
    pub realtime_interval_ms: Option<u32>,
}

impl CollectorSection {
    pub fn realtime_interval(&self, module: &str) -> u32 {
        self.modules
            .get(module)
            .and_then(|m| m.realtime_interval_ms)
            .unwrap_or(self.realtime_interval_ms)
    }
}

impl Default for CollectorSection {
    fn default() -> Self {
        Self {
            enable_all_by_default: true,
            default_interval_ms: None,
            realtime_interval_ms: 1000,
            modules: HashMap::new(),
            systemd_units: vec!["*.service".into()],
            dbus_socket: None,
            proc_root: None,
            sys_root: None,
            use_netlink: None,
        }
    }
}

fn default_topology_every_n() -> u32 {
    10
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleSnapshotConfig {
    pub enabled: bool,
    pub interval_ms: u32,
    #[serde(default)]
    pub realtime_interval_ms: u32,
    #[serde(default = "default_topology_every_n")]
    pub topology_every_n: u32,
    #[serde(default)]
    pub details_allowed: bool,
    #[serde(default)]
    pub probe_targets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveConfigSnapshot {
    pub version: u64,
    pub modules: HashMap<String, ModuleSnapshotConfig>,
    #[serde(default)]
    pub last_ack_status: String,
    #[serde(default)]
    pub last_ack_reason: String,
}

impl EffectiveConfigSnapshot {
    pub fn file_path(state_dir: &Path) -> PathBuf {
        state_dir.join("effective-config.json")
    }

    pub fn load_from_state_dir(state_dir: &Path) -> Option<Self> {
        let path = Self::file_path(state_dir);
        let raw = fs::read_to_string(path).ok()?;
        let parsed: Self = serde_json::from_str(&raw).ok()?;
        if parsed.version == 0 {
            return None;
        }
        Some(parsed)
    }

    pub fn save_atomic(&self, state_dir: &Path) -> Result<(), std::io::Error> {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        fs::create_dir_all(state_dir)?;
        let target = Self::file_path(state_dir);
        let tmp = state_dir.join(format!(".effective-config.json.tmp.{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&bytes)?;
            f.sync_all()?;
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        fs::rename(&tmp, &target)?;
        if let Ok(dir) = fs::File::open(state_dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

pub fn validate_module_policy(
    module_id: &str,
    requested_enabled: bool,
    requested_details: bool,
    policy: &PolicyConfig,
) -> Result<(), String> {
    match module_id {
        "sys" | "net_if" => {
            if requested_details {
                return Err(format!("{module_id} does not support details"));
            }
            Ok(())
        }
        "conntrack" => {
            if requested_details && !policy.allow_conntrack_details {
                return Err(
                    "conntrack details denied by local policy (allow_conntrack_details=false)"
                        .into(),
                );
            }
            Ok(())
        }
        "ebpf_net" => {
            if requested_enabled && !policy.allow_ebpf_tc && !policy.allow_ebpf_cgroup {
                return Err(
                    "ebpf_net denied by local policy (allow_ebpf_tc=false, allow_ebpf_cgroup=false)"
                        .into(),
                );
            }
            if requested_details {
                return Err("ebpf_net does not support connection details".into());
            }
            Ok(())
        }
        "lan_clients" => {
            if requested_enabled && !policy.allow_ebpf_tc {
                return Err("lan_clients denied by local policy (allow_ebpf_tc=false)".into());
            }
            if requested_details {
                return Err("lan_clients does not support connection details".into());
            }
            Ok(())
        }
        "domain_attr" => {
            if requested_enabled && !policy.allow_domain_tracking {
                return Err(
                    "domain_attr denied by local policy (allow_domain_tracking=false)".into(),
                );
            }
            if requested_details {
                return Err("domain_attr does not support connection details".into());
            }
            Ok(())
        }
        "probe" => {
            if requested_enabled && policy.probe_targets.is_empty() {
                return Err("probe denied by local policy (probe_targets is empty)".into());
            }
            if requested_details {
                return Err("probe does not support connection details".into());
            }
            Ok(())
        }
        other => {
            if requested_enabled || requested_details {
                Err(format!("unknown module '{other}' denied by local policy"))
            } else {
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    #[serde(default)]
    pub status_file: Option<PathBuf>,
    #[serde(default)]
    pub pid_file: Option<PathBuf>,
}

pub(crate) fn read_hostname() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| fs::read_to_string("/etc/hostname"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn default_node_id() -> String {
    // A missing hostname must fail validation, never share the display fallback "unknown".
    read_hostname().unwrap_or_default()
}

fn default_state_dir() -> PathBuf {
    PathBuf::from("/var/lib/pilotd/agent")
}
fn default_keepalive_secs() -> u64 {
    20
}
fn default_keepalive_timeout_secs() -> u64 {
    45
}
fn default_min_interval_ms() -> u64 {
    1000
}
fn default_max_boost_ttl_secs() -> u64 {
    60
}
fn default_max_flow_entries() -> u32 {
    2000
}
fn default_flush_window_ms() -> u64 {
    300
}
fn default_max_samples_per_batch() -> usize {
    16
}
fn default_max_batch_bytes() -> usize {
    32 * 1024
}
fn default_ring_buffer_bytes() -> usize {
    4 * 1024 * 1024
}
fn default_max_buffered_batches() -> usize {
    4096
}
fn default_max_in_flight_batches() -> u32 {
    32
}
fn default_max_in_flight_bytes() -> u64 {
    1024 * 1024
}
fn default_backfill_max_batches_per_sec() -> u32 {
    20
}
fn default_reconnect_backoff_min_ms() -> u64 {
    1_000
}
fn default_reconnect_backoff_max_ms() -> u64 {
    30_000
}

impl AgentConfig {
    pub(crate) fn dae_monitor(&self) -> DaeConfig {
        let mut cfg = self.dae.clone();
        if cfg.enabled.is_none()
            && cfg.address == DaeConfig::default().address
            && self.process.allow_list
            && !self.systemd.excluded("dae.service")
        {
            cfg.process_policy = Some(self.systemd.clone());
        }
        cfg
    }

    pub fn load(path: &Path, syntax_only: bool) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let cfg: Self = toml::from_str(&raw)?;
        cfg.validate(syntax_only)?;
        Ok(cfg)
    }

    pub fn profile_name(&self) -> &'static str {
        if self.policy.allow_ebpf_tc
            || self.policy.allow_ebpf_cgroup
            || self.policy.allow_domain_tracking
        {
            "router-ebpf"
        } else if self.policy.allow_conntrack_details || !self.policy.probe_targets.is_empty() {
            "router"
        } else {
            "basic"
        }
    }

    pub fn effective_default_interval_ms(&self) -> u32 {
        let raw = self.collector.default_interval_ms.unwrap_or(30_000);
        let floor = self.limits.min_interval_ms.min(u32::MAX as u64) as u32;
        raw.max(floor).max(1000)
    }

    pub fn proc_root(&self) -> PathBuf {
        self.collector
            .proc_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("/proc"))
    }

    pub fn sys_root(&self) -> PathBuf {
        self.collector
            .sys_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("/sys"))
    }

    pub fn dbus_socket(&self) -> PathBuf {
        self.collector
            .dbus_socket
            .clone()
            .unwrap_or_else(|| PathBuf::from("/run/dbus/system_bus_socket"))
    }

    pub fn use_netlink(&self) -> bool {
        self.collector.use_netlink.unwrap_or(true)
    }

    pub fn validate(&self, syntax_only: bool) -> Result<(), ConfigError> {
        if self.policy.firewall_log_prefixes.len() > 16
            || self
                .policy
                .firewall_log_prefixes
                .iter()
                .any(|p| p.trim().is_empty() || p.len() > 127 || p.chars().any(char::is_control))
        {
            return Err(ConfigError::Invalid(
                "policy.firewall_log_prefixes accepts up to 16 nonempty prefixes, each up to 127 bytes without control characters".into(),
            ));
        }
        if self.dae.enabled == Some(true)
            && self.limits.min_interval_ms > u64::from(pilotd_proto::dae_history::MAX_INTERVAL_MS)
        {
            return Err(ConfigError::Invalid(
                "limits.min_interval_ms exceeds the maximum dae interval of one hour".into(),
            ));
        }
        if !self.dae.has_local_address() {
            return Err(ConfigError::Invalid(
                "dae.address must be a numeric loopback address with a nonzero port".into(),
            ));
        }
        if self
            .dae
            .token_file
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(ConfigError::Invalid(
                "dae.token_file must be absolute".into(),
            ));
        }
        if self.policy.allow_shell && !self.policy.shell_socket.is_absolute() {
            return Err(ConfigError::Invalid(
                "policy.shell_socket must be absolute".into(),
            ));
        }
        if self.node.node_id.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "node.node_id must be non-empty (defaults to the local hostname)".into(),
            ));
        }
        if self.node.state_dir.as_os_str().is_empty() {
            return Err(ConfigError::Invalid(
                "node.state_dir must be non-empty".into(),
            ));
        }
        match self.hub.transport.as_str() {
            "uds" => {
                if self
                    .hub
                    .uds_path
                    .as_ref()
                    .map(|p| p.as_os_str().is_empty())
                    .unwrap_or(true)
                {
                    return Err(ConfigError::Invalid(
                        "hub.uds_path must be set when transport = 'uds'".into(),
                    ));
                }
            }
            "http" | "tls" => {
                self.hub.remote_uri().map_err(ConfigError::Invalid)?;
                if !syntax_only {
                    if let Some(ca) = self.hub.ca_cert.as_deref() {
                        if !ca.is_file() {
                            return Err(ConfigError::Invalid(format!(
                                "hub.ca_cert does not exist: {}",
                                ca.display()
                            )));
                        }
                    }
                }
            }
            other => {
                return Err(ConfigError::Invalid(format!(
                    "hub.transport must be 'uds', 'http' or 'tls', got '{other}'"
                )));
            }
        }
        if !syntax_only {
            if let Some(token_file) = self.hub.token_file.as_deref() {
                if !token_file.is_file() {
                    return Err(ConfigError::Invalid(format!(
                        "hub.token_file does not exist: {}",
                        token_file.display()
                    )));
                }
            }
        }
        if self.collector.default_interval_ms == Some(0)
            || self.collector.realtime_interval_ms == 0
            || self.collector.modules.iter().any(|(id, m)| {
                !matches!(
                    id.as_str(),
                    "sys"
                        | "net_if"
                        | "conntrack"
                        | "probe"
                        | "ebpf_net"
                        | "lan_clients"
                        | "domain_attr"
                        | "dae"
                ) || m.interval_ms == Some(0)
                    || m.realtime_interval_ms == Some(0)
            })
        {
            return Err(ConfigError::Invalid(
                "collector requires known modules and positive intervals".into(),
            ));
        }
        if self.limits.min_interval_ms == 0 || self.limits.max_boost_ttl_secs == 0 {
            return Err(ConfigError::Invalid(
                "limits.min_interval_ms and limits.max_boost_ttl_secs must be > 0".into(),
            ));
        }
        if self.limits.max_flow_entries == 0 {
            return Err(ConfigError::Invalid(
                "limits.max_flow_entries must be > 0".into(),
            ));
        }
        if self.ebpf.max_map_entries == 0 || self.ebpf.max_map_bytes < 64 * 1024 {
            return Err(ConfigError::Invalid(
                "ebpf.max_map_entries must be > 0 and ebpf.max_map_bytes >= 65536".into(),
            ));
        }
        if self.probe.max_concurrency == 0 || self.probe.max_concurrency > 32 {
            return Err(ConfigError::Invalid(
                "probe.max_concurrency must be 1..=32".into(),
            ));
        }
        if self.probe.timeout_ms < 50 || self.probe.timeout_ms > 10_000 {
            return Err(ConfigError::Invalid(
                "probe.timeout_ms must be 50..=10000".into(),
            ));
        }
        if self.probe.count_per_cycle == 0 || self.probe.count_per_cycle > 20 {
            return Err(ConfigError::Invalid(
                "probe.count_per_cycle must be 1..=20".into(),
            ));
        }
        if self.probe.max_targets == 0 || self.probe.max_targets > 64 {
            return Err(ConfigError::Invalid(
                "probe.max_targets must be 1..=64".into(),
            ));
        }
        let process = &self.process;
        if !(1000..=10_000).contains(&process.min_interval_ms)
            || !(1..=2000).contains(&process.max_rows)
            || process.allowed_target_uids.contains(&0)
            || process
                .allowed_signals
                .iter()
                .any(|s| !matches!(s.as_str(), "TERM" | "KILL" | "STOP" | "CONT"))
        {
            return Err(ConfigError::Invalid("process requires min_interval_ms 1000..=10000, max_rows 1..=2000, non-root UIDs and only TERM/KILL/STOP/CONT".into()));
        }
        for raw in &self.policy.probe_targets {
            crate::source::probe::parse_allow_rule(raw).map_err(|e| {
                ConfigError::Invalid(format!("invalid policy.probe_targets entry '{raw}': {e}"))
            })?;
        }
        for (field, units, allow_template) in [
            (
                "collector.systemd_units",
                &self.collector.systemd_units,
                true,
            ),
            ("systemd.exclude", &self.systemd.exclude, true),
            (
                "systemd.control_allowlist",
                &self.systemd.control_allowlist,
                false,
            ),
            ("systemd.log_allowlist", &self.systemd.log_allowlist, false),
        ] {
            for unit in units {
                if !crate::systemd::pattern::valid(unit, allow_template) {
                    return Err(ConfigError::Invalid(format!(
                        "{field} entry {unit:?} must be a service name or pattern"
                    )));
                }
            }
        }
        let t = &self.transport;
        if t.flush_window_ms < 10 {
            return Err(ConfigError::Invalid(
                "transport.flush_window_ms must be >= 10".into(),
            ));
        }
        if t.max_samples_per_batch == 0 {
            return Err(ConfigError::Invalid(
                "transport.max_samples_per_batch must be >= 1".into(),
            ));
        }
        if t.max_batch_bytes < 1024 {
            return Err(ConfigError::Invalid(
                "transport.max_batch_bytes must be >= 1024".into(),
            ));
        }
        if t.ring_buffer_bytes < 64 * 1024 {
            return Err(ConfigError::Invalid(
                "transport.ring_buffer_bytes must be >= 65536".into(),
            ));
        }
        if t.max_buffered_batches == 0 {
            return Err(ConfigError::Invalid(
                "transport.max_buffered_batches must be >= 1".into(),
            ));
        }
        if t.max_in_flight_batches == 0 {
            return Err(ConfigError::Invalid(
                "transport.max_in_flight_batches must be >= 1".into(),
            ));
        }
        if t.max_in_flight_bytes < t.max_batch_bytes as u64 {
            return Err(ConfigError::Invalid(
                "transport.max_in_flight_bytes must be >= transport.max_batch_bytes".into(),
            ));
        }
        if t.backfill_max_batches_per_sec == 0 {
            return Err(ConfigError::Invalid(
                "transport.backfill_max_batches_per_sec must be >= 1".into(),
            ));
        }
        if t.reconnect_backoff_min_ms < 50
            || t.reconnect_backoff_max_ms < t.reconnect_backoff_min_ms
        {
            return Err(ConfigError::Invalid(
                "transport reconnect backoff bounds invalid (min >= 50, max >= min)".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDS_HUB: &str = "[hub]\ntransport = 'uds'\nuds_path = '/run/pilotd/hub.sock'";

    #[test]
    fn omitted_node_id_uses_hostname_with_or_without_node_section() {
        let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        for node in ["", "[node]", "[node]\nstate_dir = '/custom'"] {
            let cfg: AgentConfig = toml::from_str(&format!("{node}\n{UDS_HUB}")).unwrap();
            cfg.validate(true).unwrap();
            assert_eq!(cfg.node.node_id, hostname.trim());
        }
    }

    #[test]
    fn explicit_node_id_overrides_hostname_and_cannot_be_blank() {
        for id in ["fixed-node", "", "  "] {
            let raw = format!("[node]\nnode_id = '{id}'\n{UDS_HUB}");
            let cfg: AgentConfig = toml::from_str(&raw).unwrap();
            assert_eq!(cfg.node.node_id, id);
            assert_eq!(cfg.validate(true).is_ok(), !id.trim().is_empty());
        }
    }

    #[test]
    fn monitoring_defaults_apply_to_missing_empty_partial_and_packaged_settings() {
        let raw = r#"
[node]
node_id = "node-basic-1"
[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
"#;
        let empty = format!("{raw}[policy]\n[process]\n[collector]\n[systemd]\n");
        let partial = format!("{raw}[policy]\nprobe_targets = []\n[process]\nmax_rows = 5\n");
        let template = include_str!("../../../deploy/config/agent.toml.example");
        for input in [raw, &empty, &partial, template] {
            let cfg: AgentConfig = toml::from_str(input).unwrap();
            cfg.validate(true).unwrap();
            assert_eq!(cfg.profile_name(), "router-ebpf");
            assert!(cfg.collector.enable_all_by_default);
            let policy = cfg.policy;
            assert!(
                policy.allow_hardware_query
                    && !policy.allow_hardware_identifiers
                    && policy.allow_disk_query
                    && policy.allow_ports_query
                    && policy.allow_users_query
            );
            assert!(policy.allow_firewall);
            assert!(!policy.allow_firewall_management && !policy.allow_firewall_logs);
            assert_eq!(
                policy.firewall_log_prefixes,
                ["pilotd-drop", "pilotd-reject"]
            );
            assert!(policy.allow_dhcp_query && policy.allow_dhcp_leases);
            assert!(policy.allow_ebpf_tc && policy.allow_ebpf_cgroup);
            assert!(policy.allow_conntrack_details && policy.allow_domain_tracking);
            assert!(cfg.ebpf.auto_detect);
            if input == template {
                assert_eq!(policy.probe_targets, ["icmp://127.0.0.1"]);
            } else {
                assert!(policy.probe_targets.is_empty());
            }
            assert!(policy.terminal_ssh_port.is_none());
            assert!(policy.allow_shell);
            let process = cfg.process;
            assert!(
                process.allow_list && process.allow_io_table && process.allow_agent_diagnostics
            );
            assert!(process.allow_memory_inspect && process.allow_fd_summary);
            assert!(!process.allow_actions);
            assert!(cfg.systemd.system_logs_enabled && cfg.systemd.can_log("test.service"));
        }
    }

    #[test]
    fn firewall_prefixes_must_be_explicit_and_bounded() {
        let mut cfg: AgentConfig = toml::from_str(UDS_HUB).unwrap();
        for invalid in [
            vec![String::new()],
            vec!["  ".into()],
            vec!["nft\n".into()],
            vec!["x".repeat(128)],
            vec!["prefix".into(); 17],
        ] {
            cfg.policy.firewall_log_prefixes = invalid;
            assert!(cfg.validate(true).is_err());
        }
        cfg.policy.firewall_log_prefixes = vec!["[UFW BLOCK] ".into()];
        cfg.validate(true).unwrap();
    }

    #[test]
    fn discovery_respects_manual_configuration() {
        let mut explicit: EbpfConfig = toml::from_str(
            r#"auto_detect = true
            tc_lan_ifaces = ["lan-a", "lan-b"]"#,
        )
        .unwrap();
        assert!(!explicit.resolve_sources());
        assert_eq!(explicit.tc_lan_ifaces, ["lan-a", "lan-b"]);
        assert!(explicit.tc_wan_ifaces.is_empty());
        let mut manual: EbpfConfig = toml::from_str("tc_lan_ifaces = []").unwrap();
        assert!(!manual.resolve_sources());
        assert!(manual.tc_lan_ifaces.is_empty() && manual.cgroup_paths.is_empty());
    }

    #[test]
    fn explicit_denials_do_not_change_unrelated_defaults() {
        let policy: PolicyConfig = toml::from_str(
            "allow_disk_query = false\nallow_ports_query = false\nallow_shell = false\nallow_dhcp_query = false",
        )
        .unwrap();
        assert!(
            !policy.allow_disk_query
                && !policy.allow_ports_query
                && !policy.allow_shell
                && !policy.allow_dhcp_query
        );
        assert!(policy.allow_dhcp_leases && policy.allow_users_query);
        assert!(toml::from_str::<PolicyConfig>("terminal_ssh_port = 0").is_err());
        let process: ProcessConfig =
            toml::from_str("allow_io_table = false\nallow_memory_inspect = false").unwrap();
        assert!(!process.allow_io_table && !process.allow_memory_inspect);
        assert!(process.allow_list && process.allow_fd_summary);
    }

    #[test]
    fn remote_transport_must_match_url_and_tls_options() {
        for (transport, url, valid) in [
            ("http", "http://127.0.0.1:8080", true),
            ("http", "https://proxy", false),
            ("http", "http://", false),
            ("http", "http://user@hub", false),
            ("http", "http://hub/path", false),
            ("tls", "http://hub", false),
            ("tls", "https://proxy", true),
        ] {
            let raw =
                format!("[node]\nnode_id='test'\n[hub]\ntransport='{transport}'\nurl='{url}'");
            let mut cfg: AgentConfig = toml::from_str(&raw).unwrap();
            assert_eq!(cfg.validate(true).is_ok(), valid, "{url}");
            cfg.hub.server_name = Some("proxy".into());
            assert_eq!(cfg.validate(true).is_ok(), valid && transport == "tls");
        }
    }
}

#[cfg(test)]
mod dae_config_tests {
    use super::*;

    #[test]
    fn dae_requires_local_authorization_and_a_numeric_endpoint() {
        const HUB: &str = "[hub]\ntransport = 'uds'\nuds_path = '/run/pilotd/hub.sock'\n";
        let defaults: AgentConfig = toml::from_str(HUB).unwrap();
        assert_eq!(defaults.dae.enabled, None);
        assert!(defaults.dae_monitor().process_policy.is_some());
        let mut restricted = defaults.clone();
        restricted.process.allow_list = false;
        assert!(restricted.dae_monitor().process_policy.is_none());
        restricted.process.allow_list = true;
        restricted.systemd.exclude.push("dae.service".into());
        assert!(restricted.dae_monitor().process_policy.is_none());
        let automatic: AgentConfig =
            toml::from_str(&format!("{HUB}\n[dae]\naddress='[::1]:9527'")).unwrap();
        assert_eq!(automatic.dae.enabled, None);
        assert!(automatic.dae_monitor().process_policy.is_none());
        let disabled: AgentConfig =
            toml::from_str(&format!("{HUB}\n[dae]\nenabled=false")).unwrap();
        assert_eq!(disabled.dae.enabled, Some(false));
        assert!(disabled.dae_monitor().process_policy.is_none());
        assert!(!defaults.dae.allow_details);
        let mut cfg = defaults;
        cfg.limits.min_interval_ms = 3_600_001;
        assert!(cfg.validate(true).is_ok());
        cfg.dae.enabled = Some(true);
        assert!(cfg.validate(true).is_err());
        cfg.limits.min_interval_ms = 3_600_000;
        assert!(cfg.validate(true).is_ok());
        for address in ["127.0.0.1:9527", "[::1]:9527"] {
            let cfg: AgentConfig = toml::from_str(&format!(
                "{HUB}\n[dae]\nenabled = true\naddress = '{address}'"
            ))
            .unwrap();
            assert!(cfg.validate(true).is_ok());
        }
        for address in ["0.0.0.0:9527", "192.0.2.1:9527", "[::]:9527", "127.0.0.1:0"] {
            let cfg: AgentConfig = toml::from_str(&format!(
                "{HUB}\n[dae]\nenabled = true\naddress = '{address}'"
            ))
            .unwrap();
            assert!(cfg.validate(true).is_err());
        }
        let named = format!("{HUB}\n[dae]\nenabled = true\naddress = 'localhost:9527'");
        assert!(toml::from_str::<AgentConfig>(&named).is_err());
    }
}
