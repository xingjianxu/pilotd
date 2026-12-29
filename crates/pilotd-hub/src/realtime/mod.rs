pub mod leases;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, CpuCoreSample, CpuDetailSnapshot, DataQuality, FlowSnapshot, MetricSample,
    TopologySnapshot,
};
use prost::Message;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::ingest::aggregate::canonical_labels_json;

pub use leases::{ActiveMergedLease, LeaseConfig, LeaseDemand, LeaseManager};

pub const REALTIME_RETENTION_MS: i64 = 15 * 60 * 1000;
pub const DEFAULT_MAX_POINTS_PER_SERIES: usize = 900;
pub const DEFAULT_MAX_TOTAL_POINTS: usize = 200_000;
pub const DEFAULT_GLOBAL_MEMORY_BUDGET_BYTES: usize = 32 * 1024 * 1024;
const ESTIMATED_POINT_BYTES: usize = 128;
const MAX_CPU_DETAIL_SNAPSHOTS: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesKey {
    pub node_id: String,
    pub metric_id: String,
    pub labels_json: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RealtimePoint {
    #[serde(skip)]
    pub interval_ms: u32,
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

#[derive(Default)]
pub(crate) struct CpuDetailSeries {
    pub available: Vec<u32>,
    pub cpu: Option<u32>,
    pub samples: Vec<(i64, CpuCoreSample)>,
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
    FlowUpdated {
        node_id: String,
    },
    FlowCleared {
        node_id: String,
    },
    TopologyUpdated {
        node_id: String,
    },
    LeaseChanged {
        node_id: String,
    },
}

const MAX_TOPOLOGY_CHUNKS: u32 = 256;
const MAX_TOPOLOGY_BYTES_PER_NODE: usize = 4 * 1024 * 1024;

struct StoredTopology {
    session_id: Vec<u8>,
    snapshot: TopologySnapshot,
    bytes: usize,
}

struct PendingTopologyAssembly {
    session_id: Vec<u8>,
    last_update: Instant,
    snapshot_seq: u64,
    chunk_total: u32,
    chunks: BTreeMap<u32, TopologySnapshot>,
    total_bytes: usize,
}

struct RealtimeInner {
    max_points_per_series: usize,
    max_total_points: usize,
    memory_budget_bytes: usize,
    total_points: usize,
    series: HashMap<SeriesKey, VecDeque<RealtimePoint>>,
    displaced: HashMap<(SeriesKey, i64, u64), RealtimePoint>,
    flows: HashMap<String, (FlowSnapshot, usize)>,
    flow_bytes: usize,
    cpu_details: HashMap<String, VecDeque<(CpuDetailSnapshot, usize)>>,
    cpu_detail_bytes: usize,
    topologies: HashMap<String, StoredTopology>,
    topology_pending: HashMap<String, PendingTopologyAssembly>,
    topology_bytes: usize,
}

#[derive(Clone)]
pub struct RealtimeStore {
    inner: Arc<Mutex<RealtimeInner>>,
    events: broadcast::Sender<RealtimeEvent>,
    peak_memory_bytes: Arc<AtomicU64>,
    slow_client_disconnects: Arc<AtomicU64>,
    flow_snapshot_replacements: Arc<AtomicU64>,
}

impl Default for RealtimeStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_POINTS_PER_SERIES, DEFAULT_MAX_TOTAL_POINTS)
    }
}

impl RealtimeStore {
    pub fn new(max_points_per_series: usize, max_total_points: usize) -> Self {
        Self::with_budget(
            max_points_per_series,
            max_total_points,
            DEFAULT_GLOBAL_MEMORY_BUDGET_BYTES,
        )
    }

