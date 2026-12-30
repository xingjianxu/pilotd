//! A fixed set of native API resources feeds the overview and periodic sampling.

use pilotd_proto::dae::{
    Group, Health, Node, Outbound, Overview, Runtime, Snapshot, MAX_GROUPS, MAX_NODES, MAX_ROWS,
    MAX_TEXT,
};
use serde::Deserialize;

use super::{section, text, Client, UInt64};

#[derive(Deserialize)]
struct Version {
    api: Api,
    engine: Engine,
}

#[derive(Deserialize)]
struct Api {
    major: u32,
}

#[derive(Deserialize)]
struct Engine {
    name: String,
    version: String,
}

#[derive(Deserialize)]
struct NativeRuntime {
    instance_id: String,
    lifecycle: Lifecycle,
    generation: Option<Generation>,
    datapath: Option<Datapath>,
    traffic: Option<Traffic>,
}

#[derive(Deserialize)]
struct Lifecycle {
    state: String,
    uptime_seconds: Option<UInt64>,
}

#[derive(Deserialize)]
struct Generation {
    active_id: String,
}

#[derive(Deserialize)]
struct Datapath {
    state: String,
}

#[derive(Default, Deserialize)]
struct Traffic {
    observed_by: Option<String>,
    counter_since: Option<String>,
    connections: Option<Connections>,
    bytes: Option<ByteTotals>,
    rates: Option<Rates>,
}

#[derive(Default, Deserialize)]
struct Connections {
    tcp: Option<u64>,
    udp: Option<u64>,
}

#[derive(Default, Deserialize)]
struct ByteTotals {
    upload: Option<UInt64>,
    download: Option<UInt64>,
}

#[derive(Default, Deserialize)]
struct Rates {
    upload_bytes_per_second: Option<UInt64>,
    download_bytes_per_second: Option<UInt64>,
}

#[derive(Deserialize)]
struct NativeOutbounds {
    counter_since: Option<String>,
    outbounds: Vec<NativeOutbound>,
}

#[derive(Deserialize)]
struct NativeOutbound {
    name: String,
    kind: String,
    active_connections: u64,
    upload_bytes: UInt64,
    download_bytes: UInt64,
    errors: Option<UInt64>,
}

#[derive(Deserialize)]
struct NativeGroup {
    id: String,
    name: String,
    policy: Policy,
    member_count: u32,
    selection: Option<Selection>,
}

#[derive(Deserialize)]
struct Policy {
    kind: String,
    native: Option<String>,
}

#[derive(Default, Deserialize)]
struct Selection {
    tcp_member_id: Option<String>,
    udp_member_id: Option<String>,
}

#[derive(Deserialize)]
struct NodePage {
    nodes: Vec<NativeNode>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct NativeNode {
    id: String,
    name: String,
    protocol: Option<String>,
    #[serde(default)]
    group_ids: Vec<String>,
    #[serde(default)]
    health: Vec<NativeHealth>,
}

#[derive(Deserialize)]
struct NativeHealth {
    transport: String,
    purpose: String,
    ip_version: String,
    state: String,
    observed_at: String,
    latency_ms: Option<f64>,
    moving_avg_ms: Option<f64>,
    avg10_ms: Option<f64>,
}

pub(super) fn read(client: &Client, snapshot: &mut Snapshot) -> Result<(), &'static str> {
    let runtime: NativeRuntime = client.get("/api/v1/runtime")?;
    let (runtime, counter_since) = runtime.project()?;
    let version = match client.overview_section::<Version>("/api/v1/version") {
        Ok(response) if response.api.major != 1 || response.engine.name != "dae" => {
            return Err("unsupported")
        }
        result => section(snapshot, "version", result.map(|r| text(r.engine.version))),
    };
    let mut overview = Overview {
        version,
        counter_since,
        ..Overview::default()
    };
    let outbounds = client
        .overview_section::<NativeOutbounds>("/api/v1/runtime/outbounds")
        .and_then(NativeOutbounds::project);
    if let Some((outbounds, since, truncated)) = section(snapshot, "outbounds", outbounds) {
        overview.outbounds = outbounds;
        overview.counter_since = since.or(overview.counter_since);
        snapshot.truncated |= truncated;
    }
    let groups = client
        .overview_section::<Vec<NativeGroup>>("/api/v1/groups")
        .and_then(|mut groups| {
            let truncated = truncate(&mut groups, MAX_GROUPS);
            let groups = groups
                .into_iter()
                .map(NativeGroup::project)
                .collect::<Result<_, _>>()?;
            Ok((groups, truncated))
        });
    if let Some((groups, truncated)) = section(snapshot, "groups", groups) {
        overview.groups = groups;
        snapshot.truncated |= truncated;
    }
    let nodes = client
        .overview_section::<NodePage>("/api/v1/nodes?limit=256")
        .and_then(NodePage::project);
    if let Some((nodes, truncated)) = section(snapshot, "nodes", nodes) {
        overview.nodes = nodes;
        snapshot.truncated |= truncated;
    }

