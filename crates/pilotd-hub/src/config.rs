use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;
const DEFAULT_RETENTION_10S_HOURS: u64 = 24;
const DEFAULT_RETENTION_5M_DAYS: u64 = 30;
const DEFAULT_RETENTION_1H_DAYS: u64 = 365;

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
pub struct HubConfig {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub ws: WsConfig,
    #[serde(default)]
    pub runtime: RuntimeConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WsConfig {
    #[serde(default = "default_ws_max_pending_bytes")]
    pub max_client_pending_bytes: usize,
    #[serde(default = "default_ws_slow_timeout_ms")]
    pub slow_client_write_timeout_ms: u64,
    #[serde(default = "default_global_memory_budget_bytes")]
    pub global_memory_budget_bytes: usize,
    #[serde(default = "default_lease_ttl_ms")]
    pub lease_ttl_ms: u32,
    #[serde(default = "default_lease_renew_interval_ms")]
    pub lease_renew_interval_ms: u64,
    #[serde(default = "default_max_lease_ttl_ms")]
    pub max_lease_ttl_ms: u32,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            max_client_pending_bytes: default_ws_max_pending_bytes(),
            slow_client_write_timeout_ms: default_ws_slow_timeout_ms(),
            global_memory_budget_bytes: default_global_memory_budget_bytes(),
            lease_ttl_ms: default_lease_ttl_ms(),
            lease_renew_interval_ms: default_lease_renew_interval_ms(),
            max_lease_ttl_ms: default_max_lease_ttl_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen")]
    pub listen: String,
    #[serde(default)]
    pub uds_path: Option<PathBuf>,
    #[serde(default = "default_uds_mode")]
    pub uds_mode: String,
    #[serde(default)]
    pub tls_cert: PathBuf,
    #[serde(default)]
    pub tls_key: PathBuf,
    #[serde(default = "default_keepalive_secs")]
    pub http2_keepalive_secs: u64,
    #[serde(default = "default_keepalive_timeout_secs")]
    pub http2_keepalive_timeout_secs: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            uds_path: None,
            uds_mode: default_uds_mode(),
            tls_cert: PathBuf::new(),
            tls_key: PathBuf::new(),
            http2_keepalive_secs: default_keepalive_secs(),
            http2_keepalive_timeout_secs: default_keepalive_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
    pub db_path: Option<PathBuf>,
    pub sqlite_synchronous: String,
    pub commit_interval_ms: u64,
    pub retention_10s_hours: u64,
    pub retention_5m_days: u64,
    pub retention_1h_days: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
            db_path: None,
            sqlite_synchronous: default_sync_mode(),
            commit_interval_ms: default_commit_interval_ms(),
            retention_10s_hours: DEFAULT_RETENTION_10S_HOURS,
            retention_5m_days: DEFAULT_RETENTION_5M_DAYS,
            retention_1h_days: DEFAULT_RETENTION_1H_DAYS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryRetention {
    pub raw_ms: i64,
    pub five_min_ms: i64,
    pub hourly_ms: i64,
}

impl HistoryRetention {
    pub(crate) const DEFAULT: Self = Self {
        raw_ms: DEFAULT_RETENTION_10S_HOURS as i64 * HOUR_MS,
        five_min_ms: DEFAULT_RETENTION_5M_DAYS as i64 * DAY_MS,
        hourly_ms: DEFAULT_RETENTION_1H_DAYS as i64 * DAY_MS,
    };

    pub(crate) fn late_window_ms(self) -> i64 {
        self.raw_ms.min(DAY_MS)
    }
}

impl StorageConfig {
    pub fn history_retention(&self) -> Result<HistoryRetention, ConfigError> {
        fn to_millis(field: &str, value: u64, unit_ms: i64) -> Result<i64, ConfigError> {
            i64::try_from(value)
                .ok()
                .filter(|value| *value > 0)
                .and_then(|value| value.checked_mul(unit_ms))
                .ok_or_else(|| {
                    ConfigError::Invalid(format!(
                        "storage.{field} must be positive and fit in milliseconds"
                    ))
                })
        }

        let raw_ms = to_millis("retention_10s_hours", self.retention_10s_hours, HOUR_MS)?;
        let five_min_ms = to_millis("retention_5m_days", self.retention_5m_days, DAY_MS)?;
        let hourly_ms = to_millis("retention_1h_days", self.retention_1h_days, DAY_MS)?;
        if !(raw_ms < five_min_ms && five_min_ms < hourly_ms) {
            return Err(ConfigError::Invalid(
                "storage retention periods must be strictly increasing (10s < 5m < 1h)".into(),
            ));
        }
        Ok(HistoryRetention {
            raw_ms,
            five_min_ms,
            hourly_ms,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalTarget {
    pub user: String,
    pub host_key_sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthConfig {
    #[serde(default)]
    pub shell_nodes: Option<Vec<String>>,
    #[serde(default)]
    pub terminals: std::collections::HashMap<String, TerminalTarget>,
    #[serde(default = "default_session_ttl_secs")]
    pub session_ttl_secs: u64,
    #[serde(default = "default_login_rate_limit")]
    pub login_rate_limit_per_min: u32,
    #[serde(default)]
    pub trusted_origins: Vec<String>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            shell_nodes: None,
            terminals: Default::default(),
            session_ttl_secs: default_session_ttl_secs(),
            login_rate_limit_per_min: default_login_rate_limit(),
            trusted_origins: Vec::new(),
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

fn default_listen() -> String {
    "0.0.0.0:8443".to_string()
}
fn default_uds_mode() -> String {
    "0660".to_string()
}
fn default_keepalive_secs() -> u64 {
    20
}
fn default_keepalive_timeout_secs() -> u64 {
    45
}
fn default_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/pilotd/hub")
}
fn default_sync_mode() -> String {
    "NORMAL".to_string()
}
fn default_commit_interval_ms() -> u64 {
    5_000
}
fn default_session_ttl_secs() -> u64 {
    28_800
}
fn default_login_rate_limit() -> u32 {
    10
}
fn default_ws_max_pending_bytes() -> usize {
    1024 * 1024
}
fn default_ws_slow_timeout_ms() -> u64 {
    5_000
}
fn default_global_memory_budget_bytes() -> usize {
    32 * 1024 * 1024
}
fn default_lease_ttl_ms() -> u32 {
    15_000
}
fn default_lease_renew_interval_ms() -> u64 {
    10_000
}
fn default_max_lease_ttl_ms() -> u32 {
    60_000
}

impl HubConfig {
    pub fn load(path: &Path, syntax_only: bool) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let cfg: Self = toml::from_str(&raw)?;
        cfg.validate(syntax_only)?;
        Ok(cfg)
    }

    pub fn listen_addr(&self) -> Result<SocketAddr, ConfigError> {
        self.server.listen.parse::<SocketAddr>().map_err(|e| {
            ConfigError::Invalid(format!("server.listen '{}': {e}", self.server.listen))
        })
    }

    pub fn uds_mode_octal(&self) -> Result<u32, ConfigError> {
        let s = self.server.uds_mode.trim();
        let mode = u32::from_str_radix(s, 8).map_err(|_| {
            ConfigError::Invalid(format!("server.uds_mode '{s}' is not valid octal"))
        })?;
        if mode > 0o777 {
            return Err(ConfigError::Invalid(format!(
                "server.uds_mode '{s}' exceeds 0777"
            )));
        }
        Ok(mode)
    }

    pub fn effective_db_path(&self) -> PathBuf {
        self.storage
            .db_path
            .clone()
            .unwrap_or_else(|| self.storage.data_dir.join("pilotd.db"))
    }

    pub fn validate(&self, syntax_only: bool) -> Result<(), ConfigError> {
        if self
            .auth
            .shell_nodes
            .iter()
            .flatten()
            .any(|node| node.trim().is_empty())
        {
            return Err(ConfigError::Invalid("empty shell node ID".into()));
        }
        for (node, target) in &self.auth.terminals {
            use russh::keys::ssh_key::Fingerprint;
            if node.trim().is_empty()
                || target.user.is_empty()
                || target.user.len() > 32
                || matches!(target.user.as_str(), "root" | "pilotd-agent" | "pilotd-hub")
                || !target
                    .user
                    .starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                || !target
                    .user
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
                || !matches!(
                    target.host_key_sha256.parse::<Fingerprint>(),
                    Ok(Fingerprint::Sha256(_))
                )
            {
                return Err(ConfigError::Invalid(
                    "invalid terminal account or SHA256 host fingerprint".into(),
                ));
            }
        }
        self.listen_addr()?;
        self.uds_mode_octal()?;

        if self.server.tls_cert.as_os_str().is_empty() {
            return Err(ConfigError::Invalid(
                "server.tls_cert must be non-empty (plaintext HTTP fallback is forbidden)".into(),
            ));
        }
        if self.server.tls_key.as_os_str().is_empty() {
            return Err(ConfigError::Invalid(
                "server.tls_key must be non-empty (plaintext HTTP fallback is forbidden)".into(),
            ));
        }
        if !syntax_only {
            if !self.server.tls_cert.is_file() {
                return Err(ConfigError::Invalid(format!(
                    "server.tls_cert does not exist: {}",
                    self.server.tls_cert.display()
                )));
            }
            if !self.server.tls_key.is_file() {
                return Err(ConfigError::Invalid(format!(
                    "server.tls_key does not exist: {}",
                    self.server.tls_key.display()
                )));
            }
        }
        if self.storage.data_dir.as_os_str().is_empty() {
            return Err(ConfigError::Invalid(
                "storage.data_dir must be non-empty".into(),
            ));
        }
        if self.storage.commit_interval_ms > 10_000 {
            return Err(ConfigError::Invalid(
                "storage.commit_interval_ms must be at most 10000".into(),
            ));
        }
        self.storage.history_retention()?;
        match self.storage.sqlite_synchronous.as_str() {
            "NORMAL" | "FULL" => {}
            other => {
                return Err(ConfigError::Invalid(format!(
                    "storage.sqlite_synchronous must be NORMAL or FULL, got '{other}'"
                )));
            }
        }
        if self.server.http2_keepalive_secs == 0 || self.server.http2_keepalive_timeout_secs == 0 {
            return Err(ConfigError::Invalid(
                "server HTTP/2 keepalive values must be > 0".into(),
            ));
        }
        if self.auth.session_ttl_secs == 0 {
            return Err(ConfigError::Invalid(
                "auth.session_ttl_secs must be > 0".into(),
            ));
        }
        if self.auth.login_rate_limit_per_min == 0 {
            return Err(ConfigError::Invalid(
                "auth.login_rate_limit_per_min must be > 0".into(),
            ));
        }
        if self.ws.max_client_pending_bytes < 64 * 1024 {
            return Err(ConfigError::Invalid(
                "ws.max_client_pending_bytes must be >= 65536".into(),
            ));
        }
        if self.ws.slow_client_write_timeout_ms < 50 {
            return Err(ConfigError::Invalid(
                "ws.slow_client_write_timeout_ms must be >= 50".into(),
            ));
        }
        if self.ws.global_memory_budget_bytes < 1024 * 1024 {
            return Err(ConfigError::Invalid(
                "ws.global_memory_budget_bytes must be >= 1048576".into(),
            ));
        }
        if self.ws.lease_ttl_ms < 500 || self.ws.lease_ttl_ms > self.ws.max_lease_ttl_ms {
            return Err(ConfigError::Invalid(
                "ws.lease_ttl_ms must be in 500..=ws.max_lease_ttl_ms".into(),
            ));
        }
        if self.ws.lease_renew_interval_ms < 100
            || self.ws.lease_renew_interval_ms >= self.ws.lease_ttl_ms as u64
        {
            return Err(ConfigError::Invalid(
                "ws.lease_renew_interval_ms must be >= 100 and < ws.lease_ttl_ms".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_requires_explicit_account_and_pin() {
        let mut cfg: HubConfig =
            toml::from_str("[server]\ntls_cert = 'server.pem'\ntls_key = 'server.key'").unwrap();
        assert!(cfg.auth.terminals.is_empty());
        assert!(cfg.auth.shell_nodes.is_none());
        let denied: AuthConfig = toml::from_str("shell_nodes = []").unwrap();
        assert_eq!(denied.shell_nodes, Some(vec![]));
        for (user, valid) in [
            ("root", false),
            ("pilotd-agent", false),
            ("pilotd-hub", false),
            ("-bad", false),
            ("operator", true),
        ] {
            cfg.auth.terminals.insert(
                "node".into(),
                TerminalTarget {
                    user: user.into(),
                    host_key_sha256: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
                },
            );
            assert_eq!(cfg.validate(true).is_ok(), valid);
        }
        cfg.auth
            .terminals
            .get_mut("node")
            .unwrap()
            .host_key_sha256
            .clear();
        assert!(cfg.validate(true).is_err());
    }

    #[test]
    fn storage_retention_defaults_independently_and_rejects_invalid_windows() {
        let server = "[server]\ntls_cert = 'server.pem'\ntls_key = 'server.key'\n";
        let legacy: HubConfig = toml::from_str(server).unwrap();
        legacy.validate(true).unwrap();
        assert_eq!(
            legacy.storage.history_retention().unwrap(),
            HistoryRetention::DEFAULT
        );

        let partial: HubConfig =
            toml::from_str(&format!("{server}[storage]\nretention_10s_hours = 48")).unwrap();
        partial.validate(true).unwrap();
        assert_eq!(
            partial.storage.history_retention().unwrap().raw_ms,
            48 * HOUR_MS
        );
        assert_eq!(
            partial
                .storage
                .history_retention()
                .unwrap()
                .late_window_ms(),
            DAY_MS
        );
        assert_eq!(partial.storage.retention_5m_days, 30);

        for (setting, message) in [
            ("retention_10s_hours = 0", "positive"),
            (
                "retention_10s_hours = 9223372036854775807",
                "fit in milliseconds",
            ),
            ("retention_10s_hours = 720", "strictly increasing"),
            ("retention_5m_days = 366", "strictly increasing"),
        ] {
            let cfg: HubConfig = toml::from_str(&format!("{server}[storage]\n{setting}")).unwrap();
            assert!(cfg
                .validate(true)
                .unwrap_err()
                .to_string()
                .contains(message));
        }
        assert!(
            toml::from_str::<HubConfig>(&format!("{server}[storage]\nretention_1h_days = -1"))
                .is_err()
        );
    }

    #[test]
    fn rejects_empty_tls_paths() {
        let raw = r#"
[server]
listen = "127.0.0.1:8443"
"#;
        let cfg: HubConfig = toml::from_str(raw).unwrap();
        assert!(cfg.validate(true).is_err());
    }

    #[test]
    fn rejects_invalid_sync_mode_and_uds_mode() {
        let raw = r#"
[server]
listen = "127.0.0.1:8443"
uds_mode = "0999"
tls_cert = "/etc/pilotd/certs/server.pem"
tls_key = "/etc/pilotd/certs/server.key"
[storage]
sqlite_synchronous = "OFF"
"#;
        let cfg: HubConfig = toml::from_str(raw).unwrap();
        assert!(cfg.validate(true).is_err());
    }

    #[test]
    fn accepts_valid_syntax_only_config() {
        let raw = r#"
[server]
listen = "0.0.0.0:8443"
uds_path = "/run/pilotd/hub.sock"
uds_mode = "0660"
tls_cert = "/etc/pilotd/certs/server.pem"
tls_key = "/etc/pilotd/certs/server.key"
[storage]
data_dir = "/var/lib/pilotd/hub"
sqlite_synchronous = "NORMAL"
"#;
        let mut cfg: HubConfig = toml::from_str(raw).unwrap();
        cfg.validate(true).unwrap();
        assert_eq!(cfg.uds_mode_octal().unwrap(), 0o660);
        assert_eq!(cfg.storage.commit_interval_ms, 5_000);
        cfg.storage.commit_interval_ms = 10_000;
        cfg.validate(true).unwrap();
        cfg.storage.commit_interval_ms = 10_001;
        assert!(cfg.validate(true).is_err());
    }
}
