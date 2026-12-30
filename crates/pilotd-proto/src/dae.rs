//! Allowlisted, transient projections of dae's native control-plane API.
//! There is intentionally no generic request path or upstream JSON payload.
use serde::{Deserialize, Serialize};

pub const MAX_BYTES: usize = 512 * 1024;
pub const MAX_NODES: usize = 256;
pub const MAX_GROUPS: usize = 128;
pub const MAX_ROWS: usize = 512;
pub const MAX_TEXT: usize = 256;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub view: String,
    pub collected_at_ms: i64,
    pub truncated: bool,
    pub errors: Vec<SectionError>,
    pub overview: Option<Overview>,
    pub connections: Option<Connections>,
    pub dns: Option<Dns>,
    pub diagnostics: Option<Diagnostics>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionError {
    pub section: String,
    pub code: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<LocalProcess>,
    pub version: Option<String>,
    pub runtime: Option<Runtime>,
    pub counter_since: Option<String>,
    pub outbounds: Vec<Outbound>,
    pub groups: Vec<Group>,
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalProcess {
    pub pid: u32,
    pub uptime_seconds: Option<u64>,
    pub rss_bytes: Option<u64>,
    pub threads: u32,
    pub api_status: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub instance_id: String,
    pub state: String,
    pub uptime_seconds: Option<u64>,
    pub generation_id: String,
    pub datapath_state: String,
    pub observed_by: String,
    pub tcp: Option<u64>,
    pub udp: Option<u64>,
    pub upload_bytes: Option<u64>,
    pub download_bytes: Option<u64>,
    pub upload_bps: Option<u64>,
    pub download_bps: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outbound {
    pub name: String,
    pub kind: String,
    pub active_connections: u64,
    pub upload_bytes: u64,
    pub download_bytes: u64,
    pub errors: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub policy: String,
    pub member_count: u32,
    pub tcp_member_id: Option<String>,
    pub udp_member_id: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub protocol: Option<String>,
    pub group_ids: Vec<String>,
    pub health: Vec<Health>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub transport: String,
    pub purpose: String,
    pub ip_version: String,
    pub state: String,
    pub latency_ms: Option<f64>,
    pub moving_avg_ms: Option<f64>,
    pub avg10_ms: Option<f64>,
    pub observed_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connections {
    pub visibility: String,
    pub total_tcp: u64,
    pub total_udp: u64,
    pub rows: Vec<Connection>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub source_ip: Option<String>,
    pub id: String,
    pub transport: String,
    pub state: String,
    pub src: Option<String>,
    pub dst: Option<String>,
    pub domain: Option<String>,
    pub outbound: Option<String>,
    pub group_id: Option<String>,
    pub node_id: Option<String>,
    pub chain_source: Option<String>,
    pub upload_bytes: Option<u64>,
    pub download_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dns {
    pub total_entries: Option<u64>,
    pub capacity: Option<u64>,
    pub total_records: Option<u64>,
    pub entries: Vec<CacheEntry>,
    pub records: Vec<DnsRecord>,
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheEntry {
    pub domain: String,
    pub qtype: String,
    pub status: String,
    pub answers: Vec<String>,
    pub expires_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DnsRecord {
    pub observed_at: String,
    pub src: Option<String>,
    pub domain: String,
    pub qtype: String,
    pub status: String,
    pub cached: bool,
    pub upstream: Option<String>,
    pub elapsed_ms: u64,
    pub answers: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// request, response or routing
    pub direction: String,
    pub index: u64,
    pub expression: String,
    pub action: String,
    pub upstream: Option<String>,
    pub kind: String,
    pub must: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostics {
    pub datapath: Option<Datapath>,
    pub generation_id: Option<String>,
    pub rules: Vec<Rule>,
    pub fallback: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Datapath {
    pub state: String,
    pub visibility: String,
    pub backend: Option<String>,
    pub health: Option<String>,
    pub programs: Option<String>,
    pub hooks: Option<String>,
    pub routing_state: Option<String>,
    pub routing_generation_id: Option<String>,
    pub epoch: Option<String>,
    pub maps_state: Option<String>,
    pub occupancy: Option<u64>,
    pub capacity: Option<u64>,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub name: String,
    pub kind: String,
    pub interface: Option<String>,
    pub direction: Option<String>,
    pub hook: Option<String>,
    pub state: String,
}

fn safe(value: &str) -> bool {
    value.len() <= MAX_TEXT && !value.chars().any(char::is_control)
}

fn optional(values: &[&Option<String>]) -> bool {
    values.iter().all(|v| v.as_deref().is_none_or(safe))
}

impl Snapshot {
    /// Check again at the Hub trust boundary, including the requested view.
    /// The transport enforces MAX_BYTES before attempting deserialization.
    pub fn validate(&self, requested: &str) -> bool {
        if self.view != requested
            || !(1..=253_402_300_799_999).contains(&self.collected_at_ms)
            || self.errors.len() > 8
            || !self.errors.iter().all(|e| e.valid_for(requested))
        {
            return false;
        }
        match (
            requested,
            &self.overview,
            &self.connections,
            &self.dns,
            &self.diagnostics,
        ) {
            ("overview", Some(data), None, None, None) => data.valid(),
            ("connections", None, Some(data), None, None) => data.valid(),
            ("dns", None, None, Some(data), None) => data.valid(),
            ("diagnostics", None, None, None, Some(data)) => data.valid(),
            _ => false,
        }
    }
}

impl SectionError {
    fn valid_for(&self, view: &str) -> bool {
        matches!(
            (view, self.section.as_str()),
            (
                "overview",
                "version" | "runtime" | "outbounds" | "groups" | "nodes"
            ) | ("connections", "connections")
                | ("dns", "cache" | "log" | "dns_rules")
                | ("diagnostics", "datapath" | "rules")
        ) && matches!(
            self.code.as_str(),
            "disabled"
                | "denied"
                | "unsupported"
                | "unavailable"
                | "timeout"
                | "busy"
                | "invalid_response"
                | "too_large"
        )
    }
}

impl Overview {
    fn valid(&self) -> bool {
        if let Some(process) = &self.process {
            return process.pid > 0
                && process.threads > 0
                && matches!(
                    process.api_status.as_str(),
                    "unconfigured" | "permission_denied" | "unsupported"
                )
                && self.runtime.is_none()
                && self.version.is_none()
                && self.counter_since.is_none()
                && self.groups.is_empty()
                && self.nodes.is_empty()
                && self.outbounds.is_empty();
        }
        optional(&[&self.version, &self.counter_since])
            && self.runtime.as_ref().is_some_and(|r| {
                [
                    &r.instance_id,
                    &r.state,
                    &r.generation_id,
                    &r.datapath_state,
                    &r.observed_by,
                ]
                .into_iter()
                .all(|s| safe(s))
            })
            && self.outbounds.len() <= MAX_ROWS
            && self
                .outbounds
                .iter()
                .all(|r| !r.name.is_empty() && safe(&r.name) && safe(&r.kind))
            && self.groups.len() <= MAX_GROUPS
            && self.groups.iter().all(|g| {
                !g.id.is_empty()
                    && safe(&g.id)
                    && safe(&g.name)
                    && safe(&g.policy)
                    && optional(&[&g.tcp_member_id, &g.udp_member_id])
            })
            && self.nodes.len() <= MAX_NODES
            && self.nodes.iter().all(|n| {
                !n.id.is_empty()
                    && safe(&n.id)
                    && safe(&n.name)
                    && optional(&[&n.protocol])
                    && n.group_ids.len() <= MAX_GROUPS
                    && n.group_ids.iter().all(|s| safe(s))
                    && n.health.len() <= 12
                    && n.health.iter().all(Health::valid)
            })
    }
}

impl Health {
    fn valid(&self) -> bool {
        matches!(
            (self.transport.as_str(), self.purpose.as_str()),
            ("tcp", "data") | ("udp", "dns" | "data")
        ) && matches!(self.ip_version.as_str(), "4" | "6")
            && safe(&self.state)
            && safe(&self.observed_at)
            && [self.latency_ms, self.moving_avg_ms, self.avg10_ms]
                .into_iter()
                .flatten()
                .all(|v| v.is_finite() && v >= 0.0)
    }
}

impl Connections {
    fn valid(&self) -> bool {
        safe(&self.visibility)
            && self.rows.len() <= MAX_ROWS
            && self.rows.iter().all(|r| {
                safe(&r.id)
                    && safe(&r.state)
                    && matches!(r.transport.as_str(), "tcp" | "udp")
                    && optional(&[
                        &r.src,
                        &r.dst,
                        &r.domain,
                        &r.outbound,
                        &r.group_id,
                        &r.node_id,
                        &r.chain_source,
                    ])
                    && r.source_ip.as_ref().is_none_or(|ip| {
                        r.src
                            .as_ref()
                            .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
                            .is_some_and(|s| s.ip().to_canonical().to_string() == *ip)
                    })
                    && (r.node_id.is_none()
                        || (r.group_id.is_some()
                            && r.chain_source.as_deref() == Some("evaluation")))
            })
    }
}

impl Dns {
    fn valid(&self) -> bool {
        let answers = |a: &[String]| a.len() <= 16 && a.iter().all(|s| safe(s));
        self.entries.len() <= MAX_ROWS
            && self.records.len() <= MAX_ROWS
            && self.rules.len() <= MAX_ROWS
            && self.entries.iter().all(|r| {
                safe(&r.domain)
                    && safe(&r.qtype)
                    && safe(&r.status)
                    && safe(&r.expires_at)
                    && answers(&r.answers)
            })
            && self.records.iter().all(|r| {
                safe(&r.observed_at)
                    && safe(&r.domain)
                    && safe(&r.qtype)
                    && safe(&r.status)
                    && optional(&[&r.src, &r.upstream])
                    && answers(&r.answers)
            })
            && self
                .rules
                .iter()
                .all(|r| r.valid() && matches!(r.direction.as_str(), "request" | "response"))
    }
}

impl Rule {
    fn valid(&self) -> bool {
        self.expression.len() <= 1024
            && !self.expression.chars().any(char::is_control)
            && safe(&self.action)
            && safe(&self.kind)
            && optional(&[&self.upstream])
    }
}

impl Diagnostics {
    fn valid(&self) -> bool {
        optional(&[&self.generation_id, &self.fallback])
            && self.rules.len() <= MAX_ROWS
            && self
                .rules
                .iter()
                .all(|r| r.valid() && r.direction == "routing")
            && self.datapath.as_ref().is_none_or(|d| {
                safe(&d.state)
                    && safe(&d.visibility)
                    && optional(&[
                        &d.backend,
                        &d.health,
                        &d.programs,
                        &d.hooks,
                        &d.routing_state,
                        &d.routing_generation_id,
                        &d.epoch,
                        &d.maps_state,
                    ])
                    && d.attachments.len() <= MAX_ROWS
                    && d.attachments.iter().all(|a| {
                        safe(&a.name)
                            && safe(&a.kind)
                            && safe(&a.state)
                            && optional(&[&a.interface, &a.direction, &a.hook])
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_requested_projection_may_travel() {
        let mut s = Snapshot {
            view: "dns".into(),
            collected_at_ms: 1,
            dns: Some(Dns::default()),
            ..Default::default()
        };
        assert!(s.validate("dns"));
        assert!(!s.validate("overview"));
        s.connections = Some(Connections::default());
        assert!(!s.validate("dns"));
        s.connections = None;
        s.errors.push(SectionError {
            section: "log".into(),
            code: "timeout".into(),
        });
        assert!(s.validate("dns"));
        s.errors[0].code = "untrusted upstream text".into();
        assert!(!s.validate("dns"));
        s.errors.clear();
        s.dns.as_mut().unwrap().entries = vec![CacheEntry::default(); MAX_ROWS + 1];
        assert!(!s.validate("dns"));
    }

    #[test]
    fn local_process_cannot_claim_native_traffic_or_arbitrary_errors() {
        let mut data = Overview {
            process: Some(LocalProcess {
                pid: 123,
                threads: 2,
                api_status: "unconfigured".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(data.valid());
        data.runtime = Some(Runtime::default());
        assert!(!data.valid());
        data.runtime = None;
        data.nodes.push(Node::default());
        assert!(!data.valid());
        data.nodes.clear();
        data.process.as_mut().unwrap().api_status = "upstream error text".into();
        assert!(!data.valid());
    }

    #[test]
    fn reject_ambiguous_connection_attribution() {
        let mut data = Connections::default();
        data.rows.push(Connection {
            transport: "tcp".into(),
            src: Some("[::ffff:192.0.2.1]:8300".into()),
            source_ip: Some("192.0.2.1".into()),
            group_id: Some("g_a".into()),
            node_id: Some("n_b".into()),
            chain_source: Some("evaluation".into()),
            ..Default::default()
        });
        assert!(data.valid());
        data.rows[0].source_ip = Some("192.0.2.2".into());
        assert!(!data.valid());
        data.rows[0].source_ip = None;
        data.rows[0].chain_source = None;
        assert!(!data.valid());
    }
}
