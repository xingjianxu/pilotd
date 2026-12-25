use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{BufferStats, HelloReq, ModuleCapability, ModuleStatus, NodeStatusReport};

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
}

#[derive(Clone, Default)]
pub struct NodeRegistry {
    nodes: Arc<Mutex<HashMap<String, NodeRecord>>>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl NodeRegistry {
    pub fn takeover_conn(&self, node_id: &str, new_conn_id: &str) {
        if let Ok(mut guard) = self.nodes.lock() {
            if let Some(node) = guard.get_mut(node_id) {
                node.conn_id = Some(new_conn_id.to_string());
                node.online = true;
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
        }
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

    pub fn get(&self, node_id: &str) -> Option<NodeRecord> {
        self.nodes.lock().ok().and_then(|g| g.get(node_id).cloned())
    }
}
