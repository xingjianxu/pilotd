//! Decode only the dae fields used by Pilotd's transient diagnostic views.

use std::net::{IpAddr, SocketAddr};

use pilotd_proto::dae::{self, Snapshot, MAX_TEXT};
use serde::Deserialize;

use super::{section, Client, UInt64};

const CONNECTIONS: &str = "/api/v1/connections?limit=100";
const DNS_CACHE: &str = "/api/v1/dns/cache?limit=100";
const DNS_LOG: &str = "/api/v1/dns/log?limit=100";
const DNS_RULES: &str = "/api/v1/dns/rules";
const DATAPATH: &str = "/api/v1/datapath?detail=full";
const ROUTES: &str = "/api/v1/rules";

const PAGE_ROWS: usize = 100;
const RULE_ROWS: usize = 100;
const ATTACHMENT_ROWS: usize = 64;
const ANSWER_ROWS: usize = 16;
const RULE_BYTES: usize = 1024;

#[derive(Deserialize)]
struct ConnectionList {
    visibility: Option<String>,
    truncated: bool,
    tcp: Vec<Connection>,
    udp: Vec<Connection>,
    total_tcp: u64,
    total_udp: u64,
}

#[derive(Deserialize)]
struct Connection {
    id: String,
    state: String,
    src: Option<String>,
    dst: Option<String>,
    domain: Option<String>,
    outbound: Option<String>,
    #[serde(default)]
    chain: Vec<String>,
    chain_source: Option<String>,
    upload_bytes: Option<UInt64>,
    download_bytes: Option<UInt64>,
}

#[derive(Deserialize)]
struct DnsCacheList {
    entries: Vec<DnsCacheEntry>,
    total: Option<u64>,
    next_cursor: Option<String>,
    usage: Option<DnsCacheUsage>,
}

#[derive(Deserialize)]
struct DnsCacheUsage {
    entries: Option<UInt64>,
    entry_capacity: Option<UInt64>,
}

#[derive(Deserialize)]
struct DnsCacheEntry {
    domain: String,
    #[serde(rename = "type")]
    record_type: String,
    status: Option<String>,
    expires_at: Option<String>,
    answers: Option<Vec<DnsAnswer>>,
}

#[derive(Deserialize)]
struct DnsLogList {
    records: Vec<DnsLogEntry>,
    total: Option<u64>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct DnsLogEntry {
    observed_at: Option<String>,
    src: Option<String>,
    question: DnsQuestion,
    status: Option<String>,
    cached: bool,
    upstream: Option<String>,
    elapsed_ms: u64,
    answers: Option<Vec<DnsAnswer>>,
}

#[derive(Deserialize)]
struct DnsQuestion {
    name: String,
    #[serde(rename = "type")]
    record_type: String,
}

#[derive(Deserialize)]
struct DnsAnswer {
    #[serde(rename = "type")]
    record_type: String,
    data: String,
}

#[derive(Deserialize)]
struct DnsRuleList {
    request: Vec<Rule>,
    response: Vec<Rule>,
}

#[derive(Deserialize)]
struct RouteList {
    generation_id: Option<String>,
    rules: Vec<Rule>,
    fallback: Option<RouteFallback>,
}

#[derive(Deserialize)]
struct RouteFallback {
    outbound: String,
}

#[derive(Deserialize)]
struct Rule {
    index: u64,
    #[serde(default)]
    expression: String,
    action: Option<String>,
    upstream: Option<String>,
    outbound: Option<String>,
    kind: Option<String>,
    must: Option<bool>,
}

#[derive(Deserialize)]
struct Datapath {
    state: String,
    visibility: Option<String>,
    ebpf: Option<Ebpf>,
}

#[derive(Deserialize)]
struct Ebpf {
    backend: Option<String>,
    programs: Option<String>,
    hooks: Option<String>,
    health: Option<String>,
    routing: Option<EbpfRouting>,
    #[serde(default)]
    attachments: Vec<Attachment>,
    maps: Option<EbpfMaps>,
}

#[derive(Deserialize)]
struct EbpfRouting {
    state: Option<String>,
    generation_id: Option<String>,
    epoch: Option<String>,
}

#[derive(Deserialize)]
struct Attachment {
    name: String,
    kind: Option<String>,
    interface: Option<String>,
    direction: Option<String>,
    hook: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct EbpfMaps {
    state: Option<String>,
    conn_state: Option<MapOccupancy>,
}

#[derive(Deserialize)]
struct MapOccupancy {
    occupancy: Option<u64>,
    capacity: u64,
    occupancy_known: bool,
}

fn printable(value: String, max_bytes: usize) -> Option<String> {
    (!value.is_empty()
        && value.len() <= max_bytes
        && !value.contains("://")
        && !value.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }))
    .then_some(value)
}

