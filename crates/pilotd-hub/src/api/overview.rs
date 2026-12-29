use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use pilotd_proto::v1::{
    BufferStats, CoverageState, DataQuality, FlowSnapshot, ModuleCapability, ModuleState,
    ModuleStatus, TopologySnapshot,
};

use crate::api::dto::{
    ActiveLeaseDto, BufferStatsDto, ClientActiveFlowsDto, ConntrackSummaryDto, DomainLiveRankDto,
    DomainObsCoverageDto, FlowEntryDto, FlowSnapshotDto, InterfaceInfoDto, LanClientRankDto,
    MetricDatumDto, ModuleCapabilityDto, ModuleHealthDto, NeighborEntryDto, NodeDetailSeriesDto,
    NodeDomainsResponseDto, NodeLanClientsResponseDto, NodeOverviewDto, NodeProbesResponseDto,
    NodeSeriesDto, NodeTopologyDto, NodeTrafficSummaryDto, OverviewSnapshotDto,
    PrimaryInterfaceDto, ProbeTargetSummaryDto, RouteEntryDto, SeriesPointDto, StorageSummaryDto,
    TcpStateCountDto, TrafficSourceBucketDto, WireGuardPeerDto,
};
use crate::ingest::IngestService;
use crate::node::{NodeRecord, NodeRegistry};
use crate::realtime::{CpuDetailSeries, LeaseManager, RealtimePoint, RealtimeStore};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn quality_str(code: i32) -> String {
    match DataQuality::try_from(code).unwrap_or(DataQuality::Unspecified) {
        DataQuality::Ok => "ok",
        DataQuality::NoData => "no_data",
        DataQuality::Partial => "partial",
        DataQuality::Estimated => "estimated",
        DataQuality::Gap => "gap",
        DataQuality::ClockAnomaly => "clock_anomaly",
        DataQuality::CounterReset => "counter_reset",
        DataQuality::Unspecified => "no_data",
    }
    .to_string()
}

fn module_state_str(code: i32) -> String {
    match ModuleState::try_from(code).unwrap_or(ModuleState::Unspecified) {
        ModuleState::Ok => "ok",
        ModuleState::Disabled => "disabled",
        ModuleState::Unauthorized => "unauthorized",
        ModuleState::Unsupported => "unsupported",
        ModuleState::PermissionDenied => "permission_denied",
        ModuleState::Degraded => "degraded",
        ModuleState::Error => "error",
        ModuleState::Unspecified => "unspecified",
    }
    .to_string()
}

fn point_to_datum(pt: Option<&RealtimePoint>) -> MetricDatumDto {
    match pt {
        Some(p) => MetricDatumDto {
            value: p.value,
            quality: quality_str(p.quality),
            collected_at_ms: Some(p.collected_at_ms),
            provisional: p.provisional,
        },
        None => MetricDatumDto::no_data(),
    }
}

fn parse_single_label(labels_json: &str, key: &str) -> Option<String> {
    let map: BTreeMap<String, String> = serde_json::from_str(labels_json).ok()?;
    map.get(key).cloned()
}

fn iface_labels(name: &str) -> String {
    serde_json::json!({ "iface": name }).to_string()
}

fn select_primary_iface(
    latest: &BTreeMap<(String, String), RealtimePoint>,
    ifaces: &[String],
) -> Option<PrimaryInterfaceDto> {
    let throughput = |iface: &PrimaryInterfaceDto| {
        iface.rx_bytes_per_sec.value.unwrap_or(0.0) + iface.tx_bytes_per_sec.value.unwrap_or(0.0)
    };
    ifaces
        .iter()
        .map(|iface| {
            let labels = iface_labels(iface);
            let get = |metric: &str| latest.get(&(metric.to_owned(), labels.clone()));
            PrimaryInterfaceDto {
                iface: iface.clone(),
                operstate: get("net_if.operstate")
                    .and_then(|p| p.state_text.clone())
                    .unwrap_or_else(|| "unknown".to_string()),
                rx_bytes_per_sec: point_to_datum(get("net_if.rx_bytes_rate")),
                tx_bytes_per_sec: point_to_datum(get("net_if.tx_bytes_rate")),
            }
        })
        .min_by(|a, b| {
            (a.iface == "lo")
                .cmp(&(b.iface == "lo"))
                .then_with(|| (b.operstate == "up").cmp(&(a.operstate == "up")))
                .then_with(|| throughput(b).total_cmp(&throughput(a)))
                .then_with(|| a.iface.cmp(&b.iface))
        })
}

fn to_series_points(pts: Vec<RealtimePoint>) -> Vec<SeriesPointDto> {
    pts.into_iter()
        .map(|p| SeriesPointDto {
            ts_ms: p.collected_at_ms,
            value: p.value,
            quality: quality_str(p.quality),
            provisional: p.provisional,
        })
        .collect()
}

fn coverage_str(code: i32) -> String {
    match CoverageState::try_from(code).unwrap_or(CoverageState::Unspecified) {
        CoverageState::Full => "full",
        CoverageState::Partial => "partial",
        CoverageState::Unknown => "unknown",
        CoverageState::Unavailable => "unavailable",
        CoverageState::Unspecified => "unspecified",
    }
    .to_string()
}

pub fn format_ip_bytes(bytes: &[u8]) -> Option<String> {
    match bytes.len() {
        4 => {
            let octets: [u8; 4] = bytes.try_into().ok()?;
            Some(Ipv4Addr::from(octets).to_string())
        }
        16 => {
            let octets: [u8; 16] = bytes.try_into().ok()?;
            Some(Ipv6Addr::from(octets).to_string())
        }
        _ => None,
    }
}

