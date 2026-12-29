use std::collections::{HashMap, HashSet};
use std::time::Instant;

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, InterfaceInfo, MetricKind, MetricUnit, ModuleCapability,
    ModuleState, NeighborEntry, RateValue, RouteEntry, StateValue, TopologySnapshot, WireGuardPeer,
};

use crate::collector::metrics;
use crate::collector::{
    label, make_sample, CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta,
    EffectiveModuleConfig, InitContext,
};
use crate::source::{NetIfCounterReading, SourceError, SystemSources};

#[derive(Debug, Clone)]
struct Baseline {
    reading: NetIfCounterReading,
    at: Instant,
}

pub struct NetIfCollector {
    default_interval_ms: u32,
    topology_every_n: u32,
    tick_count: u64,
    snapshot_seq: u64,
    sources: Option<SystemSources>,
    baselines: HashMap<String, Baseline>,
    pppoe_up_since: HashMap<String, (u32, Instant)>,
    shutdown_called: bool,
}

impl NetIfCollector {
    pub fn new(default_interval_ms: u32) -> Self {
        Self {
            default_interval_ms: default_interval_ms.max(1000),
            topology_every_n: 10,
            tick_count: 0,
            snapshot_seq: 0,
            sources: None,
            baselines: HashMap::new(),
            pppoe_up_since: HashMap::new(),
            shutdown_called: false,
        }
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown_called
    }
}

fn counter_regressed(prev: &NetIfCounterReading, cur: &NetIfCounterReading) -> bool {
    prev.ifindex != cur.ifindex
        || cur.rx_bytes < prev.rx_bytes
        || cur.tx_bytes < prev.tx_bytes
        || cur.rx_packets < prev.rx_packets
        || cur.tx_packets < prev.tx_packets
        || cur.rx_dropped < prev.rx_dropped
        || cur.tx_dropped < prev.tx_dropped
        || cur.rx_errors < prev.rx_errors
        || cur.tx_errors < prev.tx_errors
}

fn is_pppoe_iface(r: &NetIfCounterReading) -> bool {
    r.name.starts_with("ppp") || r.kind == "ppp"
}

fn is_wireguard_iface(r: &NetIfCounterReading) -> bool {
    r.kind == "wireguard" || r.name.starts_with("wg")
}

