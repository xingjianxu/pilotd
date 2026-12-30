use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{
    BufferStats, ConfigAck, ConfigAckStatus, HelloReq, HubControl, ModuleCapability, ModuleStatus,
    NodeStatusReport,
};
use tokio::sync::{mpsc, oneshot};
use tonic::Status;

use crate::snapshot::{QueryError, SnapshotBroker, SnapshotPeer};
use crate::systemd::{SystemdBroker, SystemdError, SystemdPeer};
use pilotd_proto::v1::{
    DaeResponse, DhcpResponse, DiskResponse, FirewallResponse, HardwareAssetsResponse,
    PackagesResponse, PortsResponse, ProcessResponse, UsersResponse,
};

#[derive(Debug, Clone)]
pub struct NodeRecord {
    pub node_id: String,
    pub online: bool,
    pub conn_id: Option<String>,
    pub session_id: Vec<u8>,
    pub session_changes: u64,
    pub session_started_at_ms: i64,
    pub agent_version: String,
    pub hostname: String,
    pub kernel_release: String,
    pub arch: String,
    pub config_version: u64,
    pub capabilities: Vec<ModuleCapability>,
    pub modules: Vec<ModuleStatus>,
    pub buffer: Option<BufferStats>,
    pub active_leases_count: u64,
    pub connected_at_ms: i64,
    pub last_seen_ms: i64,
    pub last_sample_at_ms: Option<i64>,
    pub acked_seq: u64,
    telemetry_window: (u32, u64),
    supports_systemd: bool,
    pub(crate) supports_terminal: bool,
    pub(crate) supports_shell: bool,
    pub(crate) shell: Option<Arc<crate::terminal::Target<()>>>,
    supports_process: bool,
    supports_dhcp: bool,
    supports_users: bool,
    supports_dae: bool,
    supports_firewall: bool,
    supports_disk: bool,
    supports_hardware_assets: bool,
    supports_ports: bool,
    supports_packages: bool,
    supports_system_logs: bool,
}

type ControlSenderMap = HashMap<String, (String, mpsc::Sender<Result<HubControl, Status>>)>;
type ConfigWaiterMap = HashMap<(String, u64), Vec<oneshot::Sender<ConfigAck>>>;

#[derive(Clone, Default)]
pub struct NodeRegistry {
    nodes: Arc<Mutex<HashMap<String, NodeRecord>>>,
    controls: Arc<Mutex<ControlSenderMap>>,
    config_waiters: Arc<Mutex<ConfigWaiterMap>>,
    pub(crate) terminals: crate::terminal::Terminals,
    shell_nodes: Option<Arc<HashSet<String>>>,
    pub(crate) systemd: SystemdBroker,
    pub(crate) process: SnapshotBroker<ProcessResponse>,
    pub(crate) dhcp: SnapshotBroker<DhcpResponse>,
    pub(crate) users: SnapshotBroker<UsersResponse>,
    pub(crate) dae: SnapshotBroker<DaeResponse>,
    pub(crate) firewall: SnapshotBroker<FirewallResponse>,
    pub(crate) hardware_assets: SnapshotBroker<HardwareAssetsResponse>,
    pub(crate) ports: SnapshotBroker<PortsResponse>,
    pub(crate) packages: SnapshotBroker<PackagesResponse>,
    pub(crate) disk: SnapshotBroker<DiskResponse>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn telemetry_window(hello: &HelloReq) -> (u32, u64) {
    (
        hello.max_in_flight_batches.clamp(1, 32),
        hello.max_in_flight_bytes.clamp(64 * 1024, 1024 * 1024),
    )
}

impl NodeRegistry {
    pub(crate) fn with_terminals(
        config: HashMap<String, crate::config::TerminalTarget>,
        shell_nodes: Option<Vec<String>>,
    ) -> Self {
        Self {
            terminals: crate::terminal::Terminals::new(config),
            shell_nodes: shell_nodes.map(|ids| Arc::new(ids.into_iter().collect())),
            ..Self::default()
        }
    }

    pub(crate) fn shell_allowed(&self, node_id: &str) -> bool {
        self.shell_nodes
            .as_ref()
            .is_none_or(|ids| ids.contains(node_id))
    }