pub fn flow_snapshot_to_dto(node_id: &str, snap: &FlowSnapshot) -> FlowSnapshotDto {
    let entries = snap
        .entries
        .iter()
        .map(|e| FlowEntryDto {
            src_ip: format_ip_bytes(&e.src_ip).unwrap_or_default(),
            dst_ip: format_ip_bytes(&e.dst_ip).unwrap_or_default(),
            src_port: e.src_port,
            dst_port: e.dst_port,
            proto: e.proto,
            nat_src_ip: format_ip_bytes(&e.nat_src_ip),
            nat_dst_ip: format_ip_bytes(&e.nat_dst_ip),
            nat_src_port: e.nat_src_port,
            nat_dst_port: e.nat_dst_port,
            tcp_state: e.tcp_state.clone(),
            fwmark: e.fwmark,
            ctmark: e.ctmark,
            packets_orig: e.packets_orig,
            packets_reply: e.packets_reply,
            acct_available: e.acct_available,
            bytes_orig: e.bytes_orig,
            bytes_reply: e.bytes_reply,
        })
        .collect();
    let tcp_state_counts = snap
        .tcp_state_counts
        .iter()
        .map(|c| TcpStateCountDto {
            state: c.state.clone(),
            count: c.count,
        })
        .collect();
    let client_active_flows = snap
        .client_active_flows
        .iter()
        .map(|c| ClientActiveFlowsDto {
            client_ip: format_ip_bytes(&c.client_ip).unwrap_or_default(),
            active_flows: c.active_flows,
            truncated: c.truncated,
        })
        .collect();
    FlowSnapshotDto {
        node_id: node_id.to_string(),
        snapshot_id: snap.snapshot_id,
        collected_at_ms: snap.collected_at_ms,
        aggregation_coverage: coverage_str(snap.aggregation_coverage),
        display_truncated: snap.display_truncated,
        scan_incomplete: snap.scan_incomplete,
        filter_scope: snap.filter_scope.clone(),
        total_scanned: snap.total_scanned,
        entries,
        tcp_state_counts,
        client_active_flows,
    }
}

pub fn format_mac_bytes(bytes: &[u8]) -> String {
    if bytes.len() == 6 {
        format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]
        )
    } else {
        String::new()
    }
}

pub fn empty_topology_dto(node_id: &str) -> NodeTopologyDto {
    NodeTopologyDto {
        node_id: node_id.to_string(),
        collected_at_ms: 0,
        snapshot_seq: 0,
        coverage: "no_data".to_string(),
        degraded_reason: String::new(),
        interfaces: Vec::new(),
        routes: Vec::new(),
        neighbors: Vec::new(),
        wg_peers: Vec::new(),
    }
}

pub fn topology_to_dto(node_id: &str, snap: &TopologySnapshot) -> NodeTopologyDto {
    let interfaces = snap
        .interfaces
        .iter()
        .map(|i| InterfaceInfoDto {
            name: i.name.clone(),
            ifindex: i.ifindex,
            operstate: i.operstate.clone(),
            mtu: i.mtu,
            kind: i.kind.clone(),
            parent_iface: i.parent_iface.clone(),
            vlan_id: i.vlan_id,
            mac: format_mac_bytes(&i.mac),
            pppoe_uptime_secs: i.pppoe_uptime_secs,
        })
        .collect();
    let routes = snap
        .routes
        .iter()
        .map(|r| RouteEntryDto {
            dst_ip: format_ip_bytes(&r.dst_ip).unwrap_or_else(|| "0.0.0.0".to_string()),
            prefix_len: r.prefix_len,
            gateway_ip: format_ip_bytes(&r.gateway_ip).unwrap_or_default(),
            out_iface: r.out_iface.clone(),
            metric: r.metric,
            table_id: r.table_id,
        })
        .collect();
    let neighbors = snap
        .neighbors
        .iter()
        .map(|n| NeighborEntryDto {
            ip: format_ip_bytes(&n.ip).unwrap_or_default(),
            mac: format_mac_bytes(&n.mac),
            iface: n.iface.clone(),
            state: n.state,
        })
        .collect();
    let wg_peers = snap
        .wg_peers
        .iter()
        .map(|p| WireGuardPeerDto {
            iface: p.iface.clone(),
            public_key_b64: BASE64_STANDARD.encode(&p.public_key),
            endpoint_ip: format_ip_bytes(&p.endpoint_ip).unwrap_or_default(),
            endpoint_port: p.endpoint_port,
            latest_handshake_sec: p.latest_handshake_sec,
            rx_bytes: p.rx_bytes,
            tx_bytes: p.tx_bytes,
        })
        .collect();
    NodeTopologyDto {
        node_id: node_id.to_string(),
        collected_at_ms: snap.collected_at_ms,
        snapshot_seq: snap.snapshot_seq,
        coverage: coverage_str(snap.coverage),
        degraded_reason: snap.degraded_reason.clone(),
        interfaces,
        routes,
        neighbors,
        wg_peers,
    }
}

pub fn active_lease_dtos(leases: &LeaseManager, node_id: &str) -> Vec<ActiveLeaseDto> {
    leases
        .active_for_node(node_id)
        .into_iter()
        .map(|l| ActiveLeaseDto {
            lease_id: l.lease_id,
            module_id: l.module_id,
            requested_interval_ms: l.requested_interval_ms,
            effective_interval_ms: l.effective_interval_ms,
            include_details: l.requested_include_details,
            effective_include_details: l.effective_include_details,
            effective_ttl_ms: l.effective_ttl_ms,
            accepted: l.accepted,
            reason: l.reason,
            subscriber_count: l.subscriber_count,
        })
        .collect()
}