    pub fn with_budget(
        max_points_per_series: usize,
        max_total_points: usize,
        memory_budget_bytes: usize,
    ) -> Self {
        let (events, _) = broadcast::channel(512);
        Self {
            inner: Arc::new(Mutex::new(RealtimeInner {
                max_points_per_series: max_points_per_series.max(1),
                max_total_points: max_total_points.max(1),
                memory_budget_bytes: memory_budget_bytes.max(1024),
                total_points: 0,
                series: HashMap::new(),
                displaced: HashMap::new(),
                flows: HashMap::new(),
                flow_bytes: 0,
                cpu_details: HashMap::new(),
                cpu_detail_bytes: 0,
                topologies: HashMap::new(),
                topology_pending: HashMap::new(),
                topology_bytes: 0,
            })),
            events,
            peak_memory_bytes: Arc::new(AtomicU64::new(0)),
            slow_client_disconnects: Arc::new(AtomicU64::new(0)),
            flow_snapshot_replacements: Arc::new(AtomicU64::new(0)),
        }
    }

    fn record_peak(&self, bytes: usize) {
        let v = bytes as u64;
        self.peak_memory_bytes.fetch_max(v, Ordering::Relaxed);
    }

    pub fn estimated_memory_bytes(&self) -> usize {
        self.inner.lock().map(|g| g.estimated_bytes()).unwrap_or(0)
    }

    pub fn peak_memory_bytes(&self) -> u64 {
        self.peak_memory_bytes.load(Ordering::Relaxed)
    }

    pub fn memory_budget_bytes(&self) -> usize {
        self.inner
            .lock()
            .map(|g| g.memory_budget_bytes)
            .unwrap_or(DEFAULT_GLOBAL_MEMORY_BUDGET_BYTES)
    }

    pub fn slow_client_disconnects(&self) -> u64 {
        self.slow_client_disconnects.load(Ordering::Relaxed)
    }

    pub fn record_slow_client_disconnect(&self) {
        self.slow_client_disconnects.fetch_add(1, Ordering::Relaxed);
    }

    pub fn flow_snapshot_replacements(&self) -> u64 {
        self.flow_snapshot_replacements.load(Ordering::Relaxed)
    }