fn label(value: Option<String>) -> Option<String> {
    printable(value?, MAX_TEXT)
}

fn opaque(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TEXT
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

fn dae_id(value: Option<&String>, prefix: &str) -> Option<String> {
    let value = value?;
    let digest = value.strip_prefix(prefix)?;
    (digest.len() == 12 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.clone())
}

fn dns_name(value: &str) -> Option<String> {
    let name = value.strip_suffix('.').unwrap_or(value);
    (name.len() <= 253
        && name.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        }))
    .then(|| name.to_ascii_lowercase())
}

fn is_endpoint(value: &str) -> bool {
    value.parse::<IpAddr>().is_ok() || value.parse::<SocketAddr>().is_ok()
}

fn dns_upstream(value: Option<String>) -> Option<String> {
    let value = value?;
    let Some((scheme, resource)) = value.split_once("://") else {
        return printable(value, MAX_TEXT);
    };
    if !matches!(
        scheme,
        "udp" | "tcp" | "tcp+udp" | "tls" | "quic" | "https" | "h3"
    ) {
        return None;
    }
    // The resolver returns a destination URI. The host and port identify the
    // upstream in the UI. A path or query may carry credentials.
    let authority = resource.split(['/', '?', '#']).next()?;
    let destination = if let Ok(address) = authority.parse::<SocketAddr>() {
        SocketAddr::new(address.ip(), address.port()).to_string()
    } else {
        let (host, port) = authority.rsplit_once(':')?;
        let host = dns_name(host)?;
        let port = port.parse::<u16>().ok()?;
        format!("{host}:{port}")
    };
    let origin = format!("{scheme}://{destination}");
    (origin.len() <= MAX_TEXT).then_some(origin)
}

fn record_type(value: String) -> Option<String> {
    (value.len() <= 16
        && !value.is_empty()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    .then_some(value)
}

fn time(value: Option<String>) -> Option<String> {
    let timestamp = value?;
    // Upstream produces RFC 3339. Accept its numeric fields and separators.
    (timestamp.len() >= 20
        && timestamp.len() <= 35
        && timestamp.bytes().all(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b':' | b'T' | b'Z' | b'.')
        }))
    .then_some(timestamp)
}

pub(super) fn read(
    client: &Client,
    view: &str,
    snapshot: &mut Snapshot,
) -> Result<(), &'static str> {
    match view {
        "connections" => read_connections(client, snapshot),
        "dns" => read_dns(client, snapshot),
        "diagnostics" => read_diagnostics(client, snapshot),
        _ => Err("invalid_view"),
    }
}

fn read_connections(client: &Client, snapshot: &mut Snapshot) -> Result<(), &'static str> {
    let list: ConnectionList = client.get(CONNECTIONS)?;
    snapshot.connections = Some(project_connections(list, &mut snapshot.truncated));
    Ok(())
}

fn project_connections(list: ConnectionList, truncated: &mut bool) -> dae::Connections {
    let mut rows = Vec::new();
    for (transport, entries, total) in [
        ("tcp", list.tcp, list.total_tcp),
        ("udp", list.udp, list.total_udp),
    ] {
        let offset = rows.len();
        if entries.len() > PAGE_ROWS {
            *truncated = true;
        }
        rows.extend(
            entries
                .into_iter()
                .take(PAGE_ROWS)
                .filter_map(|row| project_connection(row, transport)),
        );
        *truncated |= total > (rows.len() - offset) as u64;
    }
    *truncated |= list.truncated;
    dae::Connections {
        visibility: label(list.visibility).unwrap_or_else(|| "unknown".into()),
        total_tcp: list.total_tcp,
        total_udp: list.total_udp,
        rows,
    }
}

