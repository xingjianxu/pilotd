use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{DataQuality, FlowSnapshot, MetricSample};
use serde::Serialize;
use tokio::sync::broadcast;

use crate::ingest::aggregate::canonical_labels_json;

pub const REALTIME_RETENTION_MS: i64 = 15 * 60 * 1000;
pub const DEFAULT_MAX_POINTS_PER_SERIES: usize = 900;
pub const DEFAULT_MAX_TOTAL_POINTS: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesKey {
    pub node_id: String,
    pub metric_id: String,
    pub labels_json: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RealtimePoint {
    pub collected_at_ms: i64,
    pub value: Option<f64>,
    pub delta: Option<u64>,
    pub state_text: Option<String>,
    pub restart_count: Option<u64>,
    pub quality: i32,
    pub unit: i32,
    pub kind: i32,
    pub provisional: bool,
    pub commit_id: u64,
}

#[derive(Debug, Clone)]
pub enum RealtimeEvent {
    SamplesUpdated {
        node_id: String,
        collected_at_ms: i64,
        provisional: bool,
    },
    CommitFailed {
        node_id: String,
        reason: String,
    },
    NodeStatusChanged {
        node_id: String,
        online: bool,
    },
}

struct RealtimeInner {
    max_points_per_series: usize,
    max_total_points: usize,
    total_points: usize,
    series: HashMap<SeriesKey, VecDeque<RealtimePoint>>,
    flows: HashMap<String, FlowSnapshot>,
}

#[derive(Clone)]
pub struct RealtimeStore {
    inner: Arc<Mutex<RealtimeInner>>,
    events: broadcast::Sender<RealtimeEvent>,
}

impl Default for RealtimeStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_POINTS_PER_SERIES, DEFAULT_MAX_TOTAL_POINTS)
    }
}

impl RealtimeStore {
    pub fn new(max_points_per_series: usize, max_total_points: usize) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(Mutex::new(RealtimeInner {
                max_points_per_series: max_points_per_series.max(1),
                max_total_points: max_total_points.max(1),
                total_points: 0,
                series: HashMap::new(),
                flows: HashMap::new(),
            })),
            events,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<RealtimeEvent> {
        self.events.subscribe()
    }

    pub fn notify_node_status(&self, node_id: &str, online: bool) {
        let _ = self.events.send(RealtimeEvent::NodeStatusChanged {
            node_id: node_id.to_string(),
            online,
        });
    }

    /// Stages incoming validated samples into the bounded in-memory ring buffer.
    /// Deduplicates by `(SeriesKey, collected_at_ms)` and never allows older samples
    /// to overwrite a newer latest point.
    pub fn stage_samples(
        &self,
        node_id: &str,
        samples: &[MetricSample],
        commit_id: u64,
        now_ms: i64,
    ) {
        let cutoff = now_ms.saturating_sub(REALTIME_RETENTION_MS);
        let mut latest_ts = 0i64;
        let mut inserted_any = false;

        if let Ok(mut guard) = self.inner.lock() {
            for s in samples {
                let quality = DataQuality::try_from(s.quality).unwrap_or(DataQuality::Unspecified);
                if quality == DataQuality::ClockAnomaly {
                    continue;
                }
                if s.collected_at_ms < cutoff {
                    continue;
                }
                let pt = sample_to_point(s, commit_id, true);
                let key = SeriesKey {
                    node_id: node_id.to_string(),
                    metric_id: s.metric_id.clone(),
                    labels_json: canonical_labels_json(&s.labels),
                };
                if guard.insert_point(key, pt, cutoff) {
                    inserted_any = true;
                    latest_ts = latest_ts.max(s.collected_at_ms);
                }
            }
        }

        if inserted_any {
            let _ = self.events.send(RealtimeEvent::SamplesUpdated {
                node_id: node_id.to_string(),
                collected_at_ms: latest_ts,
                provisional: true,
            });
        }
    }

