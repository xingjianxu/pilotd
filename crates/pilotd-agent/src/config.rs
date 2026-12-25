use std::collections::HashMap;
use std::fs;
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
    pub node: NodeConfig,
    pub hub: HubLinkConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
    #[serde(default)]
    pub collector: CollectorSection,
    #[serde(default)]
    pub runtime: RuntimeConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub node_id: String,
    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    #[serde(default)]
    pub allow_ebpf_tc: bool,
    #[serde(default)]
    pub allow_ebpf_cgroup: bool,
    #[serde(default)]
    pub allow_conntrack_details: bool,
    #[serde(default)]
    pub allow_domain_tracking: bool,
    #[serde(default)]
    pub probe_targets: Vec<String>,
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectorSection {
    #[serde(default)]
    pub default_interval_ms: Option<u32>,
    #[serde(default)]
    pub systemd_units: Vec<String>,
    #[serde(default)]
    pub dbus_socket: Option<PathBuf>,
    #[serde(default)]
    pub proc_root: Option<PathBuf>,
    #[serde(default)]
    pub sys_root: Option<PathBuf>,
    #[serde(default)]
    pub use_netlink: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleSnapshotConfig {
    pub enabled: bool,
    pub interval_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectiveConfigSnapshot {
    pub version: u64,
    pub modules: HashMap<String, ModuleSnapshotConfig>,
}

impl EffectiveConfigSnapshot {
    pub fn load_from_state_dir(state_dir: &Path) -> Option<Self> {
        let path = state_dir.join("effective-config.json");
        let raw = fs::read_to_string(path).ok()?;
        let parsed: Self = serde_json::from_str(&raw).ok()?;
        if parsed.version == 0 {
            return None;
        }
        Some(parsed)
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

impl AgentConfig {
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
        let profile_default = match self.profile_name() {
            "basic" => 15_000,
            _ => 5_000,
        };
        let raw = self
            .collector
            .default_interval_ms
            .unwrap_or(profile_default);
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
        if self.node.node_id.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "node.node_id must be non-empty".into(),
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
            "tls" => {
                let url = self
                    .hub
                    .url
                    .as_deref()
                    .filter(|s| s.starts_with("https://"))
                    .ok_or_else(|| {
                        ConfigError::Invalid(
                            "hub.url must start with https:// when transport = 'tls'".into(),
                        )
                    })?;
                if url.len() <= "https://".len() {
                    return Err(ConfigError::Invalid("hub.url host is missing".into()));
                }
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
                    "hub.transport must be 'uds' or 'tls', got '{other}'"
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_basic_profile_with_zero_privileges() {
        let raw = r#"
[node]
node_id = "node-basic-1"
[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock"
"#;
        let cfg: AgentConfig = toml::from_str(raw).unwrap();
        cfg.validate(true).unwrap();
        assert_eq!(cfg.profile_name(), "basic");
        assert!(!cfg.policy.allow_ebpf_tc);
        assert!(!cfg.policy.allow_ebpf_cgroup);
        assert!(!cfg.policy.allow_conntrack_details);
        assert!(!cfg.policy.allow_domain_tracking);
    }

    #[test]
    fn rejects_plaintext_http_url_for_tls_transport() {
        let raw = r#"
[node]
node_id = "node-remote-1"
[hub]
transport = "tls"
url = "http://127.0.0.1:8443"
"#;
        let cfg: AgentConfig = toml::from_str(raw).unwrap();
        assert!(cfg.validate(true).is_err());
    }
}