pub fn build_storage_summary(
    ingest: &IngestService,
    realtime: &RealtimeStore,
) -> StorageSummaryDto {
    let h = ingest.health();
    let sample = ingest.storage_files();
    StorageSummaryDto {
        storage_ok: h.storage_ok,
        db_size_bytes: sample.database_bytes.saturating_add(sample.wal_bytes),
        committed_batches: h.committed_batches,
        committed_gaps: h.committed_gaps,
        write_errors: h.write_errors,
        pending_batches: h.pending_batches,
        pending_bytes: h.pending_bytes,
        last_write_error: h.last_write_error,
        realtime_memory_bytes: realtime.estimated_memory_bytes(),
        realtime_peak_memory_bytes: realtime.peak_memory_bytes(),
        realtime_memory_budget_bytes: realtime.memory_budget_bytes(),
        slow_client_disconnects: realtime.slow_client_disconnects(),
        flow_snapshot_replacements: realtime.flow_snapshot_replacements(),
        pending_recompute_buckets: h.pending_recompute_buckets,
        retention_deleted_rows: h.retention_deleted_rows,
    }
}

fn collect_available_ifaces(latest: &BTreeMap<(String, String), RealtimePoint>) -> Vec<String> {
    let mut ifaces: BTreeSet<String> = BTreeSet::new();
    for (metric_id, labels_json) in latest.keys() {
        if metric_id.starts_with("net_if.") {
            if let Some(name) = parse_single_label(labels_json, "iface") {
                ifaces.insert(name);
            }
        }
    }
    ifaces.into_iter().collect()
}

fn extract_pppoe_uptime(
    node_id: &str,
    latest: &BTreeMap<(String, String), RealtimePoint>,
    realtime: &RealtimeStore,
) -> Option<u64> {
    for ((metric_id, _), pt) in latest {
        if metric_id == "net_if.pppoe.uptime_secs" && pt.quality == DataQuality::Ok as i32 {
            if let Some(v) = pt.value {
                return Some(v.max(0.0) as u64);
            }
        }
    }
    realtime.latest_topology(node_id).and_then(|snap| {
        snap.interfaces
            .into_iter()
            .find_map(|iface| iface.pppoe_uptime_secs)
    })
}

fn build_conntrack_from_latest(
    node_id: &str,
    record: Option<&NodeRecord>,
    latest: &BTreeMap<(String, String), RealtimePoint>,
) -> ConntrackSummaryDto {
    let empty_lbl = "{}".to_string();
    let get = |m: &str| point_to_datum(latest.get(&(m.to_string(), empty_lbl.clone())));
    let count = get("conntrack.count");
    let max = get("conntrack.max");
    let utilization_pct = get("conntrack.utilization_pct");
    let insert_failed = get("conntrack.insert_failed");
    let drop = get("conntrack.drop");
    let early_drop = get("conntrack.early_drop");

    let (module_state, reason) = record
        .and_then(|rec| {
            rec.modules
                .iter()
                .find(|s| s.module_id == "conntrack")
                .map(|s| (module_state_str(s.state), s.reason.clone()))
                .or_else(|| {
                    rec.capabilities
                        .iter()
                        .find(|c| c.module_id == "conntrack")
                        .map(|c| (module_state_str(c.state), c.reason.clone()))
                })
        })
        .unwrap_or_else(|| ("no_data".to_string(), String::new()));

    let capacity_available = count.quality == "ok" && max.quality == "ok";
    let stats_available =
        insert_failed.quality == "ok" || drop.quality == "ok" || early_drop.quality == "ok";

    ConntrackSummaryDto {
        node_id: node_id.to_string(),
        count,
        max,
        utilization_pct,
        insert_failed,
        drop,
        early_drop,
        module_state,
        reason,
        capacity_available,
        stats_available,
    }
}

fn build_probes_from_latest(
    latest: &BTreeMap<(String, String), RealtimePoint>,
) -> Vec<ProbeTargetSummaryDto> {
    let mut keys: BTreeSet<(String, String)> = BTreeSet::new();
    for (metric_id, labels_json) in latest.keys() {
        if metric_id.starts_with("probe.") {
            if let (Some(target), Some(proto)) = (
                parse_single_label(labels_json, "target"),
                parse_single_label(labels_json, "protocol"),
            ) {
                keys.insert((target, proto));
            }
        }
    }
    let mut targets = Vec::with_capacity(keys.len());
    for (target, protocol) in keys {
        let mut lbl_map = BTreeMap::new();
        lbl_map.insert("protocol", protocol.as_str());
        lbl_map.insert("target", target.as_str());
        let lbl = serde_json::to_string(&lbl_map).unwrap_or_else(|_| "{}".to_string());
        let get = |m: &str| point_to_datum(latest.get(&(m.to_string(), lbl.clone())));
        targets.push(ProbeTargetSummaryDto {
            target,
            protocol,
            rtt_ms: get("probe.rtt_ms"),
            jitter_ms: get("probe.jitter_ms"),
            loss_ppm: get("probe.loss_ppm"),
            sent: get("probe.sent"),
            lost: get("probe.lost"),
            dns_duration_ms: get("probe.dns_duration_ms"),
        });
    }
    targets
}

impl From<&ModuleCapability> for ModuleCapabilityDto {
    fn from(c: &ModuleCapability) -> Self {
        Self {
            module_id: c.module_id.clone(),
            state: module_state_str(c.state),
            min_interval_ms: c.min_interval_ms,
            supports_details: c.supports_details,
            reason: c.reason.clone(),
        }
    }
}

impl From<&ModuleStatus> for ModuleHealthDto {
    fn from(m: &ModuleStatus) -> Self {
        Self {
            module_id: m.module_id.clone(),
            state: module_state_str(m.state),
            coverage: coverage_str(m.coverage),
            active_interval_ms: m.active_interval_ms,
            samples_emitted: m.samples_emitted,
            errors: m.errors,
            drops: m.drops,
            kernel_ring_drops: m.kernel_ring_drops,
            map_entries_used: m.map_entries_used,
            map_entries_max: m.map_entries_max,
            map_evictions: m.map_evictions,
            reason: m.reason.clone(),
        }
    }
}

