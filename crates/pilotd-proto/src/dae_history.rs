use serde::{Deserialize, Serialize};

pub const NODE_LATENCY: &str = "dae.node.latency_ms";
pub const NODE_AVAILABILITY: &str = "dae.node.availability";
pub const OUTBOUND_UPLOAD: &str = "dae.outbound.upload_bytes_rate";
pub const OUTBOUND_DOWNLOAD: &str = "dae.outbound.download_bytes_rate";
pub const SELECTION_CHANGE: &str = "dae.selection.change";
pub const MAX_SELECTION_BYTES: usize = 8 * 1024;
pub const MAX_INTERVAL_MS: u32 = 3_600_000;
// Allow up to half a period of scheduler jitter, matching Poll::continuous_interval_ms.
pub const MAX_COVERAGE_MS: u64 = MAX_INTERVAL_MS as u64 * 3 / 2;
pub const MAX_HISTORY_NODES: usize = 32;
pub const MAX_HISTORY_OUTBOUNDS: usize = 32;
pub const MAX_HISTORY_GROUPS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionChange {
    pub observed_at_ms: i64,
    pub group_id: String,
    pub group_name: String,
    pub protocol: String,
    pub from_node_id: String,
    pub to_node_id: String,
    pub from_node_name: Option<String>,
    pub to_node_name: Option<String>,
}

pub fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn valid_name(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 256
        && !value.chars().any(|c| c.is_control())
        && !value.contains("://")
}

impl SelectionChange {
    pub fn valid(&self) -> bool {
        self.observed_at_ms > 0
            && valid_id(&self.group_id)
            && valid_name(&self.group_name)
            && matches!(self.protocol.as_str(), "tcp" | "udp")
            && valid_id(&self.from_node_id)
            && valid_id(&self.to_node_id)
            && self.from_node_id != self.to_node_id
            && self.from_node_name.as_deref().is_none_or(valid_name)
            && self.to_node_name.as_deref().is_none_or(valid_name)
    }
}
