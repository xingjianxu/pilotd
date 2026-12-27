//! Fold short measurements into a single regular monitoring interval.
//! Only interval values need memory between ticks. Instantaneous values are
//! taken from the actual regular tick, never carried forward from a live view.
use std::collections::HashMap;

use pilotd_proto::v1::{
    metric_sample::Value, LanPeerDelta, LanPeerWindow, MetricKind, MetricSample,
};
use prost::Message;

use super::CollectedBatch;

// Bound dimension churn independently of the configured regular interval.
const MAX_SERIES: usize = 16_384;

#[derive(Default)]
pub(super) struct RegularWindow {
    series: HashMap<Vec<u8>, (MetricSample, u64)>,
    completed: Vec<MetricSample>,
    peers: HashMap<String, PeerTotals>,
    completed_peers: Vec<LanPeerWindow>,
    pair_count: usize,
}

#[derive(Default)]
struct PeerTotals {
    end: i64,
    duration: u64,
    partial: bool,
    rows: HashMap<(String, String, String, String), LanPeerDelta>,
}

impl PeerTotals {
    fn finish(self, scope: String) -> LanPeerWindow {
        LanPeerWindow {
            scope,
            collected_at_ms: self.end,
            duration_ms: self.duration,
            partial: self.partial,
            rows: self.rows.into_values().collect(),
            parts: 1,
            ..Default::default()
        }
    }
}

// UTC millisecond timestamps and a monotonic duration can round differently.
// A longer gap must not be shifted into the next valid measurement.
fn contiguous(previous: i64, end: i64, duration: u64) -> bool {
    duration == 0 || previous == end || previous.abs_diff(end.saturating_sub(duration as i64)) <= 2
}

fn interval_value(s: &MetricSample) -> bool {
    // A probe describes one completed attempt, not a counter accumulated
    // between ticks. Additional attempts serve only the live view.
    if s.metric_id.starts_with("probe.") {
        return false;
    }
    matches!(
        s.kind(),
        MetricKind::Rate | MetricKind::CounterDelta | MetricKind::TrafficDelta | MetricKind::Ratio
    ) || matches!(
        s.value,
        Some(
            Value::RateValue(_)
                | Value::CounterDelta(_)
                | Value::TrafficDelta(_)
                | Value::RatioValue(_)
        )
    ) || s.metric_id.starts_with("sys.cpu.")
        || s.metric_id.starts_with("sys.psi.")
        || (s.metric_id.starts_with("sys.disk_io.") && !s.metric_id.ends_with(".in_flight"))
}

// Use the complete traffic identity (including direction, addresses and marks)
// even when two eBPF samples share the same graph labels.
fn series_key(s: &MetricSample) -> Vec<u8> {
    let mut key = Vec::new();
    s.metric_id.encode_length_delimited(&mut key).unwrap();
    for label in &s.labels {
        label.encode_length_delimited(&mut key).unwrap();
    }
    if let Some(Value::TrafficDelta(t)) = &s.value {
        let mut identity = t.clone();
        identity.bytes_delta = 0;
        identity.packets_delta = 0;
        identity.encode_length_delimited(&mut key).unwrap();
    }
    key
}