impl From<&BufferStats> for BufferStatsDto {
    fn from(b: &BufferStats) -> Self {
        Self {
            buffered_batches: b.buffered_batches,
            buffered_bytes: b.buffered_bytes,
            in_flight_batches: b.in_flight_batches,
            oldest_batch_age_ms: b.oldest_batch_age_ms,
            evicted_batches: b.evicted_batches,
            dropped_oversize_samples: b.dropped_oversize_samples,
        }
    }
}

pub fn build_node_view(
    record: &NodeRecord,
    realtime: &RealtimeStore,
    leases: &LeaseManager,
    now: i64,
) -> (NodeOverviewDto, NodeSeriesDto) {
    let latest = realtime.latest_for_node(&record.node_id);

    let cpu_lbl = r#"{"cpu":"total"}"#;
    let empty_lbl = "{}";

    let cpu_utilization =
        point_to_datum(latest.get(&("sys.cpu.utilization".into(), cpu_lbl.into())));
    let softirq_pct = point_to_datum(latest.get(&("sys.cpu.softirq_pct".into(), cpu_lbl.into())));
    let mem_used_pct = point_to_datum(latest.get(&("sys.mem.used_pct".into(), empty_lbl.into())));
    let mem_used_bytes =
        point_to_datum(latest.get(&("sys.mem.used_bytes".into(), empty_lbl.into())));
    let mem_total_bytes =
        point_to_datum(latest.get(&("sys.mem.total_bytes".into(), empty_lbl.into())));
    let load_1m = point_to_datum(latest.get(&("sys.load.1m".into(), empty_lbl.into())));
    let available_cpus = vec!["total".to_owned()];
    let available_ifaces = collect_available_ifaces(&latest);
    let primary_net_if = select_primary_iface(&latest, &available_ifaces);
    let pppoe_uptime_secs = extract_pppoe_uptime(&record.node_id, &latest, realtime);
    let conntrack = Some(build_conntrack_from_latest(
        &record.node_id,
        Some(record),
        &latest,
    ));
    let probes = build_probes_from_latest(&latest);

    let latest_sample_ts = latest
        .values()
        .map(|p| p.collected_at_ms)
        .max()
        .or(record.last_sample_at_ms);
    let data_age_ms = latest_sample_ts.map(|ts| now.saturating_sub(ts).max(0));

    let capabilities: Vec<ModuleCapabilityDto> = record
        .capabilities
        .iter()
        .map(ModuleCapabilityDto::from)
        .collect();

    let modules = if !record.modules.is_empty() {
        record.modules.iter().map(ModuleHealthDto::from).collect()
    } else {
        record
            .capabilities
            .iter()
            .map(|c| ModuleHealthDto {
                module_id: c.module_id.clone(),
                state: module_state_str(c.state),
                coverage: "unspecified".to_string(),
                active_interval_ms: c.min_interval_ms,
                samples_emitted: 0,
                errors: 0,
                drops: 0,
                kernel_ring_drops: 0,
                map_entries_used: 0,
                map_entries_max: 0,
                map_evictions: 0,
                reason: c.reason.clone(),
            })
            .collect()
    };

    let primary_iface_name = primary_net_if.as_ref().map(|p| p.iface.clone());
    let (net_rx, net_tx) = if let Some(ref iface) = primary_iface_name {
        let lbl = iface_labels(iface);
        (
            to_series_points(realtime.series_points(&record.node_id, "net_if.rx_bytes_rate", &lbl)),
            to_series_points(realtime.series_points(&record.node_id, "net_if.tx_bytes_rate", &lbl)),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let series = NodeSeriesDto {
        node_id: record.node_id.clone(),
        primary_iface: primary_iface_name,
        cpu: to_series_points(realtime.series_points(
            &record.node_id,
            "sys.cpu.utilization",
            cpu_lbl,
        )),
        softirq: to_series_points(realtime.series_points(
            &record.node_id,
            "sys.cpu.softirq_pct",
            cpu_lbl,
        )),
        net_rx,
        net_tx,
    };

    let buffer = record.buffer.as_ref().map(BufferStatsDto::from);
    let backfilling = record.online
        && buffer
            .as_ref()
            .map(|b| b.buffered_batches > 8 || b.oldest_batch_age_ms >= 2_000)
            .unwrap_or(false);

    let overview = NodeOverviewDto {
        node_id: record.node_id.clone(),
        online: record.online,
        hostname: record.hostname.clone(),
        kernel_release: record.kernel_release.clone(),
        arch: record.arch.clone(),
        agent_version: record.agent_version.clone(),
        connected_at_ms: record.connected_at_ms,
        last_seen_ms: record.last_seen_ms,
        last_sample_at_ms: latest_sample_ts,
        data_age_ms,
        acked_seq: record.acked_seq,
        session_changes: record.session_changes,
        backfilling,
        buffer,
        cpu_utilization,
        softirq_pct,
        mem_used_pct,
        mem_used_bytes,
        mem_total_bytes,
        load_1m,
        primary_net_if,
        modules,
        capabilities,
        active_leases: active_lease_dtos(leases, &record.node_id),
        conntrack,
        probes,
        pppoe_uptime_secs,
        available_cpus,
        available_ifaces,
    };

    (overview, series)
}

/// All memory gauges share a sampling instant. Key columns by the total
/// samples so a missing or evicted layer never shifts subsequent values.
pub(crate) fn memory_series(node: &str, realtime: &RealtimeStore) -> super::dto::MemorySeriesDto {
    use pilotd_proto::memory;
    let total = realtime.series_points(node, "sys.mem.total_bytes", "{}");
    let timestamps_ms: Vec<_> = total.iter().map(|p| p.collected_at_ms).collect();
    let mut values = BTreeMap::new();
    let mut provisional = vec![false; total.len()];
    let mut add = |key: &str, points: &[RealtimePoint]| {
        let mut column = vec![None; timestamps_ms.len()];
        for point in points {
            // A single collection can span several independently staged batches.
            if let Ok(i) = timestamps_ms.binary_search(&point.collected_at_ms) {
                provisional[i] |= point.provisional;
                if point.quality == DataQuality::Ok as i32 {
                    column[i] = point.value;
                }
            }
        }
        values.insert(key.to_owned(), column);
    };
    add("sys.mem.total_bytes", &total);
    for id in [
        "sys.mem.used_bytes",
        "sys.mem.available_bytes",
        "sys.swap.total_bytes",
        "sys.swap.used_bytes",
        memory::COMMITTED,
        memory::MAPPED,
        memory::ACTIVE,
        memory::INACTIVE,
    ] {
        add(id, &realtime.series_points(node, id, "{}"));
    }
    for layer in memory::LAYERS {
        let labels = serde_json::json!({"layer":layer}).to_string();
        add(
            layer,
            &realtime.series_points(node, memory::BREAKDOWN, &labels),
        );
    }
    super::dto::MemorySeriesDto {
        timestamps_ms,
        intervals_ms: total.iter().map(|p| p.interval_ms).collect(),
        provisional,
        values,
    }
}

pub fn build_node_detail_series(
    node_id: &str,
    iface_req: Option<&str>,
    realtime: &RealtimeStore,
) -> NodeDetailSeriesDto {
    let latest = realtime.latest_for_node(node_id);
    let available_cpus = vec!["total".to_owned()];
    let available_ifaces = collect_available_ifaces(&latest);

    let primary_iface = select_primary_iface(&latest, &available_ifaces).map(|p| p.iface);
    let iface = iface_req
        .map(str::trim)
        .filter(|s| !s.is_empty() && available_ifaces.iter().any(|i| i == s))
        .map(str::to_string)
        .or(primary_iface)
        .or_else(|| available_ifaces.first().cloned());

    let cpu_lbl = r#"{"cpu":"total"}"#;
    let cpu_util =
        to_series_points(realtime.series_points(node_id, "sys.cpu.utilization", cpu_lbl));
    let cpu_softirq_pct =
        to_series_points(realtime.series_points(node_id, "sys.cpu.softirq_pct", cpu_lbl));
    let cpu_iowait_pct =
        to_series_points(realtime.series_points(node_id, "sys.cpu.iowait_pct", cpu_lbl));
    let softirq_net_rx_rate =
        to_series_points(realtime.series_points(node_id, "sys.softirq.net_rx_rate", cpu_lbl));
    let softirq_net_tx_rate =
        to_series_points(realtime.series_points(node_id, "sys.softirq.net_tx_rate", cpu_lbl));

    let (if_rx_bytes_rate, if_tx_bytes_rate, if_rx_pps, if_tx_pps) = if let Some(ref name) = iface {
        let lbl = iface_labels(name);
        (
            to_series_points(realtime.series_points(node_id, "net_if.rx_bytes_rate", &lbl)),
            to_series_points(realtime.series_points(node_id, "net_if.tx_bytes_rate", &lbl)),
            to_series_points(realtime.series_points(node_id, "net_if.rx_packets_rate", &lbl)),
            to_series_points(realtime.series_points(node_id, "net_if.tx_packets_rate", &lbl)),
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new(), Vec::new())
    };

    NodeDetailSeriesDto {
        memory: None,
        node_id: node_id.to_string(),
        cpu: "total".to_owned(),
        iface,
        available_cpus,
        available_ifaces,
        cpu_util,
        cpu_softirq_pct,
        cpu_iowait_pct,
        softirq_net_rx_rate,
        softirq_net_tx_rate,
        if_rx_bytes_rate,
        if_tx_bytes_rate,
        if_rx_pps,
        if_tx_pps,
    }
}

pub(crate) fn apply_cpu_detail_series(dto: &mut NodeDetailSeriesDto, detail: CpuDetailSeries) {
    let Some(cpu) = detail.cpu else {
        return;
    };
    dto.cpu = format!("cpu{cpu}");
    dto.available_cpus = detail
        .available
        .into_iter()
        .map(|cpu| format!("cpu{cpu}"))
        .collect();
    let make_points = |get_value: fn(&pilotd_proto::v1::CpuCoreSample) -> Option<f64>| {
        detail
            .samples
            .iter()
            .map(|(ts_ms, sample)| {
                let value = get_value(sample);
                SeriesPointDto {
                    ts_ms: *ts_ms,
                    value,
                    quality: if value.is_some() { "ok" } else { "no_data" }.to_owned(),
                    provisional: false,
                }
            })
            .collect()
    };
    dto.cpu_util = make_points(|sample| sample.utilization_pct);
    dto.cpu_softirq_pct = make_points(|sample| sample.softirq_pct);
    dto.cpu_iowait_pct = make_points(|sample| sample.iowait_pct);
    dto.softirq_net_rx_rate = make_points(|sample| sample.net_rx_per_sec);
    dto.softirq_net_tx_rate = make_points(|sample| sample.net_tx_per_sec);
}

pub fn build_overview_snapshot(
    nodes: &NodeRegistry,
    realtime: &RealtimeStore,
    leases: &LeaseManager,
    ingest: &IngestService,
    filter_nodes: &[String],
) -> OverviewSnapshotDto {
    let now = now_ms();
    let mut node_list = Vec::new();
    let mut series_list = Vec::new();

    for rec in nodes.list() {
        if !filter_nodes.is_empty() && !filter_nodes.contains(&rec.node_id) {
            continue;
        }
        let (ov, ser) = build_node_view(&rec, realtime, leases, now);
        node_list.push(ov);
        series_list.push(ser);
    }

    OverviewSnapshotDto {
        server_time_ms: now,
        nodes: node_list,
        series: series_list,
        storage: build_storage_summary(ingest, realtime),
    }
}

pub fn build_node_probes_dto(node_id: &str, realtime: &RealtimeStore) -> NodeProbesResponseDto {
    let latest = realtime.latest_for_node(node_id);
    NodeProbesResponseDto {
        node_id: node_id.to_string(),
        targets: build_probes_from_latest(&latest),
    }
}

pub fn build_conntrack_summary_dto(
    node_id: &str,
    nodes: &NodeRegistry,
    realtime: &RealtimeStore,
) -> ConntrackSummaryDto {
    let latest = realtime.latest_for_node(node_id);
    let rec = nodes.get(node_id);
    build_conntrack_from_latest(node_id, rec.as_ref(), &latest)
}

/// Returns eBPF TC and cgroup traffic strictly separated by source and observation point
/// so overlapping traffic is never double-counted.
pub fn build_node_traffic_summary_dto(
    node_id: &str,
    realtime: &RealtimeStore,
) -> NodeTrafficSummaryDto {
    let latest = realtime.latest_for_node(node_id);
    let mut tc_observations = Vec::new();
    let mut cgroup_services = Vec::new();
    for ((metric_id, labels_json), pt) in &latest {
        let lbls: BTreeMap<String, String> = serde_json::from_str(labels_json).unwrap_or_default();
        if metric_id == "ebpf.tc.traffic_bytes" {
            tc_observations.push(TrafficSourceBucketDto {
                source: "ebpf_tc".to_string(),
                obs: lbls.get("obs").cloned().unwrap_or_default(),
                target: lbls.get("iface").cloned().unwrap_or_default(),
                ip_version: lbls.get("ip_version").cloned().unwrap_or_default(),
                policy: lbls
                    .get("policy")
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string()),
                latest_bytes_delta: point_to_datum(Some(pt)),
            });
        } else if metric_id == "ebpf.cgroup.traffic_bytes" {
            cgroup_services.push(TrafficSourceBucketDto {
                source: "ebpf_cgroup".to_string(),
                obs: lbls.get("obs").cloned().unwrap_or_default(),
                target: lbls.get("cgroup").cloned().unwrap_or_default(),
                ip_version: lbls.get("ip_version").cloned().unwrap_or_default(),
                policy: "n/a".to_string(),
                latest_bytes_delta: point_to_datum(Some(pt)),
            });
        }
    }
    NodeTrafficSummaryDto {
        node_id: node_id.to_string(),
        note: "ebpf_tc (L2_NO_FCS) and ebpf_cgroup (L3_IP) are distinct observation scopes; do not sum across sources or interfaces.".to_string(),
        tc_observations,
        cgroup_services,
    }
}

/// Aggregates LAN client upload/download traffic strictly from `lan_clients.*` series
/// (sourced from LAN-side eBPF TC only; never falls back to Conntrack bytes or sums WAN/cgroup).
pub fn build_node_lan_clients_dto(
    node_id: &str,
    nodes: &NodeRegistry,
    realtime: &RealtimeStore,
) -> NodeLanClientsResponseDto {
    let latest = realtime.latest_for_node(node_id);
    let (module_state, coverage, reason) = nodes
        .get(node_id)
        .and_then(|rec| {
            rec.modules
                .into_iter()
                .find(|s| s.module_id == "lan_clients")
                .map(|s| {
                    (
                        module_state_str(s.state),
                        coverage_str(s.coverage),
                        s.reason,
                    )
                })
                .or_else(|| {
                    nodes.get(node_id).and_then(|r| {
                        r.capabilities
                            .into_iter()
                            .find(|c| c.module_id == "lan_clients")
                            .map(|c| {
                                (
                                    module_state_str(c.state),
                                    "unavailable".to_string(),
                                    c.reason,
                                )
                            })
                    })
                })
        })
        .unwrap_or_else(|| {
            (
                "no_data".to_string(),
                "unavailable".to_string(),
                String::new(),
            )
        });

    // Preserve distinct (scope, ip, mac, hostname, evidence, policy) tuples so DHCP reassignment
    // retains historical traffic on the old identity rather than rewriting past records.
    type ClientKey = (String, String, String, String, String, String);
    let mut agg: BTreeMap<ClientKey, (u64, u64, Option<i64>, String)> = BTreeMap::new();

    for (metric_id, labels_json) in latest.keys() {
        let is_up = metric_id == "lan_clients.upload_bytes_delta";
        let is_down = metric_id == "lan_clients.download_bytes_delta";
        if !is_up && !is_down {
            continue;
        }
        let lbls: BTreeMap<String, String> = serde_json::from_str(labels_json).unwrap_or_default();
        let key = (
            lbls.get("scope").cloned().unwrap_or_default(),
            lbls.get("ip").cloned().unwrap_or_default(),
            lbls.get("mac")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            lbls.get("hostname")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            lbls.get("evidence")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            lbls.get("policy")
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
        );
        let pts = realtime.series_points(node_id, metric_id, labels_json);
        let sum_bytes: u64 = pts.iter().filter_map(|p| p.delta).sum();
        let last_ts = pts.iter().map(|p| p.collected_at_ms).max();
        let q = pts
            .last()
            .map(|p| quality_str(p.quality))
            .unwrap_or_else(|| "no_data".to_string());

        let entry = agg
            .entry(key)
            .or_insert((0, 0, None, "no_data".to_string()));
        if is_up {
            entry.0 = entry.0.saturating_add(sum_bytes);
        } else {
            entry.1 = entry.1.saturating_add(sum_bytes);
        }
        entry.2 = match (entry.2, last_ts) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        entry.3 = q;
    }

    let mut clients: Vec<LanClientRankDto> = agg
        .into_iter()
        .map(
            |((scope, ip, mac, hostname, evidence, policy), (up, down, ts, quality))| {
                LanClientRankDto {
                    scope,
                    ip,
                    mac,
                    hostname,
                    evidence,
                    policy,
                    upload_bytes: up,
                    download_bytes: down,
                    total_bytes: up.saturating_add(down),
                    last_collected_at_ms: ts,
                    quality,
                }
            },
        )
        .collect();
    clients.sort_by(|a, b| {
        b.total_bytes
            .cmp(&a.total_bytes)
            .then_with(|| a.scope.cmp(&b.scope))
            .then_with(|| a.ip.cmp(&b.ip))
    });

    NodeLanClientsResponseDto {
        node_id: node_id.to_string(),
        module_state,
        coverage,
        reason,
        source_note:
            "只统计内网接口观测到的流量。设备身份取自采集时的邻居表或 DHCP 租约，按策略标记分列。"
                .to_string(),
        clients,
    }
}

fn merge_metering_cov(a: &str, b: &str) -> &'static str {
    if a == b {
        return match a {
            "full" => "full",
            "partial" => "partial",
            "unavailable" => "unavailable",
            _ => "unknown",
        };
    }
    if a == "unavailable" || b == "unavailable" || a == "partial" || b == "partial" {
        "partial"
    } else {
        "unknown"
    }
}