    pub fn takeover_conn(&self, node_id: &str, new_conn_id: &str) {
        if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                node.conn_id = Some(new_conn_id.to_string());
                node.online = true;
                node.supports_systemd = false;
                node.supports_process = false;
                node.supports_terminal = false;
                node.supports_shell = false;
                node.supports_dhcp = false;
                node.supports_users = false;
                node.supports_dae = false;
                node.supports_firewall = false;
                node.supports_disk = false;
                node.supports_hardware_assets = false;
                node.supports_ports = false;
                node.supports_packages = false;
                node.supports_system_logs = false;
            }
        }
    }

    pub fn on_hello(&self, hello: &HelloReq, conn_id: &str, acked_seq: u64) {
        let now = now_ms();
        if let Ok(mut guard) = self.nodes.lock() {
            let entry = guard
                .entry(hello.node_id.clone())
                .or_insert_with(|| NodeRecord {
                    node_id: hello.node_id.clone(),
                    online: true,
                    conn_id: Some(conn_id.to_string()),
                    session_id: hello.session_id.clone(),
                    session_changes: 0,
                    session_started_at_ms: now,
                    agent_version: hello.agent_version.clone(),
                    hostname: hello.hostname.clone(),
                    kernel_release: hello.kernel_release.clone(),
                    arch: hello.arch.clone(),
                    config_version: hello.config_version,
                    capabilities: hello.capabilities.clone(),
                    modules: Vec::new(),
                    buffer: None,
                    active_leases_count: 0,
                    connected_at_ms: now,
                    last_seen_ms: now,
                    last_sample_at_ms: None,
                    acked_seq,
                    telemetry_window: telemetry_window(hello),
                    supports_systemd: hello.supports_systemd,
                    supports_process: hello.supports_process,
                    supports_terminal: hello.supports_terminal,
                    supports_shell: false,
                    shell: None,
                    supports_dhcp: hello.supports_dhcp,
                    supports_users: hello.supports_users,
                    supports_dae: hello.supports_dae,
                    supports_firewall: hello.supports_firewall,
                    supports_disk: hello.supports_disk,
                    supports_hardware_assets: hello.supports_hardware_assets,
                    supports_ports: hello.supports_ports,
                    supports_packages: hello.supports_packages,
                    supports_system_logs: hello.supports_system_logs,
                });
            if entry.session_id != hello.session_id {
                entry.session_changes = entry.session_changes.saturating_add(1);
                entry.session_started_at_ms = now;
            }
            entry.online = true;
            entry.conn_id = Some(conn_id.to_string());
            entry.session_id = hello.session_id.clone();
            entry.agent_version = hello.agent_version.clone();
            entry.hostname = hello.hostname.clone();
            entry.kernel_release = hello.kernel_release.clone();
            entry.arch = hello.arch.clone();
            entry.config_version = hello.config_version;
            entry.capabilities = hello.capabilities.clone();
            entry.connected_at_ms = now;
            entry.last_seen_ms = now;
            entry.acked_seq = acked_seq;
            entry.telemetry_window = telemetry_window(hello);
            entry.supports_systemd = hello.supports_systemd;
            entry.supports_process = hello.supports_process;
            entry.supports_terminal = hello.supports_terminal;
            entry.supports_shell = hello.supports_shell && self.shell_allowed(&hello.node_id);
            // Allocate per authenticated node, retaining rate limits across reconnects.
            if entry.supports_shell {
                entry
                    .shell
                    .get_or_insert_with(|| Arc::new(crate::terminal::Target::new(())));
            }
            entry.supports_dhcp = hello.supports_dhcp;
            entry.supports_users = hello.supports_users;
            entry.supports_dae = hello.supports_dae;
            entry.supports_firewall = hello.supports_firewall;
            entry.supports_disk = hello.supports_disk;
            entry.supports_hardware_assets = hello.supports_hardware_assets;
            entry.supports_ports = hello.supports_ports;
            entry.supports_packages = hello.supports_packages;
            entry.supports_system_logs = hello.supports_system_logs;
        }
    }

    // Check and attach under the same lock as connection takeover. An older
    // RPC must never displace the new connection's waiting SSH stream.
    pub(crate) fn attach_terminal(
        &self,
        node_id: &str,
        conn_id: &str,
    ) -> Result<crate::terminal::Listener, QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        if !node.supports_terminal || node.conn_id.as_deref() != Some(conn_id) {
            return Err(QueryError::Unsupported);
        }
        self.terminals
            .get(node_id)
            .ok_or(QueryError::Denied)?
            .attach(conn_id)
            .ok_or(QueryError::Busy)
    }

    pub(crate) fn attach_shell(
        &self,
        node_id: &str,
        conn_id: &str,
    ) -> Result<crate::terminal::Listener<()>, QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        if !node.supports_shell || node.conn_id.as_deref() != Some(conn_id) {
            return Err(QueryError::Unsupported);
        }
        node.shell
            .clone()
            .ok_or(QueryError::Denied)?
            .attach(conn_id)
            .ok_or(QueryError::Busy)
    }

    pub(crate) fn supports_process_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_process && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn process_peer(
        &self,
        node_id: &str,
    ) -> Result<(String, SnapshotPeer<ProcessResponse>), QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_process {
            return Err(QueryError::Unsupported);
        }
        Ok((conn_id.to_owned(), self.process.peer(conn_id)?))
    }

    pub(crate) fn supports_dhcp_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_dhcp && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn dhcp_peer(
        &self,
        node_id: &str,
    ) -> Result<SnapshotPeer<DhcpResponse>, QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_dhcp {
            return Err(QueryError::Unsupported);
        }
        self.dhcp.peer(conn_id)
    }

    pub(crate) fn supports_disk_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_disk && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn disk_peer(
        &self,
        node_id: &str,
    ) -> Result<SnapshotPeer<DiskResponse>, QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_disk {
            return Err(QueryError::Unsupported);
        }
        self.disk.peer(conn_id)
    }

    pub(crate) fn supports_hardware_assets_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| {
                node.supports_hardware_assets && node.conn_id.as_deref() == Some(conn_id)
            })
    }

    pub(crate) fn hardware_assets_peer(
        &self,
        node_id: &str,
    ) -> Result<(String, SnapshotPeer<HardwareAssetsResponse>), QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_hardware_assets {
            return Err(QueryError::Unsupported);
        }
        Ok((conn_id.to_owned(), self.hardware_assets.peer(conn_id)?))
    }

    pub(crate) fn supports_ports_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_ports && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn ports_peer(
        &self,
        node_id: &str,
    ) -> Result<(String, SnapshotPeer<PortsResponse>), QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_ports {
            return Err(QueryError::Unsupported);
        }
        Ok((conn_id.to_owned(), self.ports.peer(conn_id)?))
    }

    pub(crate) fn supports_packages_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_packages && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn packages_peer(
        &self,
        node_id: &str,
    ) -> Result<(String, SnapshotPeer<PackagesResponse>), QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_packages {
            return Err(QueryError::Unsupported);
        }
        Ok((conn_id.to_owned(), self.packages.peer(conn_id)?))
    }

    pub(crate) fn supports_firewall_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_firewall && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn firewall_peer(
        &self,
        node_id: &str,
    ) -> Result<(String, SnapshotPeer<FirewallResponse>), QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_firewall {
            return Err(QueryError::Unsupported);
        }
        Ok((conn_id.to_owned(), self.firewall.peer(conn_id)?))
    }

    pub(crate) fn supports_dae_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_dae && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn dae_peer(
        &self,
        node_id: &str,
    ) -> Result<(String, SnapshotPeer<DaeResponse>), QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_dae {
            return Err(QueryError::Unsupported);
        }
        Ok((conn_id.to_owned(), self.dae.peer(conn_id)?))
    }

    pub(crate) fn supports_users_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_users && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn users_peer(
        &self,
        node_id: &str,
    ) -> Result<SnapshotPeer<UsersResponse>, QueryError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(QueryError::NotFound)?;
        let conn_id = node.conn_id.as_deref().ok_or(QueryError::Offline)?;
        if !node.supports_users {
            return Err(QueryError::Unsupported);
        }
        self.users.peer(conn_id)
    }

    pub(crate) fn supports_systemd_on(&self, node_id: &str, conn_id: &str) -> bool {
        self.nodes
            .lock()
            .expect("node registry mutex poisoned")
            .get(node_id)
            .is_some_and(|node| node.supports_systemd && node.conn_id.as_deref() == Some(conn_id))
    }

    pub(crate) fn systemd_peer(
        &self,
        node_id: &str,
        system_logs: bool,
    ) -> Result<SystemdPeer, SystemdError> {
        let nodes = self.nodes.lock().expect("node registry mutex poisoned");
        let node = nodes.get(node_id).ok_or(SystemdError::UnknownNode)?;
        let conn_id = node.conn_id.as_deref().ok_or(SystemdError::Offline)?;
        if !node.supports_systemd || (system_logs && !node.supports_system_logs) {
            return Err(SystemdError::Unsupported);
        }
        self.systemd.peer(conn_id)
    }

    pub(crate) fn telemetry_window_for_conn(
        &self,
        node_id: &str,
        conn_id: &str,
    ) -> Option<(u32, u64)> {
        let nodes = self.nodes.lock().ok()?;
        let node = nodes.get(node_id)?;
        (node.conn_id.as_deref() == Some(conn_id)).then_some(node.telemetry_window)
    }

    pub fn on_status_report(&self, node_id: &str, report: &NodeStatusReport) {
        let now = now_ms();
        if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                node.config_version = report.config_version;
                node.modules = report.modules.clone();
                node.buffer = report.buffer;
                node.active_leases_count = report.active_leases;
                node.last_seen_ms = now;
            }
        }
    }

    pub fn on_status_report_for_conn(
        &self,
        node_id: &str,
        conn_id: &str,
        report: &NodeStatusReport,
    ) -> bool {
        let now = now_ms();
        if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                if node.conn_id.as_deref() != Some(conn_id) {
                    return false;
                }
                node.config_version = report.config_version;
                node.modules = report.modules.clone();
                node.buffer = report.buffer;
                node.active_leases_count = report.active_leases;
                node.last_seen_ms = now;
                return true;
            }
        }
        false
    }

    pub fn on_telemetry_committed(
        &self,
        node_id: &str,
        session_id: &[u8],
        acked_seq: u64,
        latest_sample_ms: Option<i64>,
    ) {
        let now = now_ms();
        if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                node.last_seen_ms = now;
                if node.session_id.as_slice() == session_id {
                    node.acked_seq = node.acked_seq.max(acked_seq);
                }
                if let Some(ts) = latest_sample_ms {
                    node.last_sample_at_ms =
                        Some(node.last_sample_at_ms.map(|p| p.max(ts)).unwrap_or(ts));
                }
            }
        }
    }

    pub fn on_disconnect(&self, node_id: &str, conn_id: &str) -> bool {
        if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                if node.conn_id.as_deref() == Some(conn_id) {
                    node.online = false;
                    node.conn_id = None;
                    node.last_seen_ms = now_ms();
                    return true;
                }
            }
        }
        false
    }

    pub fn list(&self) -> Vec<NodeRecord> {
        let mut out: Vec<NodeRecord> = self
            .nodes
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        out
    }

    pub fn register_control_sender(
        &self,
        node_id: &str,
        conn_id: &str,
        tx: mpsc::Sender<Result<HubControl, Status>>,
    ) {
        if let Ok(mut guard) = self.controls.lock() {
            guard.insert(node_id.to_string(), (conn_id.to_string(), tx));
        }
    }

    pub fn remove_control_sender(&self, node_id: &str, conn_id: &str) {
        if let Ok(mut guard) = self.controls.lock() {
            if guard.get(node_id).map(|(c, _)| c.as_str()) == Some(conn_id) {
                guard.remove(node_id);
            }
        }
    }

    pub fn send_control(&self, node_id: &str, msg: HubControl) -> bool {
        let tx = self
            .controls
            .lock()
            .ok()
            .and_then(|g| g.get(node_id).map(|(_, tx)| tx.clone()));
        match tx {
            Some(tx) => tx.try_send(Ok(msg)).is_ok(),
            None => false,
        }
    }

    pub fn wait_config_ack(&self, node_id: &str, version: u64) -> oneshot::Receiver<ConfigAck> {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut guard) = self.config_waiters.lock() {
            guard
                .entry((node_id.to_string(), version))
                .or_default()
                .push(tx);
        }
        rx
    }

    pub fn on_config_ack_for_conn(&self, node_id: &str, conn_id: &str, ack: &ConfigAck) -> bool {
        let now = now_ms();
        let accepted = matches!(
            ConfigAckStatus::try_from(ack.status).unwrap_or(ConfigAckStatus::Unspecified),
            ConfigAckStatus::Applied | ConfigAckStatus::Clamped
        );
        let valid = if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                if node.conn_id.as_deref() != Some(conn_id) {
                    return false;
                }
                if accepted {
                    node.config_version = node.config_version.max(ack.version);
                }
                node.last_seen_ms = now;
                true
            } else {
                false
            }
        } else {
            return false;
        };
        if valid {
            if let Ok(mut waiters) = self.config_waiters.lock() {
                if let Some(list) = waiters.remove(&(node_id.to_string(), ack.version)) {
                    for w in list {
                        let _ = w.send(ack.clone());
                    }
                }
            }
        }
        valid
    }

    pub fn get(&self, node_id: &str) -> Option<NodeRecord> {
        self.nodes.lock().ok().and_then(|g| g.get(node_id).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shell_targets_are_isolated_and_respect_explicit_restrictions() {
        let hello = |id: &str| HelloReq {
            node_id: id.into(),
            supports_shell: true,
            ..Default::default()
        };
        let registry = NodeRegistry::default();
        registry.on_hello(&hello("a"), "a1", 0);
        registry.on_hello(&hello("b"), "b1", 0);
        let a = registry.get("a").unwrap().shell.unwrap();
        let b = registry.get("b").unwrap().shell.unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        registry.on_hello(&hello("a"), "a2", 0);
        assert!(Arc::ptr_eq(&a, &registry.get("a").unwrap().shell.unwrap()));
        for ids in [vec![], vec!["b".into()]] {
            let restricted = NodeRegistry::with_terminals(HashMap::new(), Some(ids));
            restricted.on_hello(&hello("a"), "a1", 0);
            assert!(restricted.get("a").unwrap().shell.is_none());
            assert!(restricted.attach_shell("a", "a1").is_err());
        }
    }

    #[test]
    fn delayed_terminal_stream_cannot_displace_new_connection() {
        let registry = NodeRegistry::with_terminals(
            HashMap::from([(
                "node".into(),
                crate::config::TerminalTarget {
                    user: "operator".into(),
                    host_key_sha256: String::new(),
                },
            )]),
            Some(vec!["node".into()]),
        );
        let hello = HelloReq {
            node_id: "node".into(),
            supports_terminal: true,
            supports_shell: true,
            ..Default::default()
        };
        registry.on_hello(&hello, "old", 0);
        registry.takeover_conn("node", "new");
        assert!(registry.attach_terminal("node", "new").is_err());
        assert!(registry.attach_shell("node", "new").is_err());
        registry.on_hello(&hello, "new", 0);
        let _shell = registry.attach_shell("node", "new").unwrap();
        assert!(registry.attach_shell("node", "old").is_err());
        let _listener = registry.attach_terminal("node", "new").unwrap();
        assert!(registry.attach_terminal("node", "old").is_err());
        assert!(registry
            .terminals
            .get("node")
            .unwrap()
            .connect("new")
            .is_ok());
    }

    #[test]
    fn system_log_capability_does_not_survive_takeover_by_service_only_agent() {
        let registry = NodeRegistry::default();
        let mut hello = HelloReq {
            node_id: "node".into(),
            supports_systemd: true,
            supports_system_logs: true,
            ..Default::default()
        };
        registry.on_hello(&hello, "old", 0);
        assert!(matches!(
            registry.systemd_peer("node", true),
            Err(SystemdError::Unavailable)
        ));
        registry.takeover_conn("node", "new");
        hello.supports_system_logs = false;
        registry.on_hello(&hello, "new", 0);
        assert!(matches!(
            registry.systemd_peer("node", true),
            Err(SystemdError::Unsupported)
        ));
        assert!(matches!(
            registry.systemd_peer("node", false),
            Err(SystemdError::Unavailable)
        ));
        registry.on_disconnect("node", "new");
        assert!(matches!(
            registry.systemd_peer("node", true),
            Err(SystemdError::Offline)
        ));
    }
}
