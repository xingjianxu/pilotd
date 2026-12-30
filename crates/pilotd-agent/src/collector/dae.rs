use std::collections::BTreeMap;
use std::time::Instant;

use pilotd_proto::dae::{Group, Node, Overview, Snapshot};
use pilotd_proto::dae_history::{
    valid_id, valid_name, SelectionChange, MAX_HISTORY_GROUPS, MAX_HISTORY_NODES,
    MAX_HISTORY_OUTBOUNDS, NODE_AVAILABILITY, NODE_LATENCY, OUTBOUND_DOWNLOAD, OUTBOUND_UPLOAD,
    SELECTION_CHANGE,
};
use pilotd_proto::v1::{
    metric_sample::Value, CoverageState, DataQuality, MetricKind, MetricSample, MetricUnit,
    ModuleCapability, ModuleState, RateValue, RatioValue, StateValue,
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

use super::{
    label, make_sample, CollectContext, CollectOutput, Collector, CollectorError, CollectorMeta,
    EffectiveModuleConfig, InitContext,
};
use crate::{config::DaeConfig, source::dae};

const MIN_INTERVAL_MS: u32 = 10_000;
const DEFAULT_INTERVAL_MS: u32 = 30_000;
const CLOCK_TOLERANCE_MS: u64 = 5_000;

pub struct DaeCollector {
    config: DaeConfig,
    previous: Option<Poll>,
    interval_ms: u32,
}

type OutboundCounters = BTreeMap<(String, String), (u64, u64)>;

struct Poll {
    now: Instant,
    timestamp_ms: i64,
    instance: String,
    generation: String,
    uptime_seconds: Option<u64>,
    counter_since: Option<String>,
    outbounds: Option<OutboundCounters>,
    groups: Option<BTreeMap<String, Group>>,
    node_names: BTreeMap<String, String>,
    health: Option<HealthChecks>,
}

type HealthChecks = BTreeMap<(String, &'static str, &'static str, &'static str), ObservedHealth>;

struct ObservedHealth {
    timestamp_ms: i64,
    available: bool,
    latency_ms: Option<f64>,
}

impl DaeCollector {
    pub fn new(config: DaeConfig) -> Self {
        Self {
            config,
            previous: None,
            interval_ms: DEFAULT_INTERVAL_MS,
        }
    }

    fn observe(&mut self, ctx: &CollectContext, snapshot: &Snapshot) -> CollectOutput {
        let Some(overview) = &snapshot.overview else {
            self.previous = None;
            return CollectOutput::degraded(vec![], "dae runtime unavailable".into());
        };
        if overview.process.is_some() {
            self.previous = None;
            return CollectOutput {
                coverage: CoverageState::Partial,
                reason: "dae process only".into(),
                ..CollectOutput::ok(Vec::new())
            };
        }
        let Some(runtime) = overview.runtime.as_ref().filter(|r| {
            r.state == "running" && !r.instance_id.is_empty() && !r.generation_id.is_empty()
        }) else {
            self.previous = None;
            return CollectOutput::degraded(vec![], "dae is not running".into());
        };
        let available =
            |section: &str| snapshot.errors.iter().all(|error| error.section != section);
        let outbounds = available("outbounds").then(|| {
            overview
                .outbounds
                .iter()
                .filter(|o| matches!(o.kind.as_str(), "group" | "builtin") && valid_name(&o.name))
                .map(|o| {
                    (
                        (o.kind.clone(), o.name.clone()),
                        (o.upload_bytes, o.download_bytes),
                    )
                })
                .collect()
        });
        // Each event compares two explicit selections for the same group.
        // Pagination of other resources does not invalidate those observations.
        let groups = available("groups").then(|| {
            overview
                .groups
                .iter()
                .filter(|group| valid_id(&group.id) && valid_name(&group.name))
                .map(|group| (group.id.clone(), group.clone()))
                .collect()
        });
        let node_names = overview
            .nodes
            .iter()
            .filter(|node| valid_id(&node.id) && valid_name(&node.name))
            .map(|node| (node.id.clone(), node.name.clone()))
            .collect();
        let current = Poll {
            now: ctx.now,
            timestamp_ms: ctx.collected_at_ms,
            instance: runtime.instance_id.clone(),
            generation: runtime.generation_id.clone(),
            uptime_seconds: runtime.uptime_seconds,
            counter_since: overview
                .counter_since
                .clone()
                .filter(|value| !value.is_empty()),
            outbounds,
            groups,
            node_names,
            health: available("nodes").then(|| collect_health(overview)),
        };

        let mut samples = Vec::new();
        if let Some(prev) = &self.previous {
            let elapsed_ms = current.continuous_interval_ms(prev, ctx.expected_interval_ms);
            if let Some(elapsed_ms) = elapsed_ms {
                current.append_health(prev, &mut samples);
                let epochs = current
                    .counter_since
                    .as_ref()
                    .zip(prev.counter_since.as_ref());
                if current.counters_rolled_back(prev) || epochs.is_some_and(|(a, b)| a != b) {
                    current.append_rate_boundary(DataQuality::CounterReset, &mut samples);
                } else {
                    current.append_selections(prev, &mut samples);
                    if epochs.is_some() {
                        current.append_rates(prev, elapsed_ms, &mut samples);
                    }
                }
            } else {
                current.append_rate_boundary(DataQuality::Gap, &mut samples);
            }
        }
        self.previous = Some(current);

        let limited = overview.nodes.len() > MAX_HISTORY_NODES
            || overview.outbounds.len() > MAX_HISTORY_OUTBOUNDS
            || overview.groups.len() > MAX_HISTORY_GROUPS;
        if limited {
            CollectOutput::degraded(samples, "dae history dimension limit".into())
        } else if snapshot.truncated || !snapshot.errors.is_empty() {
            CollectOutput::degraded(samples, "dae overview partly unavailable".into())
        } else {
            CollectOutput::ok(samples)
        }
    }
}

impl Collector for DaeCollector {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta {
            module_id: "dae",
            min_interval_ms: MIN_INTERVAL_MS,
            default_interval_ms: DEFAULT_INTERVAL_MS,
            supports_details: false,
            required_caps: 0,
        }
    }

    fn init(&mut self, _: &InitContext) -> ModuleCapability {
        ModuleCapability {
            module_id: "dae".into(),
            state: ModuleState::Ok as i32,
            min_interval_ms: MIN_INTERVAL_MS,
            supports_details: false,
            reason: String::new(),
        }
    }

    fn reconfigure(&mut self, cfg: &EffectiveModuleConfig) -> Result<(), CollectorError> {
        if !cfg.enabled || cfg.interval_ms != self.interval_ms {
            self.previous = None;
        }
        self.interval_ms = cfg.interval_ms;
        Ok(())
    }

    fn collect(&mut self, ctx: &CollectContext) -> Result<CollectOutput, CollectorError> {
        match dae::read(&self.config, "overview") {
            Ok(snapshot) => Ok(self.observe(ctx, &snapshot)),
            Err(code) => {
                self.previous = None;
                if code == "not_found" {
                    // No local service is an ordinary idle tick. Keep discovery
                    // scheduled, with no measurements and no degraded alert.
                    return Ok(CollectOutput {
                        coverage: CoverageState::Unavailable,
                        reason: "dae awaiting discovery".into(),
                        ..CollectOutput::ok(Vec::new())
                    });
                }
                Ok(CollectOutput::degraded(
                    vec![],
                    format!("dae overview {code}"),
                ))
            }
        }
    }

    fn shutdown(&mut self) {
        self.previous = None;
    }
}

impl Poll {
    fn continuous_interval_ms(&self, prev: &Self, expected_ms: u64) -> Option<u64> {
        if self.instance != prev.instance
            || self.generation != prev.generation
            || self
                .uptime_seconds
                .zip(prev.uptime_seconds)
                .is_some_and(|(cur, prev)| cur < prev)
        {
            return None;
        }
        let elapsed_ms = self.now.saturating_duration_since(prev.now).as_millis() as u64;
        let wall_ms = u64::try_from(self.timestamp_ms.saturating_sub(prev.timestamp_ms)).ok()?;
        let allowance = (expected_ms / 2).max(CLOCK_TOLERANCE_MS);
        (elapsed_ms > 0
            && wall_ms > 0
            && elapsed_ms <= pilotd_proto::dae_history::MAX_COVERAGE_MS
            && elapsed_ms <= expected_ms.saturating_add(allowance)
            && elapsed_ms.abs_diff(wall_ms) <= CLOCK_TOLERANCE_MS)
            .then_some(elapsed_ms)
    }

    fn counters_rolled_back(&self, prev: &Self) -> bool {
        self.outbounds
            .as_ref()
            .zip(prev.outbounds.as_ref())
            .is_some_and(|(current, previous)| {
                current.iter().any(|(key, &(up, down))| {
                    previous
                        .get(key)
                        .is_some_and(|&(prev_up, prev_down)| up < prev_up || down < prev_down)
                })
            })
    }

    fn append_health(&self, prev: &Self, samples: &mut Vec<MetricSample>) {
        let Some((health, last_health)) = self.health.as_ref().zip(prev.health.as_ref()) else {
            return;
        };
        for ((node_id, protocol, purpose, version), observation) in health {
            let timestamp_ms = observation.timestamp_ms;
            // dae exports RFC 3339 timestamps at second precision. A result
            // produced after the previous poll can carry that poll's second.
            let prev_second_ms = prev.timestamp_ms.div_euclid(1_000) * 1_000;
            let already_seen = last_health
                .get(&(node_id.clone(), protocol, purpose, version))
                .is_some_and(|older| {
                    older.timestamp_ms <= prev.timestamp_ms && older.timestamp_ms >= timestamp_ms
                });
            if timestamp_ms < prev_second_ms || timestamp_ms > self.timestamp_ms || already_seen {
                continue;
            }
            let labels = vec![
                label("node_id", node_id),
                label("protocol", *protocol),
                label("purpose", *purpose),
                label("ip_version", *version),
            ];
            samples.push(make_sample(
                timestamp_ms,
                NODE_AVAILABILITY,
                MetricUnit::Ppm,
                MetricKind::Ratio,
                labels.clone(),
                None,
                DataQuality::Ok,
                CoverageState::Partial,
                Some(Value::RatioValue(RatioValue {
                    numerator: u64::from(observation.available),
                    denominator: 1,
                    loss_ppm: Some(if observation.available { 1_000_000 } else { 0 }),
                })),
            ));
            samples.push(make_sample(
                timestamp_ms,
                NODE_LATENCY,
                MetricUnit::Milliseconds,
                MetricKind::Gauge,
                labels,
                None,
                if observation.latency_ms.is_some() {
                    DataQuality::Ok
                } else {
                    DataQuality::NoData
                },
                CoverageState::Partial,
                observation.latency_ms.map(Value::GaugeValue),
            ));
        }
    }

    fn append_rates(&self, prev: &Self, elapsed_ms: u64, samples: &mut Vec<MetricSample>) {
        let Some((current, previous)) = self.outbounds.as_ref().zip(prev.outbounds.as_ref()) else {
            return;
        };
        for ((kind, name), &(up, down)) in current.iter().take(MAX_HISTORY_OUTBOUNDS) {
            let Some(&(prev_up, prev_down)) = previous.get(&(kind.clone(), name.clone())) else {
                continue;
            };
            for (metric, delta) in [
                (OUTBOUND_UPLOAD, up - prev_up),
                (OUTBOUND_DOWNLOAD, down - prev_down),
            ] {
                let rate = delta as f64 * 1_000.0 / elapsed_ms as f64;
                samples.push(make_sample(
                    self.timestamp_ms,
                    metric,
                    MetricUnit::BytesPerSec,
                    MetricKind::Rate,
                    vec![label("kind", kind), label("outbound", name)],
                    Some(elapsed_ms),
                    DataQuality::Ok,
                    CoverageState::Partial,
                    Some(Value::RateValue(RateValue {
                        value_per_sec: rate,
                        peak_per_sec: rate,
                        delta,
                    })),
                ));
            }
        }
    }

    fn append_rate_boundary(&self, quality: DataQuality, samples: &mut Vec<MetricSample>) {
        let Some(outbounds) = &self.outbounds else {
            return;
        };
        for (kind, name) in outbounds.keys().take(MAX_HISTORY_OUTBOUNDS) {
            for metric in [OUTBOUND_UPLOAD, OUTBOUND_DOWNLOAD] {
                samples.push(make_sample(
                    self.timestamp_ms,
                    metric,
                    MetricUnit::BytesPerSec,
                    MetricKind::Rate,
                    vec![label("kind", kind), label("outbound", name)],
                    None,
                    quality,
                    CoverageState::Unavailable,
                    None,
                ));
            }
        }
    }

    fn append_selections(&self, prev: &Self, samples: &mut Vec<MetricSample>) {
        let Some((current, previous)) = self.groups.as_ref().zip(prev.groups.as_ref()) else {
            return;
        };
        for (id, group) in current.iter().take(MAX_HISTORY_GROUPS) {
            let Some(old) = previous.get(id) else {
                continue;
            };
            for (protocol, from, to) in [
                ("tcp", &old.tcp_member_id, &group.tcp_member_id),
                ("udp", &old.udp_member_id, &group.udp_member_id),
            ] {
                let Some((from, to)) = from.as_ref().zip(to.as_ref()) else {
                    continue;
                };
                let event = SelectionChange {
                    observed_at_ms: self.timestamp_ms,
                    group_id: group.id.clone(),
                    group_name: group.name.clone(),
                    protocol: protocol.into(),
                    from_node_id: from.clone(),
                    to_node_id: to.clone(),
                    from_node_name: prev.node_names.get(from).cloned(),
                    to_node_name: self.node_names.get(to).cloned(),
                };
                if !event.valid() {
                    continue;
                }
                let Ok(encoded) = serde_json::to_string(&event) else {
                    continue;
                };
                samples.push(make_sample(
                    self.timestamp_ms,
                    SELECTION_CHANGE,
                    MetricUnit::State,
                    MetricKind::State,
                    vec![],
                    None,
                    DataQuality::Ok,
                    CoverageState::Partial,
                    Some(Value::StateValue(StateValue {
                        current_state: encoded,
                        restart_count: 0,
                        state_since_ms: self.timestamp_ms,
                    })),
                ));
            }
        }
    }
}

fn collect_health(overview: &Overview) -> HealthChecks {
    let mut nodes: Vec<&Node> = overview
        .nodes
        .iter()
        .filter(|node| valid_id(&node.id))
        .collect();
    nodes.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    nodes.dedup_by(|a, b| a.id == b.id);
    let mut observations = HealthChecks::new();
    for node in nodes.into_iter().take(MAX_HISTORY_NODES) {
        for check in &node.health {
            let (protocol, purpose) = match (check.transport.as_str(), check.purpose.as_str()) {
                ("tcp", "data") => ("tcp", "data"),
                ("udp", "data") => ("udp", "data"),
                ("udp", "dns") => ("udp", "dns"),
                _ => continue,
            };
            let version = match check.ip_version.as_str() {
                "4" | "ipv4" => "4",
                "6" | "ipv6" => "6",
                _ => continue,
            };
            let Ok(observed) = OffsetDateTime::parse(&check.observed_at, &Rfc3339) else {
                continue;
            };
            let Ok(timestamp_ms) = i64::try_from(observed.unix_timestamp_nanos() / 1_000_000)
            else {
                continue;
            };
            let available = match check.state.as_str() {
                "healthy" => true,
                "unavailable" => false,
                _ => continue,
            };
            let latency_ms = check
                .latency_ms
                .filter(|v| available && v.is_finite() && *v >= 0.0);
            let key = (node.id.clone(), protocol, purpose, version);
            match observations.entry(key) {
                std::collections::btree_map::Entry::Occupied(old)
                    if old.get().timestamp_ms >= timestamp_ms => {}
                entry => {
                    entry.insert_entry(ObservedHealth {
                        timestamp_ms,
                        available,
                        latency_ms,
                    });
                }
            }
        }
    }
    observations
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotd_proto::dae::{Health, Outbound, Runtime, SectionError};
    use std::time::Duration;

    const BASE_MS: i64 = 1_767_225_600_000;

    fn context(start: Instant, elapsed_ms: u64) -> CollectContext {
        CollectContext {
            collected_at_ms: BASE_MS + elapsed_ms as i64,
            now: start + Duration::from_millis(elapsed_ms),
            expected_interval_ms: 10_000,
            include_details: false,
        }
    }

    fn overview(member: &str, byte_total: u64, last_check: &str) -> Snapshot {
        Snapshot {
            overview: Some(Overview {
                runtime: Some(Runtime {
                    instance_id: "one".into(),
                    generation_id: "gen_one".into(),
                    state: "running".into(),
                    ..Default::default()
                }),
                counter_since: Some("2026-01-01T00:00:00Z".into()),
                outbounds: vec![Outbound {
                    kind: "group".into(),
                    name: "test".into(),
                    upload_bytes: byte_total,
                    download_bytes: byte_total,
                    ..Default::default()
                }],
                groups: vec![Group {
                    id: "g_sample".into(),
                    name: "sample".into(),
                    tcp_member_id: Some(member.into()),
                    ..Default::default()
                }],
                nodes: vec![
                    Node {
                        id: "n_one".into(),
                        name: "home".into(),
                        health: vec![Health {
                            transport: "tcp".into(),
                            purpose: "data".into(),
                            ip_version: "ipv4".into(),
                            state: "healthy".into(),
                            observed_at: last_check.into(),
                            latency_ms: Some(25.0),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    Node {
                        id: "n_two".into(),
                        name: "travel".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn at(start: Instant, seconds: u64) -> CollectContext {
        context(start, seconds * 1_000 + 250)
    }

    #[test]
    fn samples_new_health_counts_and_keeps_previous_selection_name() {
        let mut collector = DaeCollector::new(DaeConfig::default());
        let start = Instant::now();
        let mut snapshot = overview("n_one", 500, "2025-12-31T23:59:59Z");
        assert!(collector
            .observe(&at(start, 0), &snapshot)
            .samples
            .is_empty());

        // The source reports timestamps at second resolution. A result at
        // t=0.750 can carry 00:00:00 even though the first poll was at t=0.250.
        snapshot = overview("n_two", 3_500, "2026-01-01T00:00:00Z");
        let samples = collector.observe(&at(start, 10), &snapshot).samples;
        let get = |id| samples.iter().find(|s| s.metric_id == id).unwrap();
        assert!(matches!(
            get(NODE_AVAILABILITY).value,
            Some(Value::RatioValue(RatioValue {
                numerator: 1,
                denominator: 1,
                ..
            }))
        ));
        assert!(matches!(
            get(NODE_LATENCY).value,
            Some(Value::GaugeValue(25.0))
        ));
        assert!(matches!(
            get(OUTBOUND_DOWNLOAD).value,
            Some(Value::RateValue(RateValue {
                delta: 3_000,
                value_per_sec: 300.0,
                ..
            }))
        ));
        let Some(Value::StateValue(event)) = &get(SELECTION_CHANGE).value else {
            panic!("selection event has no value");
        };
        let event: SelectionChange = serde_json::from_str(&event.current_state).unwrap();
        assert_eq!(event.from_node_name.as_deref(), Some("home"));
        assert_eq!(event.to_node_name.as_deref(), Some("travel"));
        assert_eq!(event.observed_at_ms, BASE_MS + 10_250);

        let samples = collector.observe(&at(start, 20), &snapshot).samples;
        assert_eq!(samples.len(), 2);
        assert!(samples
            .iter()
            .all(|s| { matches!(s.value, Some(Value::RateValue(RateValue { delta: 0, .. }))) }));
    }

    #[test]
    fn observed_group_changes_survive_node_pagination_and_unavailable_counters() {
        let mut collector = DaeCollector::new(DaeConfig::default());
        let start = Instant::now();
        for (second, member) in [(0, "n_one"), (10, "n_two")] {
            let mut snapshot = overview(member, 1000, "2026-01-01T00:00:00Z");
            snapshot.truncated = true;
            snapshot.errors.push(SectionError {
                section: "outbounds".into(),
                code: "unsupported".into(),
            });
            let data = snapshot.overview.as_mut().unwrap();
            data.counter_since = None;
            data.nodes.clear();
            let output = collector.observe(&at(start, second), &snapshot);
            if second == 0 {
                assert!(output.samples.is_empty());
            } else {
                assert_eq!(output.samples.len(), 1);
                assert_eq!(output.samples[0].metric_id, SELECTION_CHANGE);
            }
        }
    }

    #[test]
    fn resets_and_partial_observations_break_selection_continuity() {
        let mut collector = DaeCollector::new(DaeConfig::default());
        let start = Instant::now();
        let time = "2026-01-01T00:00:00Z";
        collector.observe(&at(start, 0), &overview("n_one", 1_000, time));
        let reset = collector.observe(&at(start, 10), &overview("n_two", 10, time));
        assert_eq!(reset.samples.len(), 2);
        assert!(reset
            .samples
            .iter()
            .all(|sample| sample.value.is_none()
                && sample.quality == DataQuality::CounterReset as i32));
        let long_gap = collector.observe(&at(start, 50), &overview("n_one", 20, time));
        assert_eq!(long_gap.samples.len(), 2);
        assert!(long_gap
            .samples
            .iter()
            .all(|sample| sample.value.is_none() && sample.quality == DataQuality::Gap as i32));
        let mut restarted = overview("n_two", 30, time);
        restarted
            .overview
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap()
            .instance_id = "two".into();
        let output = collector.observe(&at(start, 60), &restarted);
        assert!(output.samples.iter().all(|sample| sample.value.is_none()));

        restarted.errors.push(SectionError {
            section: "groups".into(),
            code: "timeout".into(),
        });
        collector.observe(&at(start, 70), &restarted);
        restarted.errors.clear();
        restarted.overview.as_mut().unwrap().groups[0].tcp_member_id = Some("n_one".into());
        let recovered = collector.observe(&at(start, 80), &restarted);
        assert!(recovered
            .samples
            .iter()
            .all(|sample| sample.metric_id != SELECTION_CHANGE));

        let mut suspended = restarted;
        suspended
            .overview
            .as_mut()
            .unwrap()
            .runtime
            .as_mut()
            .unwrap()
            .state = "suspended".into();
        assert!(collector
            .observe(&at(start, 90), &suspended)
            .samples
            .is_empty());
        assert!(collector
            .observe(&at(start, 100), &overview("n_two", 50, time))
            .samples
            .is_empty());
    }
}