    // The native API serves each resource separately. Never publish a
    // composite view or infer a switch across a concurrent reload/restart.
    let latest: NativeRuntime = client.get("/api/v1/runtime")?;
    let (latest, _) = latest.project()?;
    if latest.instance_id != runtime.instance_id
        || latest.generation_id != runtime.generation_id
        || latest.state != runtime.state
    {
        return Err("unavailable");
    }
    overview.runtime = Some(runtime);
    snapshot.overview = Some(overview);
    Ok(())
}

fn id(value: String) -> Result<String, &'static str> {
    if value.is_empty() || value.len() > MAX_TEXT || value.chars().any(char::is_control) {
        Err("invalid_response")
    } else {
        Ok(value)
    }
}

fn truncate<T>(values: &mut Vec<T>, limit: usize) -> bool {
    let truncated = values.len() > limit;
    values.truncate(limit);
    truncated
}

impl NativeRuntime {
    fn project(self) -> Result<(Runtime, Option<String>), &'static str> {
        let traffic = self.traffic.unwrap_or_default();
        let connections = traffic.connections.unwrap_or_default();
        let bytes = traffic.bytes.unwrap_or_default();
        let rates = traffic.rates.unwrap_or_default();
        Ok((
            Runtime {
                instance_id: id(self.instance_id)?,
                state: id(self.lifecycle.state)?,
                uptime_seconds: self.lifecycle.uptime_seconds.and_then(UInt64::value),
                generation_id: self
                    .generation
                    .map(|generation| id(generation.active_id))
                    .transpose()?
                    .unwrap_or_default(),
                datapath_state: self
                    .datapath
                    .map(|datapath| text(datapath.state))
                    .unwrap_or_default(),
                observed_by: traffic.observed_by.map(text).unwrap_or_default(),
                tcp: connections.tcp,
                udp: connections.udp,
                upload_bytes: bytes.upload.and_then(UInt64::value),
                download_bytes: bytes.download.and_then(UInt64::value),
                upload_bps: rates.upload_bytes_per_second.and_then(UInt64::value),
                download_bps: rates.download_bytes_per_second.and_then(UInt64::value),
            },
            traffic.counter_since.map(id).transpose()?,
        ))
    }
}

impl NativeOutbounds {
    fn project(mut self) -> Result<(Vec<Outbound>, Option<String>, bool), &'static str> {
        let truncated = truncate(&mut self.outbounds, MAX_ROWS);
        let rows = self
            .outbounds
            .into_iter()
            .map(|row| -> Result<_, &'static str> {
                Ok(Outbound {
                    name: id(row.name)?,
                    kind: id(row.kind)?,
                    active_connections: row.active_connections,
                    upload_bytes: row.upload_bytes.value().ok_or("invalid_response")?,
                    download_bytes: row.download_bytes.value().ok_or("invalid_response")?,
                    errors: row.errors.and_then(UInt64::value),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok((rows, self.counter_since.map(id).transpose()?, truncated))
    }
}

impl NativeGroup {
    fn project(self) -> Result<Group, &'static str> {
        let selection = self.selection.unwrap_or_default();
        Ok(Group {
            id: id(self.id)?,
            name: text(self.name),
            policy: text(
                self.policy
                    .native
                    .filter(|value| !value.is_empty())
                    .unwrap_or(self.policy.kind),
            ),
            member_count: self.member_count,
            tcp_member_id: selection.tcp_member_id.map(id).transpose()?,
            udp_member_id: selection.udp_member_id.map(id).transpose()?,
        })
    }
}

impl NodePage {
    fn project(mut self) -> Result<(Vec<Node>, bool), &'static str> {
        let mut truncated = truncate(&mut self.nodes, MAX_NODES) || self.next_cursor.is_some();
        let nodes = self
            .nodes
            .into_iter()
            .map(|mut node| -> Result<_, &'static str> {
                truncated |= truncate(&mut node.group_ids, MAX_GROUPS);
                truncated |= truncate(&mut node.health, 12);
                let mut health = Vec::with_capacity(node.health.len());
                for sample in node.health {
                    let ip_version = match sample.ip_version.as_str() {
                        "4" | "ipv4" => "4",
                        "6" | "ipv6" => "6",
                        _ => {
                            truncated = true;
                            continue;
                        }
                    };
                    if !matches!(
                        (sample.transport.as_str(), sample.purpose.as_str()),
                        ("tcp", "data") | ("udp", "dns" | "data")
                    ) {
                        truncated = true;
                        continue;
                    }
                    health.push(Health {
                        transport: id(sample.transport)?,
                        purpose: id(sample.purpose)?,
                        ip_version: ip_version.into(),
                        state: id(sample.state)?,
                        observed_at: id(sample.observed_at)?,
                        latency_ms: sample.latency_ms.filter(|value| *value >= 0.0),
                        moving_avg_ms: sample.moving_avg_ms.filter(|value| *value >= 0.0),
                        avg10_ms: sample.avg10_ms.filter(|value| *value >= 0.0),
                    });
                }
                Ok(Node {
                    id: id(node.id)?,
                    name: text(node.name),
                    protocol: node.protocol.map(text),
                    group_ids: node
                        .group_ids
                        .into_iter()
                        .map(id)
                        .collect::<Result<_, _>>()?,
                    health,
                })
            })
            .collect::<Result<_, _>>()?;
        Ok((nodes, truncated))
    }
}