fn merge(total: &mut MetricSample, next: MetricSample, weight: u64, extra: u64) {
    let a = total.covered_duration_ms.unwrap_or(0);
    let b = next.covered_duration_ms.unwrap_or(0);
    // Multiple LAN peers can contribute to the same client in one measurement.
    let duration = if next.collected_at_ms == total.collected_at_ms {
        a.max(b)
    } else {
        a.saturating_add(b)
    };
    match (&mut total.value, next.value) {
        (Some(Value::CounterDelta(x)), Some(Value::CounterDelta(y))) => *x = x.saturating_add(y),
        (Some(Value::TrafficDelta(x)), Some(Value::TrafficDelta(y))) => {
            x.bytes_delta = x.bytes_delta.saturating_add(y.bytes_delta);
            x.packets_delta = x.packets_delta.saturating_add(y.packets_delta);
        }
        (Some(Value::RateValue(x)), Some(Value::RateValue(y))) => {
            x.delta = x.delta.saturating_add(y.delta);
            x.value_per_sec = x.delta as f64 * 1000.0 / duration.max(1) as f64;
            x.peak_per_sec = x.peak_per_sec.max(y.peak_per_sec);
        }
        (Some(Value::RatioValue(x)), Some(Value::RatioValue(y))) => {
            x.numerator = x.numerator.saturating_add(y.numerator);
            x.denominator = x.denominator.saturating_add(y.denominator);
            x.loss_ppm = (x.denominator != 0).then(|| {
                ((x.numerator as u128 * 1_000_000 + x.denominator as u128 / 2)
                    / x.denominator as u128)
                    .min(1_000_000) as u32
            });
        }
        (Some(Value::GaugeValue(x)), Some(Value::GaugeValue(y))) => {
            *x += (y - *x) * extra as f64 / weight.saturating_add(extra).max(1) as f64;
        }
        (None, None) => {}
        _ => unreachable!("only like measurements are merged"),
    }
    total.collected_at_ms = next.collected_at_ms;
    total.covered_duration_ms = (duration > 0).then_some(duration);
}

impl RegularWindow {
    pub(super) fn is_empty(&self) -> bool {
        self.series.is_empty() && self.peers.is_empty()
    }