pub fn build_node_domains_dto(
    node_id: &str,
    nodes: &NodeRegistry,
    realtime: &RealtimeStore,
    obs_filter: Option<&str>,
    direction_filter: Option<&str>,
) -> NodeDomainsResponseDto {
    let latest = realtime.latest_for_node(node_id);
    let rec = nodes.get(node_id);
    let (module_state, coverage, reason) = rec
        .and_then(|r| {
            r.modules
                .iter()
                .find(|s| s.module_id == "domain_attr")
                .map(|s| {
                    (
                        module_state_str(s.state),
                        coverage_str(s.coverage),
                        s.reason.clone(),
                    )
                })
                .or_else(|| {
                    r.capabilities
                        .iter()
                        .find(|c| c.module_id == "domain_attr")
                        .map(|c| {
                            (
                                module_state_str(c.state),
                                "unavailable".to_string(),
                                c.reason.clone(),
                            )
                        })
                })
        })
        .unwrap_or_else(|| {
            (
                "no_data".to_string(),
                "unavailable".to_string(),
                String::new(),
            )
        });

    let obs_opt = obs_filter.map(str::trim).filter(|s| !s.is_empty());
    let dir_opt = direction_filter.map(str::trim).filter(|s| !s.is_empty());

    type DomainKey = (String, String, String, String, String, String, String);
    type DomainAgg = (u64, Option<i64>, String, bool);
    type ObsKey = (String, String, String);
    type ObsAgg = (u64, u64, u64, u64, String, u32, bool);

    let mut domain_map: BTreeMap<DomainKey, DomainAgg> = BTreeMap::new();
    let mut obs_map: BTreeMap<ObsKey, ObsAgg> = BTreeMap::new();
    let mut any_estimated = false;

    for (metric_id, labels_json) in latest.keys() {
        if metric_id != "domain_attr.traffic_bytes_delta" {
            continue;
        }
        let lbls: BTreeMap<String, String> = serde_json::from_str(labels_json).unwrap_or_default();
        let obs = lbls
            .get("obs")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());
        let dir = lbls
            .get("direction")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());
        if let Some(f) = obs_opt {
            if obs != f {
                continue;
            }
        }
        if let Some(f) = dir_opt {
            if dir != f {
                continue;
            }
        }
        let scope = lbls
            .get("scope")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());
        let source = lbls
            .get("source")
            .cloned()
            .unwrap_or_else(|| "ebpf_tc_domain".to_string());
        let domain = lbls
            .get("domain")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string())
            .to_ascii_lowercase();
        let evidence = lbls
            .get("evidence")
            .cloned()
            .unwrap_or_else(|| "none".to_string());
        let metering_cov = lbls
            .get("metering_coverage")
            .cloned()
            .unwrap_or_else(|| "unknown".to_string());

        let pts = realtime.series_points(node_id, metric_id, labels_json);
        let sum_bytes: u64 = pts.iter().filter_map(|p| p.delta).sum();
        let last_ts = pts.iter().map(|p| p.collected_at_ms).max();
        let last_q = pts
            .last()
            .map(|p| quality_str(p.quality))
            .unwrap_or_else(|| "no_data".to_string());
        let is_est = domain == "other"
            || pts
                .iter()
                .any(|p| p.quality == DataQuality::Estimated as i32);
        let mut qf = 0u32;
        if is_est {
            qf |= crate::ingest::aggregate::QUALITY_FLAG_ESTIMATED;
        }
        if domain == "unknown" || metering_cov != "full" {
            qf |= crate::ingest::aggregate::QUALITY_FLAG_PARTIAL;
        }
        any_estimated |= is_est;

        let dkey = (
            scope.clone(),
            obs.clone(),
            dir,
            source.clone(),
            domain.clone(),
            evidence,
            metering_cov.clone(),
        );
        let dentry = domain_map
            .entry(dkey)
            .or_insert((0, None, "no_data".to_string(), false));
        dentry.0 = dentry.0.saturating_add(sum_bytes);
        dentry.1 = match (dentry.1, last_ts) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        dentry.2 = last_q;
        dentry.3 |= is_est;

        let okey = (scope, obs, source);
        let oentry = obs_map
            .entry(okey)
            .or_insert_with(|| (0, 0, 0, 0, metering_cov.clone(), 0, false));
        oentry.0 = oentry.0.saturating_add(sum_bytes);
        if domain == "unknown" {
            oentry.3 = oentry.3.saturating_add(sum_bytes);
        } else {
            oentry.1 = oentry.1.saturating_add(sum_bytes);
            if domain == "other" {
                oentry.2 = oentry.2.saturating_add(sum_bytes);
            }
        }
        oentry.4 = merge_metering_cov(&oentry.4, &metering_cov).to_string();
        oentry.5 |= qf;
        oentry.6 |= is_est;
    }

    let mut domains: Vec<DomainLiveRankDto> = domain_map
        .into_iter()
        .map(
            |(
                (scope, observation_point, direction, source, domain, evidence, metering_coverage),
                (bytes, last_collected_at_ms, quality, is_estimated),
            )| DomainLiveRankDto {
                scope,
                observation_point,
                direction,
                source,
                domain,
                evidence,
                metering_coverage,
                bytes,
                last_collected_at_ms,
                quality,
                is_estimated,
            },
        )
        .collect();
    domains.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then_with(|| a.domain.cmp(&b.domain))
            .then_with(|| a.direction.cmp(&b.direction))
            .then_with(|| a.scope.cmp(&b.scope))
    });

    let coverage_by_obs: Vec<DomainObsCoverageDto> = obs_map
        .into_iter()
        .map(
            |(
                (scope, observation_point, source),
                (observed, attributed, other, unknown, metering_coverage, quality_flags, estimated),
            )| DomainObsCoverageDto {
                scope,
                observation_point,
                source,
                observed_bytes: observed,
                attributed_bytes: attributed,
                other_bytes: other,
                unknown_bytes: unknown,
                attribution_coverage_ratio: crate::storage::domain_hourly::compute_coverage_ratio(
                    attributed, observed,
                ),
                metering_coverage,
                quality_flags,
                estimated,
            },
        )
        .collect();

    NodeDomainsResponseDto {
        node_id: node_id.to_string(),
        module_state,
        coverage,
        reason,
        source_note: "根据 DNS 应答和 TLS 握手估算流量所属的域名。归属覆盖率为已归属流量占观测流量的比例，已归属流量包含「其他域名」。".to_string(),
        estimated: any_estimated,
        domains,
        coverage_by_obs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotd_proto::v1::{metric_sample::Value, Label, MetricSample};

    #[test]
    fn overview_and_detail_use_the_same_escaped_interface_label() {
        let rt = RealtimeStore::default();
        let iface = r#"test"lan"#;
        let sample = MetricSample {
            collected_at_ms: 30_000,
            metric_id: "net_if.rx_bytes_rate".into(),
            labels: vec![Label {
                key: "iface".into(),
                value: iface.into(),
            }],
            value: Some(Value::RateValue(pilotd_proto::v1::RateValue {
                value_per_sec: 123.0,
                ..Default::default()
            })),
            quality: DataQuality::Ok as i32,
            ..Default::default()
        };
        rt.stage_samples("node", &[sample], 1, 30_000);
        let nodes = NodeRegistry::default();
        nodes.on_hello(
            &pilotd_proto::v1::HelloReq {
                node_id: "node".into(),
                ..Default::default()
            },
            "conn",
            0,
        );
        let leases = LeaseManager::new(Default::default(), nodes.clone(), rt.clone());
        let (node, series) = build_node_view(&nodes.get("node").unwrap(), &rt, &leases, 30_000);
        let detail = build_node_detail_series("node", Some(iface), &rt);
        assert_eq!(
            node.primary_net_if.unwrap().rx_bytes_per_sec.value,
            Some(123.0)
        );
        assert_eq!(series.primary_iface.as_deref(), Some(iface));
        assert_eq!(series.net_rx[0].value, Some(123.0));
        assert_eq!(detail.if_rx_bytes_rate[0].value, Some(123.0));
    }

    #[test]
    fn aligns_layers_by_node_and_time_even_across_batches_and_rollback() {
        let rt = RealtimeStore::default();
        let total = |ts| MetricSample {
            collected_at_ms: ts,
            covered_duration_ms: Some(15000),
            metric_id: "sys.mem.total_bytes".into(),
            quality: DataQuality::Ok as i32,
            value: Some(Value::GaugeValue(1024.0)),
            ..Default::default()
        };
        rt.stage_samples("node", &[total(30_000), total(15_000)], 1, 30_000);
        rt.mark_committed(&[1], &["node".into()]);
        let layer = |ts| MetricSample {
            metric_id: pilotd_proto::memory::BREAKDOWN.into(),
            labels: vec![Label {
                key: "layer".into(),
                value: "free".into(),
            }],
            value: Some(Value::GaugeValue(0.0)),
            ..total(ts)
        };
        rt.stage_samples("other", &[layer(15_000)], 2, 30_000);
        rt.stage_samples("node", &[layer(30_000)], 3, 30_000);
        let data = memory_series("node", &rt);
        assert_eq!(data.timestamps_ms, [15_000, 30_000]);
        assert_eq!(data.intervals_ms, [15000, 15000]);
        assert_eq!(data.provisional, [false, true]);
        assert_eq!(data.values["free"], [None, Some(0.0)]);
        rt.rollback_staged(&[3], &["node".into()], "test");
        assert_eq!(memory_series("node", &rt).values["free"], [None, None]);
        let dto = build_node_detail_series("node", None, &rt);
        assert!(serde_json::to_value(dto).unwrap().get("memory").is_none());
    }
}