impl Collector for NetIfCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "net_if",
            min_interval_ms: 1000,
            default_interval_ms: self.default_interval_ms,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, ctx: &InitContext) -> ModuleCapability {
        self.sources = Some(ctx.sources.clone());
        match ctx.sources.net_if.probe() {
            Ok(()) => ModuleCapability {
                module_id: "net_if".into(),
                state: ModuleState::Ok as i32,
                min_interval_ms: 1000,
                supports_details: false,
                reason: String::new(),
            },
            Err(err) => {
                let state = match err {
                    SourceError::PermissionDenied(_) => ModuleState::PermissionDenied,
                    _ => ModuleState::Unsupported,
                };
                ModuleCapability {
                    module_id: "net_if".into(),
                    state: state as i32,
                    min_interval_ms: 1000,
                    supports_details: false,
                    reason: format!("net_if source unavailable: {err}"),
                }
            }
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        self.topology_every_n = cfg.topology_every_n.max(1);
        if !cfg.enabled {
            self.baselines.clear();
            self.pppoe_up_since.clear();
        }
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        let sources = self
            .sources
            .as_ref()
            .ok_or_else(|| CollectorError::Failed("net_if collector not initialized".into()))?;

        self.tick_count = self.tick_count.saturating_add(1);
        let readings = sources.net_if.read_interfaces()?;
        let ts = ctx.collected_at_ms;
        let carry_ms = Some(ctx.expected_interval_ms.max(1));

        let seen: HashSet<&str> = readings.iter().map(|r| r.name.as_str()).collect();
        self.baselines.retain(|k, _| seen.contains(k.as_str()));
        self.pppoe_up_since.retain(|k, _| seen.contains(k.as_str()));

        let ifnames: HashMap<u32, String> = readings
            .iter()
            .filter(|r| r.ifindex > 0)
            .map(|r| (r.ifindex, r.name.clone()))
            .collect();

        let mut samples = Vec::new();
        let mut iface_infos = Vec::with_capacity(readings.len());
        let mut wg_ifaces = Vec::new();

        for cur in readings {
            let iface_lbl = vec![label("iface", &cur.name)];

            let pppoe_uptime_secs = if is_pppoe_iface(&cur) {
                if cur.operstate == "up" {
                    let entry = self
                        .pppoe_up_since
                        .entry(cur.name.clone())
                        .or_insert((cur.ifindex, ctx.now));
                    if entry.0 != cur.ifindex {
                        *entry = (cur.ifindex, ctx.now);
                    }
                    let up = ctx.now.saturating_duration_since(entry.1).as_secs();
                    samples.push(make_sample(
                        ts,
                        metrics::NET_IF_PPPOE_UPTIME_SECS,
                        MetricUnit::Seconds,
                        MetricKind::Gauge,
                        iface_lbl.clone(),
                        carry_ms,
                        DataQuality::Ok,
                        CoverageState::Full,
                        Some(Value::GaugeValue(up as f64)),
                    ));
                    Some(up)
                } else {
                    self.pppoe_up_since.remove(&cur.name);
                    None
                }
            } else {
                None
            };

            if is_wireguard_iface(&cur) {
                wg_ifaces.push(cur.name.clone());
            }

            let parent_iface = if cur.parent_ifindex > 0 && cur.parent_ifindex != cur.ifindex {
                ifnames
                    .get(&cur.parent_ifindex)
                    .cloned()
                    .unwrap_or_default()
            } else {
                String::new()
            };
            iface_infos.push(InterfaceInfo {
                name: cur.name.clone(),
                ifindex: cur.ifindex,
                operstate: cur.operstate.clone(),
                mtu: cur.mtu,
                kind: cur.kind.clone(),
                parent_iface,
                vlan_id: cur.vlan_id,
                mac: cur.mac.clone(),
                pppoe_uptime_secs,
            });

            samples.push(make_sample(
                ts,
                metrics::NET_IF_OPERSTATE,
                MetricUnit::State,
                MetricKind::State,
                iface_lbl.clone(),
                carry_ms,
                DataQuality::Ok,
                CoverageState::Full,
                Some(Value::StateValue(StateValue {
                    current_state: cur.operstate.clone(),
                    restart_count: 0,
                    state_since_ms: ts,
                })),
            ));

            if let Some(prev) = self.baselines.get(&cur.name) {
                let dt_ms = ctx.now.saturating_duration_since(prev.at).as_millis() as u64;
                if dt_ms == 0 {
                    continue;
                }
                if counter_regressed(&prev.reading, &cur) {
                    for metric_id in [
                        metrics::NET_IF_RX_BYTES_RATE,
                        metrics::NET_IF_TX_BYTES_RATE,
                        metrics::NET_IF_RX_PACKETS_RATE,
                        metrics::NET_IF_TX_PACKETS_RATE,
                    ] {
                        samples.push(make_sample(
                            ts,
                            metric_id,
                            if metric_id.contains("bytes") {
                                MetricUnit::BytesPerSec
                            } else {
                                MetricUnit::PacketsPerSec
                            },
                            MetricKind::Rate,
                            iface_lbl.clone(),
                            Some(dt_ms),
                            DataQuality::CounterReset,
                            CoverageState::Partial,
                            None,
                        ));
                    }
                    self.baselines.insert(
                        cur.name.clone(),
                        Baseline {
                            reading: cur,
                            at: ctx.now,
                        },
                    );
                    continue;
                }

                let dt_sec = (dt_ms as f64) / 1000.0;
                let rx_b = cur.rx_bytes - prev.reading.rx_bytes;
                let tx_b = cur.tx_bytes - prev.reading.tx_bytes;
                let rx_p = cur.rx_packets - prev.reading.rx_packets;
                let tx_p = cur.tx_packets - prev.reading.tx_packets;
                let rx_d = cur.rx_dropped - prev.reading.rx_dropped;
                let tx_d = cur.tx_dropped - prev.reading.tx_dropped;
                let rx_e = cur.rx_errors - prev.reading.rx_errors;
                let tx_e = cur.tx_errors - prev.reading.tx_errors;

                for (metric_id, unit, delta) in [
                    (metrics::NET_IF_RX_BYTES_RATE, MetricUnit::BytesPerSec, rx_b),
                    (metrics::NET_IF_TX_BYTES_RATE, MetricUnit::BytesPerSec, tx_b),
                    (
                        metrics::NET_IF_RX_PACKETS_RATE,
                        MetricUnit::PacketsPerSec,
                        rx_p,
                    ),
                    (
                        metrics::NET_IF_TX_PACKETS_RATE,
                        MetricUnit::PacketsPerSec,
                        tx_p,
                    ),
                ] {
                    let rate = (delta as f64) / dt_sec;
                    samples.push(make_sample(
                        ts,
                        metric_id,
                        unit,
                        MetricKind::Rate,
                        iface_lbl.clone(),
                        Some(dt_ms),
                        DataQuality::Ok,
                        CoverageState::Full,
                        Some(Value::RateValue(RateValue {
                            value_per_sec: rate,
                            delta,
                            peak_per_sec: rate,
                        })),
                    ));
                }

                for (metric_id, delta) in [
                    (metrics::NET_IF_RX_DROPPED, rx_d),
                    (metrics::NET_IF_TX_DROPPED, tx_d),
                    (metrics::NET_IF_RX_ERRORS, rx_e),
                    (metrics::NET_IF_TX_ERRORS, tx_e),
                ] {
                    samples.push(make_sample(
                        ts,
                        metric_id,
                        MetricUnit::Packets,
                        MetricKind::CounterDelta,
                        iface_lbl.clone(),
                        Some(dt_ms),
                        DataQuality::Ok,
                        CoverageState::Full,
                        Some(Value::CounterDelta(delta)),
                    ));
                }
            }

            self.baselines.insert(
                cur.name.clone(),
                Baseline {
                    reading: cur,
                    at: ctx.now,
                },
            );
        }

        let every_n = self.topology_every_n.max(1) as u64;
        if self.tick_count == 1 || self.tick_count.is_multiple_of(every_n) {
            self.snapshot_seq = self.snapshot_seq.saturating_add(1);
            let mut degraded_reasons = Vec::new();
            let routes = match sources.topology.read_routes(&ifnames) {
                Ok(rs) => rs
                    .into_iter()
                    .map(|r| RouteEntry {
                        dst_ip: r.dst_ip,
                        prefix_len: r.prefix_len,
                        gateway_ip: r.gateway_ip,
                        out_iface: r.out_iface,
                        metric: r.metric,
                        table_id: r.table_id,
                    })
                    .collect(),
                Err(e) => {
                    degraded_reasons.push(format!("routes: {e}"));
                    Vec::new()
                }
            };
            let neighbors = match sources.topology.read_neighbors(&ifnames) {
                Ok(ns) => ns
                    .into_iter()
                    .map(|n| NeighborEntry {
                        ip: n.ip,
                        mac: n.mac,
                        iface: n.iface,
                        state: n.state,
                    })
                    .collect(),
                Err(e) => {
                    degraded_reasons.push(format!("neighbors: {e}"));
                    Vec::new()
                }
            };
            let wg_peers = match sources.topology.read_wg_peers(&wg_ifaces) {
                Ok(ps) => ps
                    .into_iter()
                    .map(|p| WireGuardPeer {
                        public_key: p.public_key,
                        endpoint_ip: p.endpoint_ip,
                        endpoint_port: p.endpoint_port,
                        latest_handshake_sec: p.latest_handshake_sec,
                        rx_bytes: p.rx_bytes,
                        tx_bytes: p.tx_bytes,
                        iface: p.iface,
                    })
                    .collect(),
                Err(e) => {
                    degraded_reasons.push(format!("wireguard: {e}"));
                    Vec::new()
                }
            };

            let degraded_reason = degraded_reasons.join("; ");
            let coverage = if degraded_reasons.is_empty() {
                CoverageState::Full
            } else {
                CoverageState::Partial
            };
            let topo = TopologySnapshot {
                collected_at_ms: ts,
                iface: String::new(),
                routes,
                neighbors,
                wg_peers,
                interfaces: iface_infos,
                chunk_index: 0,
                chunk_total: 1,
                snapshot_seq: self.snapshot_seq,
                coverage: coverage as i32,
                degraded_reason: degraded_reason.clone(),
            };
            if degraded_reasons.is_empty() {
                Ok(CollectOutput::ok(samples).with_topologies(vec![topo]))
            } else {
                Ok(CollectOutput::degraded(samples, degraded_reason).with_topologies(vec![topo]))
            }
        } else {
            Ok(CollectOutput::ok(samples))
        }
    }

    fn shutdown(&mut self) {
        self.shutdown_called = true;
        self.baselines.clear();
        self.pppoe_up_since.clear();
    }
}