    pub fn mark_committed(&self, commit_ids: &[u64], affected_nodes: &[String]) {
        if commit_ids.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            for ring in guard.series.values_mut() {
                for pt in ring.iter_mut() {
                    if pt.provisional && commit_ids.contains(&pt.commit_id) {
                        pt.provisional = false;
                    }
                }
            }
        }
        for nid in affected_nodes {
            let _ = self.events.send(RealtimeEvent::SamplesUpdated {
                node_id: nid.clone(),
                collected_at_ms: 0,
                provisional: false,
            });
        }
    }

    pub fn rollback_staged(&self, commit_ids: &[u64], affected_nodes: &[String], reason: &str) {
        if commit_ids.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            let mut removed = 0usize;
            for ring in guard.series.values_mut() {
                let before = ring.len();
                ring.retain(|pt| !(pt.provisional && commit_ids.contains(&pt.commit_id)));
                removed += before.saturating_sub(ring.len());
            }
            guard.total_points = guard.total_points.saturating_sub(removed);
            guard.series.retain(|_, ring| !ring.is_empty());
        }
        for nid in affected_nodes {
            let _ = self.events.send(RealtimeEvent::CommitFailed {
                node_id: nid.clone(),
                reason: reason.to_string(),
            });
        }
    }

    pub fn latest_for_node(&self, node_id: &str) -> BTreeMap<(String, String), RealtimePoint> {
        let mut out = BTreeMap::new();
        if let Ok(guard) = self.inner.lock() {
            for (k, ring) in &guard.series {
                if k.node_id == node_id {
                    if let Some(last) = ring.back() {
                        out.insert((k.metric_id.clone(), k.labels_json.clone()), last.clone());
                    }
                }
            }
        }
        out
    }

    pub fn series_points(
        &self,
        node_id: &str,
        metric_id: &str,
        labels_json: &str,
    ) -> Vec<RealtimePoint> {
        let key = SeriesKey {
            node_id: node_id.to_string(),
            metric_id: metric_id.to_string(),
            labels_json: labels_json.to_string(),
        };
        if let Ok(guard) = self.inner.lock() {
            guard
                .series
                .get(&key)
                .map(|r| r.iter().cloned().collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    pub fn total_points(&self) -> usize {
        self.inner.lock().map(|g| g.total_points).unwrap_or(0)
    }

    /// Replaces the latest in-memory flow snapshot for a node (never persisted to SQLite).
    pub fn update_flow_snapshot(&self, node_id: &str, snap: FlowSnapshot) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.flows.insert(node_id.to_string(), snap);
        }
    }

    pub fn latest_flow_snapshot(&self, node_id: &str) -> Option<FlowSnapshot> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.flows.get(node_id).cloned())
    }

    pub fn clear_flow_snapshot(&self, node_id: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.flows.remove(node_id);
        }
    }
}

impl RealtimeInner {
    fn insert_point(&mut self, key: SeriesKey, pt: RealtimePoint, cutoff_ms: i64) -> bool {
        let max_per_series = self.max_points_per_series;
        let max_total = self.max_total_points;

        // Evict global oldest if at global cap.
        if self.total_points >= max_total {
            self.evict_one_oldest();
        }

        let ring = self.series.entry(key).or_default();

        // Prune expired prefix.
        while ring
            .front()
            .map(|p| p.collected_at_ms < cutoff_ms)
            .unwrap_or(false)
        {
            ring.pop_front();
            self.total_points = self.total_points.saturating_sub(1);
        }

        // Deduplicate by collected_at_ms; keep sorted ascending so `ring.back()` is always latest.
        if let Some(pos) = ring
            .iter()
            .position(|existing| existing.collected_at_ms == pt.collected_at_ms)
        {
            ring[pos] = pt;
            return true;
        }

        if ring
            .back()
            .map(|last| pt.collected_at_ms > last.collected_at_ms)
            .unwrap_or(true)
        {
            ring.push_back(pt);
        } else {
            // Late/out-of-order point: insert in chronological order without overwriting latest.
            let insert_idx = ring
                .iter()
                .position(|p| p.collected_at_ms > pt.collected_at_ms)
                .unwrap_or(ring.len());
            ring.insert(insert_idx, pt);
        }
        self.total_points = self.total_points.saturating_add(1);

        while ring.len() > max_per_series {
            ring.pop_front();
            self.total_points = self.total_points.saturating_sub(1);
        }
        true
    }

    fn evict_one_oldest(&mut self) {
        let oldest_key = self
            .series
            .iter()
            .filter_map(|(k, r)| r.front().map(|p| (k.clone(), p.collected_at_ms)))
            .min_by_key(|(_, ts)| *ts)
            .map(|(k, _)| k);
        if let Some(k) = oldest_key {
            if let Some(ring) = self.series.get_mut(&k) {
                if ring.pop_front().is_some() {
                    self.total_points = self.total_points.saturating_sub(1);
                }
                if ring.is_empty() {
                    self.series.remove(&k);
                }
            }
        }
    }
}

fn sample_to_point(sample: &MetricSample, commit_id: u64, provisional: bool) -> RealtimePoint {
    let mut value = None;
    let mut delta = None;
    let mut state_text = None;
    let mut restart_count = None;

    match sample.value.as_ref() {
        Some(Value::GaugeValue(v)) => value = Some(*v),
        Some(Value::TempMillicelsius(mc)) => value = Some(*mc as f64),
        Some(Value::CounterDelta(d)) => {
            delta = Some(*d);
            value = Some(*d as f64);
        }
        Some(Value::RateValue(r)) => {
            value = Some(r.value_per_sec);
            delta = Some(r.delta);
        }
        Some(Value::RatioValue(r)) => {
            value = r.loss_ppm.map(|p| p as f64);
        }
        Some(Value::StateValue(sv)) => {
            state_text = Some(sv.current_state.clone());
            restart_count = Some(sv.restart_count);
        }
        Some(Value::TrafficDelta(td)) => {
            delta = Some(td.bytes_delta);
            value = Some(td.bytes_delta as f64);
        }
        None => {}
    }

    RealtimePoint {
        collected_at_ms: sample.collected_at_ms,
        value,
        delta,
        state_text,
        restart_count,
        quality: sample.quality,
        unit: sample.unit,
        kind: sample.kind,
        provisional,
        commit_id,
    }
}