    pub(super) fn add(&mut self, batch: &mut CollectedBatch, due: bool, interval_ms: u32) -> u64 {
        let mut dropped = 0;
        let mut regular = Vec::new();
        // Disk await is total wait divided by operation count. All other
        // interval gauges (e.g. CPU) are weighted by elapsed time.
        let mut operations = HashMap::new();
        for sample in &batch.samples {
            let id = match sample.metric_id.as_str() {
                "sys.disk_io.read_ops_rate" => "sys.disk_io.read_await_ms",
                "sys.disk_io.write_ops_rate" => "sys.disk_io.write_await_ms",
                _ => continue,
            };
            if let Some(Value::RateValue(rate)) = &sample.value {
                let mut target = sample.clone();
                target.metric_id = id.into();
                operations.insert(series_key(&target), rate.delta);
            }
        }
        for mut s in std::mem::take(&mut batch.samples) {
            if !interval_value(&s) {
                if due {
                    if s.covered_duration_ms.is_some() {
                        s.covered_duration_ms = Some(interval_ms.into());
                    }
                    regular.push(s);
                }
                continue;
            }
            let key = series_key(&s);
            let weight = operations
                .get(&key)
                .copied()
                .unwrap_or(s.covered_duration_ms.unwrap_or(0));
            if let Some((total, accumulated)) = self.series.get_mut(&key) {
                if total.value.as_ref().map(std::mem::discriminant)
                    == s.value.as_ref().map(std::mem::discriminant)
                    && total.quality == s.quality
                    && total.coverage == s.coverage
                    && contiguous(
                        total.collected_at_ms,
                        s.collected_at_ms,
                        s.covered_duration_ms.unwrap_or(0),
                    )
                {
                    merge(total, s, *accumulated, weight);
                    *accumulated = accumulated.saturating_add(weight);
                } else if self.completed.len() < MAX_SERIES {
                    self.completed.push(std::mem::replace(total, s));
                    *accumulated = weight;
                } else {
                    dropped += 1;
                }
            } else if self.series.len() < MAX_SERIES {
                self.series.insert(key, (s, weight));
            } else {
                dropped += 1;
            }
        }
        for window in std::mem::take(&mut batch.peer_windows) {
            // TC and LAN workers wake independently. Use the source window's
            // clock, not the time at which the LAN worker drained its queue.
            let totals = self.peers.entry(window.scope.clone()).or_default();
            if totals.duration > 0
                && (!contiguous(totals.end, window.collected_at_ms, window.duration_ms)
                    || totals.duration.saturating_add(window.duration_ms) > 3_600_000
                    || totals
                        .end
                        .saturating_sub(totals.duration as i64)
                        .div_euclid(60_000)
                        != window.collected_at_ms.saturating_sub(1).div_euclid(60_000))
            {
                if self.completed_peers.len() >= 1024 {
                    dropped += 1;
                    totals.partial = true;
                    continue;
                }
                self.completed_peers
                    .push(std::mem::take(totals).finish(window.scope));
            }
            totals.end = window.collected_at_ms;
            totals.duration = totals.duration.saturating_add(window.duration_ms);
            totals.partial |= window.partial;
            for row in window.rows {
                let key = (
                    row.ip.clone(),
                    row.mac.clone(),
                    row.hostname.clone(),
                    row.peer.clone(),
                );
                if let Some(prev) = totals.rows.get_mut(&key) {
                    crate::source::lan_clients::merge_paths(prev, row.paths);
                    prev.upload = prev.upload.saturating_add(row.upload);
                    prev.download = prev.download.saturating_add(row.download);
                } else if self.pair_count < MAX_SERIES {
                    self.pair_count += 1;
                    totals.rows.insert(key, row);
                } else {
                    totals.partial = true;
                    dropped += 1;
                }
            }
        }
        if due {
            regular.append(&mut self.completed);
            regular.extend(self.series.drain().map(|(_, (s, _))| s));
            batch.samples = regular;
            batch.peer_windows.append(&mut self.completed_peers);
            batch
                .peer_windows
                .extend(self.peers.drain().map(|(scope, p)| p.finish(scope)));
            self.pair_count = 0;
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotd_proto::v1::{DataQuality, RateValue};

    fn tick(time: i64, samples: Vec<MetricSample>) -> CollectedBatch {
        CollectedBatch {
            delivery: crate::scheduler::Delivery::Regular,
            module_id: "test".into(),
            collected_at_ms: time,
            topologies: vec![],
            samples,
            peer_windows: vec![],
        }
    }

    #[test]
    fn only_regular_probes_count_and_cross_minute_peer_data_stays_separate() {
        let mut window = RegularWindow::default();
        for (time, duration, upload) in [(61000, 3000, 0), (62000, 1000, 400)] {
            let mut batch = tick(
                time,
                vec![MetricSample {
                    metric_id: "probe.sent".into(),
                    kind: MetricKind::CounterDelta as i32,
                    value: Some(Value::CounterDelta(1)),
                    collected_at_ms: time,
                    ..Default::default()
                }],
            );
            batch.peer_windows.push(LanPeerWindow {
                scope: "lan".into(),
                collected_at_ms: time,
                duration_ms: duration,
                rows: vec![LanPeerDelta {
                    upload,
                    ..Default::default()
                }],
                ..Default::default()
            });
            assert_eq!(window.add(&mut batch, time == 62000, 4000), 0);
            if time == 62000 {
                assert_eq!(batch.samples.len(), 1);
                assert_eq!(batch.samples[0].collected_at_ms, 62000);
                assert_eq!(batch.samples[0].value, Some(Value::CounterDelta(1)));
                assert_eq!(batch.peer_windows.len(), 2);
                assert_eq!(batch.peer_windows[1].rows[0].upload, 400);
            }
        }
    }

    #[test]
    fn disk_await_uses_operations_instead_of_elapsed_time() {
        let mut window = RegularWindow::default();
        for (time, ops, wait) in [(1000, 1, 100.), (2000, 99, 1.)] {
            let sample = |id: &str, value| MetricSample {
                metric_id: id.into(),
                value: Some(value),
                collected_at_ms: time,
                covered_duration_ms: Some(1000),
                ..Default::default()
            };
            let mut batch = tick(
                time,
                vec![
                    sample("sys.disk_io.read_await_ms", Value::GaugeValue(wait)),
                    sample(
                        "sys.disk_io.read_ops_rate",
                        Value::RateValue(RateValue {
                            delta: ops,
                            ..Default::default()
                        }),
                    ),
                ],
            );
            assert_eq!(window.add(&mut batch, time == 2000, 2000), 0);
            if time == 2000 {
                let await_sample = batch
                    .samples
                    .iter()
                    .find(|s| s.metric_id.ends_with("await_ms"))
                    .unwrap();
                let Some(Value::GaugeValue(avg)) = await_sample.value else {
                    panic!()
                };
                assert!((avg - 1.99).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn preserve_counter_resets_and_peer_gaps_on_the_source_clock() {
        let mut window = RegularWindow::default();
        for time in [29000, 30000, 31000] {
            let reset = time == 30000;
            let mut batch = tick(
                time + 4000,
                vec![MetricSample {
                    metric_id: "net_if.tx_errors".into(),
                    kind: MetricKind::CounterDelta as i32,
                    value: (!reset).then_some(Value::CounterDelta(7)),
                    quality: if reset {
                        DataQuality::CounterReset
                    } else {
                        DataQuality::Ok
                    } as i32,
                    collected_at_ms: time,
                    covered_duration_ms: Some(1000),
                    ..Default::default()
                }],
            );
            if !reset {
                batch.peer_windows.push(LanPeerWindow {
                    scope: "lan".into(),
                    collected_at_ms: time,
                    duration_ms: 1000,
                    ..Default::default()
                });
            }
            assert_eq!(window.add(&mut batch, time == 31000, 30000), 0);
            if time == 31000 {
                assert_eq!(batch.samples.len(), 3);
                assert_eq!(batch.samples[1].quality(), DataQuality::CounterReset);
                assert_eq!(batch.samples[1].value, None);
                assert_eq!(
                    batch
                        .peer_windows
                        .iter()
                        .map(|w| (w.collected_at_ms, w.duration_ms))
                        .collect::<Vec<_>>(),
                    [(29000, 1000), (31000, 1000)]
                );
            }
        }
    }

    #[test]
    fn full_interval_rates_deltas_cpu_and_last_gauge_survive_a_boost() {
        let mut window = RegularWindow::default();
        for (time, dt, v) in [(1000, 1000, 90.), (30000, 29000, 30.)] {
            let sample = |id: &str, value| MetricSample {
                metric_id: id.into(),
                value: Some(value),
                collected_at_ms: time,
                covered_duration_ms: Some(dt),
                ..Default::default()
            };
            let mut batch = CollectedBatch {
                delivery: crate::scheduler::Delivery::Regular,
                module_id: "test".into(),
                collected_at_ms: time,
                topologies: vec![],
                samples: vec![
                    sample("sys.cpu.utilization", Value::GaugeValue(v)),
                    sample("sys.mem.used_pct", Value::GaugeValue(v)),
                    sample("net_if.tx_errors", Value::CounterDelta(7)),
                    sample(
                        "net_if.rx_bytes_rate",
                        Value::RateValue(RateValue {
                            value_per_sec: v,
                            delta: v as u64 * dt / 1000,
                            peak_per_sec: v,
                        }),
                    ),
                ],
                peer_windows: vec![LanPeerWindow {
                    scope: "lan".into(),
                    collected_at_ms: time,
                    duration_ms: dt,
                    rows: vec![LanPeerDelta {
                        upload: 20,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            };
            assert_eq!(window.add(&mut batch, time == 30000, 30000), 0);
            if time == 1000 {
                assert!(batch.samples.is_empty() && batch.peer_windows.is_empty());
                continue;
            }
            assert_eq!(batch.peer_windows[0].duration_ms, 30_000);
            assert_eq!(batch.peer_windows[0].rows[0].upload, 40);
            assert_eq!(batch.samples.len(), 4);
            for s in batch.samples {
                assert_eq!(s.covered_duration_ms, Some(30_000));
                let expected = match s.metric_id.as_str() {
                    "sys.cpu.utilization" => Value::GaugeValue(32.0),
                    "sys.mem.used_pct" => Value::GaugeValue(30.0),
                    "net_if.tx_errors" => Value::CounterDelta(14),
                    _ => Value::RateValue(RateValue {
                        value_per_sec: 32.,
                        delta: 960,
                        peak_per_sec: 90.,
                    }),
                };
                assert_eq!(s.value, Some(expected));
            }
        }
    }
}