fn project_connection(raw: Connection, transport: &str) -> Option<dae::Connection> {
    if !opaque(&raw.id) {
        return None;
    }
    let source = raw
        .src
        .as_deref()
        .and_then(|value| value.parse::<SocketAddr>().ok());
    let source_ip = source.map(|addr| addr.ip().to_canonical().to_string());
    let src = raw.src.filter(|_| source.is_some());
    let dst = raw.dst.filter(|dst| dst.parse::<SocketAddr>().is_ok());
    let chain_source = label(raw.chain_source);
    // For dae's live flows, evaluation identifies the captured outbound and
    // dialer. The current group selection may change after this flow starts.
    let group_id = if chain_source.as_deref() == Some("evaluation") {
        dae_id(raw.chain.first(), "g_")
    } else {
        None
    };
    let node_id = group_id
        .as_ref()
        .and_then(|_| dae_id(raw.chain.get(1), "n_"));
    Some(dae::Connection {
        source_ip,
        id: raw.id,
        transport: transport.into(),
        state: printable(raw.state, MAX_TEXT).unwrap_or_else(|| "unknown".into()),
        src,
        dst,
        domain: raw.domain.as_deref().and_then(dns_name),
        outbound: label(raw.outbound),
        group_id,
        node_id,
        chain_source,
        upload_bytes: raw.upload_bytes.and_then(UInt64::value),
        download_bytes: raw.download_bytes.and_then(UInt64::value),
    })
}

fn read_dns(client: &Client, snapshot: &mut Snapshot) -> Result<(), &'static str> {
    let mut dns = dae::Dns::default();
    let mut success = false;
    if let Some(list) = section(snapshot, "cache", client.get::<DnsCacheList>(DNS_CACHE)) {
        project_cache(list, &mut dns, &mut snapshot.truncated);
        success = true;
    }
    if let Some(list) = section(snapshot, "log", client.get::<DnsLogList>(DNS_LOG)) {
        project_log(list, &mut dns, &mut snapshot.truncated);
        success = true;
    }
    if let Some(list) = section(snapshot, "dns_rules", client.get::<DnsRuleList>(DNS_RULES)) {
        dns.rules = project_rules(list.request, "request", &mut snapshot.truncated);
        dns.rules.extend(project_rules(
            list.response,
            "response",
            &mut snapshot.truncated,
        ));
        success = true;
    }
    if !success {
        return Err(section_failure(snapshot));
    }
    snapshot.dns = Some(dns);
    Ok(())
}

fn project_cache(list: DnsCacheList, dns: &mut dae::Dns, truncated: &mut bool) {
    let (entries, capacity) = list
        .usage
        .map(|usage| {
            (
                usage.entries.and_then(UInt64::value),
                usage.entry_capacity.and_then(UInt64::value),
            )
        })
        .unwrap_or_default();
    dns.total_entries = entries.or(list.total);
    dns.capacity = capacity;
    *truncated |= list.next_cursor.is_some() || list.entries.len() > PAGE_ROWS;
    let supplied = list.entries.len().min(PAGE_ROWS);
    dns.entries = list
        .entries
        .into_iter()
        .take(PAGE_ROWS)
        .filter_map(|entry| {
            Some(dae::CacheEntry {
                domain: dns_name(&entry.domain)?,
                qtype: record_type(entry.record_type)?,
                status: label(entry.status).unwrap_or_else(|| "unknown".into()),
                answers: project_answers(entry.answers, truncated),
                expires_at: time(entry.expires_at).unwrap_or_default(),
            })
        })
        .collect();
    *truncated |= dns.entries.len() < supplied;
}

fn project_log(list: DnsLogList, dns: &mut dae::Dns, truncated: &mut bool) {
    dns.total_records = list.total;
    *truncated |= list.next_cursor.is_some() || list.records.len() > PAGE_ROWS;
    let supplied = list.records.len().min(PAGE_ROWS);
    dns.records = list
        .records
        .into_iter()
        .take(PAGE_ROWS)
        .filter_map(|entry| {
            Some(dae::DnsRecord {
                observed_at: time(entry.observed_at).unwrap_or_default(),
                src: entry.src.filter(|src| is_endpoint(src)),
                domain: dns_name(&entry.question.name)?,
                qtype: record_type(entry.question.record_type)?,
                status: label(entry.status).unwrap_or_else(|| "unknown".into()),
                cached: entry.cached,
                upstream: if entry.cached {
                    None
                } else {
                    dns_upstream(entry.upstream)
                },
                elapsed_ms: entry.elapsed_ms,
                answers: project_answers(entry.answers, truncated),
            })
        })
        .collect();
    *truncated |= dns.records.len() < supplied;
}