    pub fn record_flow_snapshot_replacement(&self) {
        self.flow_snapshot_replacements
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn is_over_budget(&self) -> bool {
        self.inner
            .lock()
            .is_ok_and(|mut store| !store.fits_after_replacement(0, 0))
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

    pub fn stage_samples_locked(
        &self,
        node_id: &str,
        samples: &[MetricSample],
        commit_id: u64,
        now_ms: i64,
    ) -> Option<RealtimeEvent> {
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
                let pt = sample_to_point(s, commit_id, commit_id != 0);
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
            if inserted_any {
                self.record_peak(guard.estimated_bytes());
            }
        }

        inserted_any.then(|| RealtimeEvent::SamplesUpdated {
            node_id: node_id.to_string(),
            collected_at_ms: latest_ts,
            provisional: commit_id != 0,
        })
    }

    pub fn publish_event(&self, event: RealtimeEvent) {
        let _ = self.events.send(event);
    }

    pub fn stage_samples(
        &self,
        node_id: &str,
        samples: &[MetricSample],
        commit_id: u64,
        now_ms: i64,
    ) {
        if let Some(ev) = self.stage_samples_locked(node_id, samples, commit_id, now_ms) {
            self.publish_event(ev);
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
            guard
                .displaced
                .retain(|(_, _, cid), _| !commit_ids.contains(cid));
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
            let mut to_restore = Vec::new();
            for (k, ring) in guard.series.iter_mut() {
                let mut i = 0;
                while i < ring.len() {
                    if ring[i].provisional && commit_ids.contains(&ring[i].commit_id) {
                        let pt = ring.remove(i).unwrap();
                        to_restore.push((k.clone(), pt.collected_at_ms, pt.commit_id));
                        removed += 1;
                    } else {
                        i += 1;
                    }
                }
            }
            guard.total_points = guard.total_points.saturating_sub(removed);
            for (k, ts, cid) in to_restore {
                if let Some(prev) = guard.displaced.remove(&(k.clone(), ts, cid)) {
                    let ring = guard.series.entry(k).or_default();
                    let insert_idx = ring
                        .iter()
                        .position(|p| p.collected_at_ms > prev.collected_at_ms)
                        .unwrap_or(ring.len());
                    ring.insert(insert_idx, prev);
                    guard.total_points = guard.total_points.saturating_add(1);
                }
            }
            guard
                .displaced
                .retain(|(_, _, cid), _| !commit_ids.contains(cid));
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
    pub fn update_flow_snapshot(&self, node_id: &str, snap: FlowSnapshot) -> bool {
        let snap_bytes = snap.encoded_len();
        let replaced = {
            let Ok(mut guard) = self.inner.lock() else {
                return false;
            };
            let prev_bytes = guard.flows.get(node_id).map(|(_, b)| *b).unwrap_or(0);
            if !guard.fits_after_replacement(prev_bytes, snap_bytes) {
                return false;
            }
            let was_replaced = guard
                .flows
                .insert(node_id.to_string(), (snap, snap_bytes))
                .is_some();
            guard.flow_bytes = guard
                .flow_bytes
                .saturating_sub(prev_bytes)
                .saturating_add(snap_bytes);
            self.record_peak(guard.estimated_bytes());
            was_replaced
        };
        if replaced {
            self.record_flow_snapshot_replacement();
        }
        self.publish_event(RealtimeEvent::FlowUpdated {
            node_id: node_id.to_string(),
        });
        true
    }

    pub fn latest_flow_snapshot(&self, node_id: &str) -> Option<FlowSnapshot> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.flows.get(node_id).map(|(s, _)| s.clone()))
    }

    pub fn clear_flow_snapshot(&self, node_id: &str) {
        let removed = if let Ok(mut guard) = self.inner.lock() {
            if let Some((_, b)) = guard.flows.remove(node_id) {
                guard.flow_bytes = guard.flow_bytes.saturating_sub(b);
                true
            } else {
                false
            }
        } else {
            false
        };
        if removed {
            self.publish_event(RealtimeEvent::FlowCleared {
                node_id: node_id.to_string(),
            });
        }
    }

    pub(super) fn store_cpu_detail(
        &self,
        node_id: &str,
        snapshot: CpuDetailSnapshot,
        now_ms: i64,
    ) -> bool {
        let mut store = self.inner.lock().expect("realtime store");
        let cutoff = now_ms.saturating_sub(REALTIME_RETENTION_MS);
        if store
            .cpu_details
            .get(node_id)
            .and_then(|ring| ring.back())
            .is_some_and(|(latest, _)| latest.collected_at_ms >= snapshot.collected_at_ms)
        {
            return false;
        }
        let bytes = snapshot.cores.capacity() * std::mem::size_of::<CpuCoreSample>()
            + snapshot.lease_id.capacity()
            + 2 * std::mem::size_of::<(CpuDetailSnapshot, usize)>()
            + node_id.len();
        store.prune_cpu_details(cutoff);
        if store.estimated_bytes().saturating_add(bytes) > store.memory_budget_bytes {
            store.prune_expired(cutoff);
        }
        while store.estimated_bytes().saturating_add(bytes) > store.memory_budget_bytes
            || store
                .cpu_details
                .get(node_id)
                .is_some_and(|ring| ring.len() >= MAX_CPU_DETAIL_SNAPSHOTS)
        {
            let Some((_, freed)) = store
                .cpu_details
                .get_mut(node_id)
                .and_then(VecDeque::pop_front)
            else {
                store.cpu_details.remove(node_id);
                return false;
            };
            store.cpu_detail_bytes -= freed;
        }
        store
            .cpu_details
            .entry(node_id.to_owned())
            .or_default()
            .push_back((snapshot, bytes));
        store.cpu_detail_bytes += bytes;
        self.record_peak(store.estimated_bytes());
        true
    }

    pub(super) fn clear_cpu_detail(&self, node_id: &str) {
        let mut store = self.inner.lock().expect("realtime store");
        if let Some(ring) = store.cpu_details.remove(node_id) {
            store.cpu_detail_bytes -= ring.into_iter().map(|(_, bytes)| bytes).sum::<usize>();
        }
    }

    pub(super) fn cpu_detail_series(
        &self,
        node_id: &str,
        requested: Option<u32>,
        oldest_snapshot_ms: i64,
    ) -> CpuDetailSeries {
        let store = self.inner.lock().expect("realtime store");
        let Some(ring) = store.cpu_details.get(node_id) else {
            return CpuDetailSeries::default();
        };
        let Some((latest, _)) = ring
            .back()
            .filter(|(frame, _)| frame.collected_at_ms >= oldest_snapshot_ms)
        else {
            return CpuDetailSeries::default();
        };
        let available: Vec<_> = latest.cores.iter().map(|core| core.cpu).collect();
        let cpu = requested
            .filter(|cpu| available.binary_search(cpu).is_ok())
            .or_else(|| available.first().copied());
        let mut samples = cpu
            .map(|cpu| {
                ring.iter()
                    .rev()
                    .map_while(|(snapshot, _)| {
                        let index = snapshot.cores.binary_search_by_key(&cpu, |c| c.cpu).ok()?;
                        Some((snapshot.collected_at_ms, snapshot.cores[index]))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        samples.reverse();
        CpuDetailSeries {
            available,
            cpu,
            samples,
        }
    }

    pub fn ingest_topology_chunk(&self, node_id: &str, snap: TopologySnapshot) -> bool {
        self.ingest_topology_chunk_for_session(node_id, &[], snap)
    }

    pub(crate) fn ingest_topology_chunk_for_session(
        &self,
        node_id: &str,
        session_id: &[u8],
        mut snap: TopologySnapshot,
    ) -> bool {
        if snap.chunk_total > MAX_TOPOLOGY_CHUNKS {
            return false;
        }
        if snap.chunk_total > 0 && snap.chunk_index >= snap.chunk_total {
            return false;
        }
        let chunk_bytes = snap.encoded_len();
        if chunk_bytes > MAX_TOPOLOGY_BYTES_PER_NODE {
            return false;
        }

        let Ok(mut store) = self.inner.lock() else {
            return false;
        };
        // Snapshot numbers restart with an Agent process, but survive reconnects.
        if store.topologies.get(node_id).is_some_and(|old| {
            old.session_id == session_id && old.snapshot.snapshot_seq > snap.snapshot_seq
        }) || store
            .topology_pending
            .get(node_id)
            .is_some_and(|old| old.session_id == session_id && old.snapshot_seq > snap.snapshot_seq)
        {
            return false;
        }

        // Debit the old assembly once. Only a matching set of fragments can
        // continue, and incomplete snapshots share the global memory budget.
        let previous = store.topology_pending.remove(node_id);
        if let Some(old) = &previous {
            store.topology_bytes -= old.total_bytes;
        }
        let (snapshot, bytes) = if snap.chunk_total <= 1 {
            snap.chunk_index = 0;
            snap.chunk_total = 1;
            let bytes = snap.encoded_len();
            (snap, bytes)
        } else {
            let mut pending = previous
                .filter(|old| {
                    old.session_id == session_id
                        && old.snapshot_seq == snap.snapshot_seq
                        && old.chunk_total == snap.chunk_total
                })
                .unwrap_or_else(|| PendingTopologyAssembly {
                    session_id: session_id.to_vec(),
                    last_update: Instant::now(),
                    snapshot_seq: snap.snapshot_seq,
                    chunk_total: snap.chunk_total,
                    chunks: BTreeMap::new(),
                    total_bytes: 0,
                });
            if let Some(replaced) = pending.chunks.insert(snap.chunk_index, snap) {
                pending.total_bytes -= replaced.encoded_len();
            }
            pending.total_bytes += chunk_bytes;
            if pending.total_bytes > MAX_TOPOLOGY_BYTES_PER_NODE {
                return false;
            }
            if pending.chunks.len() < pending.chunk_total as usize {
                if !store.fits_after_replacement(0, pending.total_bytes) {
                    // Under pressure a large previous snapshot must not prevent
                    // its own replacement forever. Only evict it if that helps.
                    let Some(old) = store.topologies.get(node_id) else {
                        return false;
                    };
                    let bytes = old.bytes;
                    if !store.fits_after_replacement(bytes, pending.total_bytes) {
                        return false;
                    }
                    store.topologies.remove(node_id);
                    store.topology_bytes -= bytes;
                }
                pending.last_update = Instant::now();
                store.topology_bytes += pending.total_bytes;
                store.topology_pending.insert(node_id.to_owned(), pending);
                self.record_peak(store.estimated_bytes());
                return false;
            }
            merge_topology_chunks(pending.chunks)
        };

        let prev_bytes = store.topologies.get(node_id).map_or(0, |old| old.bytes);
        if !store.fits_after_replacement(prev_bytes, bytes) {
            return false;
        }
        store.topologies.insert(
            node_id.to_owned(),
            StoredTopology {
                session_id: session_id.to_vec(),
                snapshot,
                bytes,
            },
        );
        store.topology_bytes = store.topology_bytes - prev_bytes + bytes;
        self.record_peak(store.estimated_bytes());
        drop(store);
        self.publish_event(RealtimeEvent::TopologyUpdated {
            node_id: node_id.to_owned(),
        });
        true
    }

    pub fn latest_topology(&self, node_id: &str) -> Option<TopologySnapshot> {
        self.inner.lock().ok().and_then(|g| {
            g.topologies
                .get(node_id)
                .map(|stored| stored.snapshot.clone())
        })
    }
}

fn merge_topology_chunks(chunks: BTreeMap<u32, TopologySnapshot>) -> (TopologySnapshot, usize) {
    let mut merged = TopologySnapshot::default();
    let mut first = true;
    let mut reasons = Vec::new();
    let mut partial = false;
    for chunk in chunks.into_values() {
        if first {
            merged.collected_at_ms = chunk.collected_at_ms;
            merged.iface = chunk.iface;
            merged.snapshot_seq = chunk.snapshot_seq;
            merged.coverage = chunk.coverage;
            first = false;
        } else {
            merged.collected_at_ms = merged.collected_at_ms.max(chunk.collected_at_ms);
        }
        if chunk.coverage == CoverageState::Partial as i32
            || chunk.coverage == CoverageState::Unavailable as i32
        {
            partial = true;
        }
        if !chunk.degraded_reason.is_empty() && !reasons.contains(&chunk.degraded_reason) {
            reasons.push(chunk.degraded_reason);
        }
        merged.interfaces.extend(chunk.interfaces);
        merged.routes.extend(chunk.routes);
        merged.neighbors.extend(chunk.neighbors);
        merged.wg_peers.extend(chunk.wg_peers);
    }
    merged.chunk_index = 0;
    merged.chunk_total = 1;
    if partial {
        merged.coverage = CoverageState::Partial as i32;
    } else if merged.coverage == CoverageState::Unspecified as i32 {
        merged.coverage = CoverageState::Full as i32;
    }
    merged.degraded_reason = reasons.join("; ");
    let bytes = merged.encoded_len();
    (merged, bytes)
}

impl RealtimeInner {
    fn estimated_bytes(&self) -> usize {
        self.total_points
            .saturating_add(self.displaced.len())
            .saturating_mul(ESTIMATED_POINT_BYTES)
            .saturating_add(self.flow_bytes)
            .saturating_add(self.cpu_detail_bytes)
            .saturating_add(self.topology_bytes)
    }

    fn fits_after_replacement(&mut self, old: usize, new: usize) -> bool {
        let fits = |store: &Self| {
            store
                .estimated_bytes()
                .saturating_sub(old)
                .saturating_add(new)
                <= store.memory_budget_bytes
        };
        if fits(self) {
            return true;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let cutoff = now_ms.saturating_sub(REALTIME_RETENTION_MS);
        self.prune_expired(cutoff);
        self.prune_cpu_details(cutoff);
        fits(self)
    }

    fn prune_cpu_details(&mut self, cutoff_ms: i64) {
        let mut freed = 0;
        self.cpu_details.retain(|_, ring| {
            while ring
                .front()
                .is_some_and(|(snapshot, _)| snapshot.collected_at_ms < cutoff_ms)
            {
                if let Some((_, bytes)) = ring.pop_front() {
                    freed += bytes;
                }
            }
            !ring.is_empty()
        });
        self.cpu_detail_bytes -= freed;
    }

    fn prune_expired(&mut self, cutoff_ms: i64) {
        let mut removed = 0usize;
        for ring in self.series.values_mut() {
            while ring
                .front()
                .map(|p| p.collected_at_ms < cutoff_ms)
                .unwrap_or(false)
            {
                ring.pop_front();
                removed += 1;
            }
        }
        self.total_points = self.total_points.saturating_sub(removed);
        self.series.retain(|_, r| !r.is_empty());

        // Incomplete snapshots can outlive their sender. Use the Hub's clock
        // so a disconnected node cannot pin the budget with a future timestamp.
        let retention = Duration::from_millis(REALTIME_RETENTION_MS as u64);
        self.topology_pending.retain(|_, pending| {
            if pending.last_update.elapsed() < retention {
                return true;
            }
            self.topology_bytes -= pending.total_bytes;
            false
        });
    }

    fn insert_point(&mut self, key: SeriesKey, pt: RealtimePoint, cutoff_ms: i64) -> bool {
        let max_per_series = self.max_points_per_series;
        let max_total = self.max_total_points;

        let ring = self.series.entry(key.clone()).or_default();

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
            // The regular aggregate and the last live reading may share a timestamp.
            // The graph must keep the short reading in either arrival order.
            if ring[pos].commit_id == 0 && pt.provisional {
                return false;
            }
            if !ring[pos].provisional && pt.provisional {
                let prev = ring[pos].clone();
                self.displaced
                    .insert((key, pt.collected_at_ms, pt.commit_id), prev);
            }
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
        // Replacements and local ring eviction do not require a global eviction.
        if self.total_points > max_total {
            self.evict_one_oldest();
        }
        true
    }

    fn evict_one_oldest(&mut self) {
        let oldest_key = self
            .series
            .iter()
            .filter_map(|(k, r)| r.front().map(|p| (k, p.collected_at_ms)))
            .min_by_key(|(_, ts)| *ts)
            .map(|(k, _)| k.clone());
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
        interval_ms: sample
            .covered_duration_ms
            .unwrap_or_default()
            .min(u32::MAX as u64) as u32,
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

#[test]
fn idle_topology_fragments_release_memory_under_pressure() {
    let store = RealtimeStore::with_budget(10, 20, 1024);
    let snapshot = TopologySnapshot {
        collected_at_ms: i64::MAX,
        chunk_total: 2,
        degraded_reason: "x".repeat(700),
        ..Default::default()
    };
    assert!(!store.ingest_topology_chunk("offline", snapshot.clone()));
    let mut inner = store.inner.lock().unwrap();
    inner
        .topology_pending
        .get_mut("offline")
        .unwrap()
        .last_update -= Duration::from_millis(REALTIME_RETENTION_MS as u64);
    drop(inner);
    let complete = TopologySnapshot {
        chunk_total: 1,
        ..snapshot
    };
    let bytes = complete.encoded_len();
    assert!(store.ingest_topology_chunk("active", complete));
    assert_eq!(store.estimated_memory_bytes(), bytes);
}