fn project_answers(raw: Option<Vec<DnsAnswer>>, truncated: &mut bool) -> Vec<String> {
    let mut answers: Vec<_> = raw
        .unwrap_or_default()
        .into_iter()
        .filter_map(|raw| match raw.record_type.as_str() {
            "A" => raw
                .data
                .parse::<std::net::Ipv4Addr>()
                .ok()
                .map(|ip| ip.to_string()),
            "AAAA" => raw
                .data
                .parse::<std::net::Ipv6Addr>()
                .ok()
                .map(|ip| ip.to_string()),
            "CNAME" => dns_name(&raw.data),
            _ => None,
        })
        .take(ANSWER_ROWS + 1)
        .collect();
    if answers.len() > ANSWER_ROWS {
        answers.truncate(ANSWER_ROWS);
        *truncated = true;
    }
    answers
}

fn read_diagnostics(client: &Client, snapshot: &mut Snapshot) -> Result<(), &'static str> {
    let datapath = section(snapshot, "datapath", client.get::<Datapath>(DATAPATH));
    let routes = section(snapshot, "rules", client.get::<RouteList>(ROUTES));
    if datapath.is_none() && routes.is_none() {
        return Err(section_failure(snapshot));
    }

    let mut diagnostics = dae::Diagnostics {
        datapath: datapath.map(|path| project_datapath(path, &mut snapshot.truncated)),
        ..Default::default()
    };
    if let Some(routes) = routes {
        diagnostics.generation_id = label(routes.generation_id);
        diagnostics.rules = project_rules(routes.rules, "routing", &mut snapshot.truncated);
        diagnostics.fallback = label(routes.fallback.map(|fallback| fallback.outbound));
    }

    snapshot.diagnostics = Some(diagnostics);
    Ok(())
}

fn project_datapath(path: Datapath, truncated: &mut bool) -> dae::Datapath {
    let mut detail = dae::Datapath {
        state: printable(path.state, MAX_TEXT).unwrap_or_else(|| "unknown".into()),
        visibility: label(path.visibility).unwrap_or_else(|| "unknown".into()),
        ..Default::default()
    };
    if let Some(ebpf) = path.ebpf {
        detail.backend = label(ebpf.backend);
        detail.health = label(ebpf.health);
        detail.programs = label(ebpf.programs);
        detail.hooks = label(ebpf.hooks);
        if let Some(routing) = ebpf.routing {
            detail.routing_state = label(routing.state);
            detail.routing_generation_id = label(routing.generation_id);
            detail.epoch = label(routing.epoch);
        }
        if let Some(maps) = ebpf.maps {
            detail.maps_state = label(maps.state);
            if let Some(map) = maps.conn_state {
                detail.capacity = Some(map.capacity);
                detail.occupancy = map
                    .occupancy
                    .filter(|&value| map.occupancy_known && value <= map.capacity);
            }
        }

        *truncated |= ebpf.attachments.len() > ATTACHMENT_ROWS;
        let supplied = ebpf.attachments.len().min(ATTACHMENT_ROWS);
        detail.attachments = ebpf
            .attachments
            .into_iter()
            .take(ATTACHMENT_ROWS)
            .filter_map(|attachment| {
                Some(dae::Attachment {
                    name: printable(attachment.name, MAX_TEXT)?,
                    kind: label(attachment.kind).unwrap_or_else(|| "unknown".into()),
                    interface: label(attachment.interface),
                    direction: label(attachment.direction),
                    hook: label(attachment.hook),
                    state: label(attachment.state).unwrap_or_else(|| "unknown".into()),
                })
            })
            .collect();
        *truncated |= detail.attachments.len() < supplied;
    }
    detail
}

fn project_rules(raw: Vec<Rule>, direction: &str, truncated: &mut bool) -> Vec<dae::Rule> {
    *truncated |= raw.len() > RULE_ROWS;
    // Keep the fallback visible even when a long dictionary fills the page.
    let mut fallback = None;
    let mut rows = Vec::new();
    for rule in raw {
        if rule.kind.as_deref() == Some("fallback") {
            fallback = Some(rule);
        } else if rows.len() < RULE_ROWS {
            rows.push(rule);
        }
    }
    if let Some(rule) = fallback {
        rows.truncate(RULE_ROWS - 1);
        rows.push(rule);
    }
    rows.into_iter()
        .map(|rule| {
            let Rule {
                index,
                expression,
                action,
                upstream,
                outbound,
                kind,
                must,
            } = rule;
            *truncated |= expression.len() > RULE_BYTES;
            dae::Rule {
                direction: direction.into(),
                index,
                expression: printable(expression, RULE_BYTES).unwrap_or_default(),
                action: label(outbound.or(action)).unwrap_or_else(|| "unknown".into()),
                upstream: label(upstream),
                kind: label(kind).unwrap_or_else(|| "unknown".into()),
                must: must.unwrap_or(false),
            }
        })
        .collect()
}

fn section_failure(snapshot: &Snapshot) -> &'static str {
    snapshot
        .errors
        .iter()
        .map(|error| match error.code.as_str() {
            "denied" => "denied",
            "timeout" => "timeout",
            "invalid_response" => "invalid_response",
            "too_large" => "too_large",
            "unsupported" => "unsupported",
            "busy" => "busy",
            "disabled" => "disabled",
            _ => "unavailable",
        })
        .find(|&code| code != "unsupported")
        .unwrap_or("unsupported")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn decode<T: serde::de::DeserializeOwned>(fixture: Value) -> T {
        serde_json::from_value(fixture).expect("valid upstream fixture")
    }

    #[test]
    fn connection_identity_uses_only_the_flow_chain() {
        let list = decode(json!({
            "visibility": "partial",
            "truncated": false,
            "total_tcp": 1,
            "total_udp": 1,
            "tcp": [{
                "id": "c_f_42",
                "state": "active",
                "src": "[::ffff:192.0.2.10]:54321",
                "dst": "203.0.113.25:443",
                "domain": "Example.COM.",
                "outbound": "Hong Kong",
                "chain": ["g_111111111111", "n_222222222222"],
                "chain_source": "evaluation",
                "upload_bytes": "0",
                "download_bytes": "18446744073709551615"
            }],
            "udp": [{
                "id": "c_f_43",
                "state": "active",
                "src": "invalid",
                "outbound": "direct",
                "chain": ["g_111111111111", "n_222222222222"],
                "chain_source": "unknown",
                "upload_bytes": null
            }]
        }));
        let mut truncated = false;
        let view = project_connections(list, &mut truncated);
        assert!(!truncated);
        assert_eq!(view.visibility, "partial");
        let tcp = &view.rows[0];
        assert_eq!(tcp.source_ip.as_deref(), Some("192.0.2.10"));
        assert_eq!(tcp.src.as_deref(), Some("[::ffff:192.0.2.10]:54321"));
        assert_eq!(tcp.domain.as_deref(), Some("example.com"));
        assert_eq!(tcp.group_id.as_deref(), Some("g_111111111111"));
        assert_eq!(tcp.node_id.as_deref(), Some("n_222222222222"));
        assert_eq!(tcp.upload_bytes, Some(0));
        assert_eq!(tcp.download_bytes, Some(u64::MAX));
        let udp = &view.rows[1];
        assert_eq!(udp.src, None);
        assert_eq!(udp.source_ip, None);
        assert_eq!(udp.group_id, None);
        assert_eq!(udp.node_id, None);
        assert_eq!(udp.upload_bytes, None);

        assert!(Snapshot {
            view: "connections".into(),
            collected_at_ms: 1,
            connections: Some(view),
            ..Default::default()
        }
        .validate("connections"));
    }

    #[test]
    fn dns_drops_opaque_answer_data_and_raw_upstream_links() {
        let list = decode(json!({
            "entries": [{
                "domain": "Example.COM.",
                "type": "AAAA",
                "status": "positive",
                "expires_at": "2026-12-30T01:00:00Z",
                "answers": [
                    {"type": "AAAA", "data": "2001:0db8::20"},
                    {"type": "CNAME", "data": "Edge.EXAMPLE.COM."},
                    {"type": "TXT", "data": "opaque TXT data"},
                    {"type": "A", "data": "not an IPv4 address"}
                ]
            }],
            "total": 2,
            "next_cursor": "opaque cursor",
            "usage": {"entries": "4", "entry_capacity": "1024"}
        }));
        let log = decode(json!({
            "records": [{
                "observed_at": "2026-12-30T01:00:00Z",
                "src": "[2001:db8::1]:54321",
                "question": {"name": "example.com.", "type": "A"},
                "status": "NOERROR",
                "cached": false,
                "upstream": "https://user:password@invalid.test/dns-query",
                "elapsed_ms": 38,
                "answers": null
            }],
            "total": 1,
            "next_cursor": null
        }));
        let mut truncated = false;
        let mut dns = dae::Dns::default();
        project_cache(list, &mut dns, &mut truncated);
        project_log(log, &mut dns, &mut truncated);
        assert!(truncated);
        assert_eq!(dns.total_entries, Some(4));
        assert_eq!(dns.capacity, Some(1024));
        assert_eq!(dns.entries[0].answers, ["2001:db8::20", "edge.example.com"]);
        assert_eq!(dns.records[0].src.as_deref(), Some("[2001:db8::1]:54321"));
        assert_eq!(dns.records[0].upstream, None);
        assert_eq!(dns.records[0].elapsed_ms, 38);
        for (upstream, shown) in [
            ("udp://127.0.0.1:5454", "udp://127.0.0.1:5454"),
            (
                "https://DNS.Example.COM:443/path?key=private",
                "https://dns.example.com:443",
            ),
            ("tls://[2001:db8::1]:853", "tls://[2001:db8::1]:853"),
            ("fixture-dns", "fixture-dns"),
        ] {
            assert_eq!(dns_upstream(Some(upstream.into())).as_deref(), Some(shown));
        }
    }

    #[test]
    fn diagnostics_keep_fallback_and_hide_unknown_map_occupancy() {
        let path = decode(json!({
            "state": "active",
            "visibility": "partial",
            "ebpf": {
                "backend": "real",
                "programs": "loaded",
                "hooks": "attached",
                "routing": {"state": "published", "generation_id": "3", "epoch": "2"},
                "attachments": [{
                    "name": "dae_lan_ingress",
                    "kind": "interface",
                    "interface": "br-lan",
                    "direction": "ingress",
                    "state": "attached",
                    "cgroup": "/private/cgroup"
                }],
                "maps": {
                    "state": "partial",
                    "conn_state": {"occupancy": 5, "capacity": 100, "occupancy_known": false}
                },
                "last_error": "sensitive raw error"
            },
            "errors": [{"message": "sensitive error message"}]
        }));
        let mut raw: Vec<Rule> = (0..=RULE_ROWS)
            .map(|index| {
                decode(json!({
                    "index": index,
                    "expression": "domain(suffix: example.com)",
                    "outbound": "proxy",
                    "must": true,
                    "source": {"file": "/private/config.dae"},
                    "kind": "rule"
                }))
            })
            .collect();
        raw.push(decode(json!({
            "index": RULE_ROWS + 1,
            "expression": "fallback: direct",
            "outbound": "direct",
            "kind": "fallback"
        })));
        let mut truncated = false;
        let datapath = project_datapath(path, &mut truncated);
        let rules = project_rules(raw, "routing", &mut truncated);
        assert!(truncated);
        assert_eq!(datapath.routing_generation_id.as_deref(), Some("3"));
        assert_eq!(datapath.capacity, Some(100));
        assert_eq!(datapath.occupancy, None);
        assert_eq!(datapath.attachments[0].interface.as_deref(), Some("br-lan"));
        assert_eq!(rules.len(), RULE_ROWS);
        assert_eq!(rules.last().expect("fallback").kind, "fallback");
        assert!(rules[0].must);
        let response = serde_json::to_string(&dae::Diagnostics {
            datapath: Some(datapath),
            rules,
            ..Default::default()
        })
        .expect("serializes");
        assert!(!response.contains("sensitive"));
        assert!(!response.contains("/private"));
    }

    #[test]
    fn a_section_failure_preserves_other_sections_and_reports_a_real_cause() {
        let mut snapshot = Snapshot::default();
        assert!(section::<()>(&mut snapshot, "cache", Err("unsupported")).is_none());
        assert_eq!(section(&mut snapshot, "log", Ok(1)), Some(1));
        assert_eq!(section_failure(&snapshot), "unsupported");
        assert!(section::<()>(&mut snapshot, "dns_rules", Err("timeout")).is_none());
        assert_eq!(section_failure(&snapshot), "timeout");
    }
}
