use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    BufferStats, LanPeerWindow, MetricBatch, MetricBatchFrame, MetricSample, SequenceGap,
    TelemetryFrame, TopologySnapshot,
};
use prost::Message;
use tracing::warn;

use crate::config::TransportBufferConfig;

pub const BATCH_ENVELOPE_OVERHEAD: usize = 36;
const BACKFILL_SAMPLE_AGE_MS: i64 = 5_000;
const BACKFILL_QUEUE_AGE: Duration = Duration::from_secs(2);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGap {
    pub first_seq: u64,
    pub last_seq: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EvictOutcome {
    pub assigned_seq: Option<u64>,
    pub evicted_count: u64,
    pub evicted_in_flight: bool,
    pub dropped_oversize: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandshakeReconcile {
    pub regression_detected: bool,
    pub alert: Option<String>,
}

pub struct BatchAggregator {
    flush_window: Duration,
    max_samples_per_batch: usize,
    max_batch_bytes: usize,
    staged_samples: Vec<MetricSample>,
    staged_topologies: Vec<TopologySnapshot>,
    staged_bytes: usize,
    first_item_at: Option<tokio::time::Instant>,
    dropped_oversize_samples: u64,
}

impl BatchAggregator {
    pub fn new(cfg: &TransportBufferConfig) -> Self {
        Self {
            flush_window: Duration::from_millis(cfg.flush_window_ms.max(10)),
            max_samples_per_batch: cfg.max_samples_per_batch.max(1),
            max_batch_bytes: cfg.max_batch_bytes.max(128),
            staged_samples: Vec::new(),
            staged_topologies: Vec::new(),
            staged_bytes: BATCH_ENVELOPE_OVERHEAD,
            first_item_at: None,
            dropped_oversize_samples: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.staged_samples.is_empty() && self.staged_topologies.is_empty()
    }

    pub fn deadline(&self) -> Option<tokio::time::Instant> {
        self.first_item_at.map(|t| t + self.flush_window)
    }

    pub fn dropped_oversize_samples(&self) -> u64 {
        self.dropped_oversize_samples
    }

    pub fn take_dropped_oversize(&mut self) -> u64 {
        let v = self.dropped_oversize_samples;
        self.dropped_oversize_samples = 0;
        v
    }

    pub fn push_collected(
        &mut self,
        samples: Vec<MetricSample>,
        topologies: Vec<TopologySnapshot>,
        now: tokio::time::Instant,
    ) -> Vec<MetricBatch> {
        let mut ready = Vec::new();
        for s in samples {
            let s_bytes = s.encoded_len() + 4;
            if s_bytes + BATCH_ENVELOPE_OVERHEAD > self.max_batch_bytes {
                self.dropped_oversize_samples = self.dropped_oversize_samples.saturating_add(1);
                warn!(
                    metric_id = %s.metric_id,
                    encoded_bytes = s_bytes,
                    max_batch_bytes = self.max_batch_bytes,
                    "dropping indivisible oversize sample before seq assignment"
                );
                continue;
            }
            if !self.is_empty()
                && (self.staged_samples.len() >= self.max_samples_per_batch
                    || self.staged_bytes.saturating_add(s_bytes) > self.max_batch_bytes)
            {
                if let Some(batch) = self.seal_batch() {
                    ready.push(batch);
                }
            }
            if self.first_item_at.is_none() {
                self.first_item_at = Some(now);
            }
            self.staged_bytes = self.staged_bytes.saturating_add(s_bytes);
            self.staged_samples.push(s);
            if self.staged_samples.len() >= self.max_samples_per_batch {
                if let Some(batch) = self.seal_batch() {
                    ready.push(batch);
                }
            }
        }

        for topo in topologies {
            let chunks = split_topology_snapshot(
                topo,
                self.max_batch_bytes.saturating_sub(BATCH_ENVELOPE_OVERHEAD),
                &mut self.dropped_oversize_samples,
            );
            for chunk in chunks {
                let c_bytes = chunk.encoded_len() + 4;
                if !self.is_empty()
                    && self.staged_bytes.saturating_add(c_bytes) > self.max_batch_bytes
                {
                    if let Some(batch) = self.seal_batch() {
                        ready.push(batch);
                    }
                }
                if self.first_item_at.is_none() {
                    self.first_item_at = Some(now);
                }
                self.staged_bytes = self.staged_bytes.saturating_add(c_bytes);
                self.staged_topologies.push(chunk);
            }
        }

        ready
    }

    // Split only between complete IP pairs. Keep coverage metadata on every part so
    // a gap in the sequence can be distinguished from an observed idle interval.
    pub fn push_peers(&mut self, windows: Vec<LanPeerWindow>) -> Vec<MetricBatch> {
        if windows.is_empty() {
            return vec![];
        }
        let mut ready: Vec<_> = self.seal_batch().into_iter().collect();
        for mut window in windows {
            let rows = std::mem::take(&mut window.rows);
            let mut chunks = Vec::new();
            let header = window.encoded_len() + BATCH_ENVELOPE_OVERHEAD + 24;
            let mut len = header;
            let mut chunk = Vec::new();
            for row in rows {
                let size = row.encoded_len() + 6;
                if header + size > self.max_batch_bytes {
                    window.partial = true;
                    self.dropped_oversize_samples += 1;
                    continue;
                }
                if len + size > self.max_batch_bytes {
                    chunks.push(std::mem::take(&mut chunk));
                    len = header;
                }
                chunk.push(row);
                len += size;
            }
            chunks.push(chunk);
            let parts = chunks.len() as u32;
            for (part, rows) in chunks.into_iter().enumerate() {
                ready.push(MetricBatch {
                    history_only: false,
                    created_at_ms: now_ms(),
                    peer_windows: vec![LanPeerWindow {
                        part: part as u32,
                        parts,
                        rows,
                        ..window.clone()
                    }],
                    ..Default::default()
                });
            }
        }
        ready
    }

    pub fn flush_if_due(&mut self, now: tokio::time::Instant) -> Option<MetricBatch> {
        if let Some(dl) = self.deadline() {
            if now >= dl {
                return self.seal_batch();
            }
        }
        None
    }

    pub fn flush_now(&mut self) -> Option<MetricBatch> {
        self.seal_batch()
    }

    fn seal_batch(&mut self) -> Option<MetricBatch> {
        if self.is_empty() {
            self.first_item_at = None;
            self.staged_bytes = BATCH_ENVELOPE_OVERHEAD;
            return None;
        }
        let batch = MetricBatch {
            history_only: false,
            peer_windows: Vec::new(),
            created_at_ms: now_ms(),
            samples: std::mem::take(&mut self.staged_samples),
            topologies: std::mem::take(&mut self.staged_topologies),
        };
        self.staged_bytes = BATCH_ENVELOPE_OVERHEAD;
        self.first_item_at = None;
        Some(batch)
    }
}

pub fn split_topology_snapshot(
    mut topo: TopologySnapshot,
    max_payload_bytes: usize,
    dropped_oversize: &mut u64,
) -> Vec<TopologySnapshot> {
    if topo.encoded_len() + 4 <= max_payload_bytes {
        if topo.chunk_total == 0 {
            topo.chunk_index = 0;
            topo.chunk_total = 1;
        }
        return vec![topo];
    }

    let make_empty = |t: &TopologySnapshot| TopologySnapshot {
        collected_at_ms: t.collected_at_ms,
        iface: t.iface.clone(),
        routes: Vec::new(),
        neighbors: Vec::new(),
        wg_peers: Vec::new(),
        interfaces: Vec::new(),
        chunk_index: 0,
        chunk_total: 0,
        snapshot_seq: t.snapshot_seq,
        coverage: t.coverage,
        degraded_reason: t.degraded_reason.clone(),
    };

    let base_overhead = make_empty(&topo).encoded_len() + 24;
    let mut out = Vec::new();
    let mut cur = make_empty(&topo);
    let mut cur_bytes = base_overhead;

    let flush =
        |out: &mut Vec<TopologySnapshot>, cur: &mut TopologySnapshot, cur_bytes: &mut usize| {
            if !cur.interfaces.is_empty()
                || !cur.routes.is_empty()
                || !cur.neighbors.is_empty()
                || !cur.wg_peers.is_empty()
            {
                let mut next = make_empty(cur);
                std::mem::swap(cur, &mut next);
                out.push(next);
                *cur_bytes = base_overhead;
            }
        };

    for iface in topo.interfaces {
        let len = iface.encoded_len() + 4;
        if base_overhead + len > max_payload_bytes {
            *dropped_oversize = dropped_oversize.saturating_add(1);
            continue;
        }
        if cur_bytes + len > max_payload_bytes {
            flush(&mut out, &mut cur, &mut cur_bytes);
        }
        cur_bytes += len;
        cur.interfaces.push(iface);
    }

    for r in topo.routes {
        let len = r.encoded_len() + 4;
        if base_overhead + len > max_payload_bytes {
            *dropped_oversize = dropped_oversize.saturating_add(1);
            continue;
        }
        if cur_bytes + len > max_payload_bytes {
            flush(&mut out, &mut cur, &mut cur_bytes);
        }
        cur_bytes += len;
        cur.routes.push(r);
    }

    for n in topo.neighbors {
        let len = n.encoded_len() + 4;
        if base_overhead + len > max_payload_bytes {
            *dropped_oversize = dropped_oversize.saturating_add(1);
            continue;
        }
        if cur_bytes + len > max_payload_bytes {
            flush(&mut out, &mut cur, &mut cur_bytes);
        }
        cur_bytes += len;
        cur.neighbors.push(n);
    }

    for p in topo.wg_peers {
        let len = p.encoded_len() + 4;
        if base_overhead + len > max_payload_bytes {
            *dropped_oversize = dropped_oversize.saturating_add(1);
            continue;
        }
        if cur_bytes + len > max_payload_bytes {
            flush(&mut out, &mut cur, &mut cur_bytes);
        }
        cur_bytes += len;
        cur.wg_peers.push(p);
    }

    flush(&mut out, &mut cur, &mut cur_bytes);
    let total = out.len() as u32;
    for (idx, chunk) in out.iter_mut().enumerate() {
        chunk.chunk_index = idx as u32;
        chunk.chunk_total = total;
    }
    out
}

struct QueuedBatch {
    seq: u64,
    created_at: Instant,
    oldest_sample_at_ms: Option<i64>,
    encoded_bytes: usize,
    encoded_batch: Vec<u8>,
}

pub struct TelemetryRingBuffer {
    ring_buffer_bytes: usize,
    max_buffered_batches: usize,
    next_seq: u64,
    acked_seq: u64,
    max_observed_acked_seq: u64,
    last_sent_seq: u64,
    queue: VecDeque<QueuedBatch>,
    queued_bytes: usize,
    evicted_batches: u64,
    dropped_oversize_samples: u64,
    hub_regression_events: u64,
    pending_gap: Option<PendingGap>,
}

impl TelemetryRingBuffer {
    pub fn new(ring_buffer_bytes: usize, max_buffered_batches: usize) -> Self {
        Self {
            ring_buffer_bytes: ring_buffer_bytes.max(128),
            max_buffered_batches: max_buffered_batches.max(1),
            next_seq: 1,
            acked_seq: 0,
            max_observed_acked_seq: 0,
            last_sent_seq: 0,
            queue: VecDeque::new(),
            queued_bytes: 0,
            evicted_batches: 0,
            dropped_oversize_samples: 0,
            hub_regression_events: 0,
            pending_gap: None,
        }
    }

    pub fn from_config(cfg: &TransportBufferConfig) -> Self {
        Self::new(cfg.ring_buffer_bytes, cfg.max_buffered_batches)
    }

    pub fn add_dropped_oversize(&mut self, count: u64) {
        self.dropped_oversize_samples = self.dropped_oversize_samples.saturating_add(count);
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn last_assigned_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    pub fn acked_seq(&self) -> u64 {
        self.acked_seq
    }

    pub fn last_sent_seq(&self) -> u64 {
        self.last_sent_seq
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub fn local_first_seq(&self) -> u64 {
        self.queue.front().map(|b| b.seq).unwrap_or(0)
    }

    pub fn local_last_seq(&self) -> u64 {
        self.queue.back().map(|b| b.seq).unwrap_or(0)
    }

    pub fn pending_gap(&self) -> Option<&PendingGap> {
        self.pending_gap.as_ref()
    }

    pub fn evicted_batches(&self) -> u64 {
        self.evicted_batches
    }

    pub fn dropped_oversize_samples(&self) -> u64 {
        self.dropped_oversize_samples
    }

    pub fn hub_regression_events(&self) -> u64 {
        self.hub_regression_events
    }

    pub fn push_batch(&mut self, batch: MetricBatch) -> EvictOutcome {
        let encoded_batch = batch.encode_to_vec();
        let encoded_bytes = encoded_batch.len().saturating_add(BATCH_ENVELOPE_OVERHEAD);
        if encoded_bytes > self.ring_buffer_bytes && self.queue.is_empty() {
            self.dropped_oversize_samples = self.dropped_oversize_samples.saturating_add(1);
            warn!(
                encoded_bytes,
                ring_buffer_bytes = self.ring_buffer_bytes,
                "dropping batch larger than entire ring buffer before seq assignment"
            );
            return EvictOutcome {
                dropped_oversize: true,
                ..Default::default()
            };
        }

        let oldest_sample_at_ms = batch
            .samples
            .iter()
            .map(|s| s.collected_at_ms)
            .chain(batch.peer_windows.iter().map(|s| s.collected_at_ms))
            .min();
        let mut evicted_count = 0u64;
        let mut evicted_in_flight = false;

        while !self.queue.is_empty()
            && (self.queue.len() >= self.max_buffered_batches
                || self.queued_bytes.saturating_add(encoded_bytes) > self.ring_buffer_bytes)
        {
            if let Some(evicted) = self.queue.pop_front() {
                self.queued_bytes = self.queued_bytes.saturating_sub(evicted.encoded_bytes);
                self.evicted_batches = self.evicted_batches.saturating_add(1);
                evicted_count = evicted_count.saturating_add(1);
                if evicted.seq > self.acked_seq && evicted.seq <= self.last_sent_seq {
                    evicted_in_flight = true;
                }
                self.merge_gap(evicted.seq, evicted.seq, "buffer_eviction");
            }
        }

        if encoded_bytes > self.ring_buffer_bytes {
            self.dropped_oversize_samples = self.dropped_oversize_samples.saturating_add(1);
            return EvictOutcome {
                evicted_count,
                evicted_in_flight,
                dropped_oversize: true,
                assigned_seq: None,
            };
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.queued_bytes = self.queued_bytes.saturating_add(encoded_bytes);
        self.queue.push_back(QueuedBatch {
            seq,
            created_at: Instant::now(),
            oldest_sample_at_ms,
            encoded_bytes,
            encoded_batch,
        });

        EvictOutcome {
            assigned_seq: Some(seq),
            evicted_count,
            evicted_in_flight,
            dropped_oversize: false,
        }
    }

    fn merge_gap(&mut self, first: u64, last: u64, reason: &str) {
        if first == 0 || last < first {
            return;
        }
        self.pending_gap = Some(match self.pending_gap.take() {
            Some(mut g) => {
                g.first_seq = g.first_seq.min(first);
                g.last_seq = g.last_seq.max(last);
                if reason == "hub_progress_regression" {
                    g.reason = reason.to_string();
                }
                g
            }
            None => PendingGap {
                first_seq: first,
                last_seq: last,
                reason: reason.to_string(),
            },
        });
    }

    fn trim_queue_and_gap(&mut self, acked_seq: u64) {
        while self
            .queue
            .front()
            .map(|b| b.seq <= acked_seq)
            .unwrap_or(false)
        {
            if let Some(b) = self.queue.pop_front() {
                self.queued_bytes = self.queued_bytes.saturating_sub(b.encoded_bytes);
            }
        }
        if let Some(mut g) = self.pending_gap.take() {
            if acked_seq < g.last_seq {
                if acked_seq >= g.first_seq {
                    g.first_seq = acked_seq + 1;
                }
                self.pending_gap = Some(g);
            }
        }
    }

    pub fn reconcile_on_handshake(&mut self, hub_acked_seq: u64) -> HandshakeReconcile {
        let prev_max = self.max_observed_acked_seq;
        self.last_sent_seq = hub_acked_seq;

        if hub_acked_seq < prev_max {
            self.hub_regression_events = self.hub_regression_events.saturating_add(1);
            self.acked_seq = hub_acked_seq;
            let earliest_available = self.queue.front().map(|b| b.seq).unwrap_or(self.next_seq);
            let gap_start = hub_acked_seq.saturating_add(1);
            let mut msg = format!("hub acked_seq regressed from {prev_max} to {hub_acked_seq}");
            if earliest_available > gap_start {
                let gap_end = earliest_available.saturating_sub(1);
                self.merge_gap(gap_start, gap_end, "hub_progress_regression");
                msg = format!("{msg}; unrecoverable prefix {gap_start}..={gap_end} marked as gap");
            }
            warn!(
                prev_acked = prev_max,
                hub_acked = hub_acked_seq,
                alert = %msg,
                "hub progress regression detected"
            );
            return HandshakeReconcile {
                regression_detected: true,
                alert: Some(msg),
            };
        }

        self.acked_seq = hub_acked_seq;
        self.max_observed_acked_seq = self.max_observed_acked_seq.max(hub_acked_seq);
        self.trim_queue_and_gap(hub_acked_seq);

        if let Some(front) = self.queue.front() {
            let expected = hub_acked_seq.saturating_add(1);
            if front.seq > expected {
                self.merge_gap(expected, front.seq.saturating_sub(1), "buffer_eviction");
            }
        } else if self.next_seq > hub_acked_seq.saturating_add(1) {
            let expected = hub_acked_seq.saturating_add(1);
            let last = self.next_seq.saturating_sub(1);
            if let Some(ref g) = self.pending_gap {
                if g.last_seq >= expected {
                    self.merge_gap(expected, last, "buffer_eviction");
                }
            } else {
                self.merge_gap(expected, last, "buffer_eviction");
            }
        }

        HandshakeReconcile::default()
    }

    pub fn apply_ack(&mut self, acked_seq: u64) {
        if acked_seq <= self.acked_seq {
            return;
        }
        self.acked_seq = acked_seq;
        self.max_observed_acked_seq = self.max_observed_acked_seq.max(acked_seq);
        self.trim_queue_and_gap(acked_seq);
    }

    pub fn in_flight_usage(&self) -> (u32, u64) {
        let mut count = 0u32;
        let mut bytes = 0u64;
        for b in &self.queue {
            if b.seq > self.acked_seq && b.seq <= self.last_sent_seq {
                count = count.saturating_add(1);
                bytes = bytes.saturating_add(b.encoded_bytes as u64);
            }
        }
        (count, bytes)
    }

    pub fn next_gap_frame(
        &mut self,
        session_id: &[u8],
        sent_gap_up_to: &mut u64,
    ) -> Option<TelemetryFrame> {
        let gap = self.pending_gap.as_ref()?;
        if gap.last_seq <= *sent_gap_up_to {
            return None;
        }
        let first_seq = gap.first_seq.max(self.acked_seq.saturating_add(1));
        if first_seq > gap.last_seq {
            return None;
        }
        let frame = TelemetryFrame {
            session_id: session_id.to_vec(),
            body: Some(TelBody::Gap(SequenceGap {
                first_seq,
                last_seq: gap.last_seq,
                reason: gap.reason.clone(),
            })),
        };
        *sent_gap_up_to = gap.last_seq;
        self.last_sent_seq = self.last_sent_seq.max(gap.last_seq);
        Some(frame)
    }

    pub fn has_unsent_batch(&self) -> bool {
        self.queue.iter().any(|b| b.seq > self.last_sent_seq)
    }

    pub fn is_backfilling(&self, now_wall_ms: i64) -> bool {
        if self.queue.len() > 8 {
            return true;
        }
        if let Some(front) = self.queue.front() {
            if front.created_at.elapsed() >= BACKFILL_QUEUE_AGE {
                return true;
            }
            if let Some(ts) = front.oldest_sample_at_ms {
                if now_wall_ms.saturating_sub(ts) >= BACKFILL_SAMPLE_AGE_MS {
                    return true;
                }
            }
        }
        false
    }

    pub fn next_batch_frame(
        &mut self,
        session_id: &[u8],
        max_in_flight_batches: u32,
        max_in_flight_bytes: u64,
    ) -> Option<TelemetryFrame> {
        if let Some(ref gap) = self.pending_gap {
            if gap.last_seq > self.last_sent_seq {
                return None;
            }
        }
        let (in_flight_count, in_flight_bytes) = self.in_flight_usage();
        let max_batches = max_in_flight_batches.max(1);
        let max_bytes = max_in_flight_bytes
            .min(self.ring_buffer_bytes as u64)
            .max(1);
        if in_flight_count >= max_batches {
            return None;
        }

        let item = self.queue.iter().find(|b| b.seq > self.last_sent_seq)?;
        if in_flight_count > 0
            && in_flight_bytes.saturating_add(item.encoded_bytes as u64) > max_bytes
        {
            return None;
        }

        let batch = MetricBatch::decode(item.encoded_batch.as_slice()).ok()?;
        let seq = item.seq;
        self.last_sent_seq = seq;
        Some(TelemetryFrame {
            session_id: session_id.to_vec(),
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq,
                batch: Some(batch),
            })),
        })
    }

    pub fn stats(&self) -> BufferStats {
        let (in_flight_batches, _) = self.in_flight_usage();
        let oldest_batch_age_ms = self
            .queue
            .front()
            .map(|b| b.created_at.elapsed().as_millis() as u64)
            .unwrap_or(0);
        BufferStats {
            buffered_batches: self.queue.len() as u64,
            buffered_bytes: self.queued_bytes as u64,
            in_flight_batches: in_flight_batches as u64,
            oldest_batch_age_ms,
            evicted_batches: self.evicted_batches,
            dropped_oversize_samples: self.dropped_oversize_samples,
        }
    }
}

pub struct BackfillRateLimiter {
    rate_per_sec: f64,
    capacity: f64,
    tokens: f64,
    last_refill: Instant,
}

impl BackfillRateLimiter {
    pub fn new(max_batches_per_sec: u32) -> Self {
        let rate = max_batches_per_sec.max(1) as f64;
        let capacity = rate.clamp(1.0, 4.0);
        Self {
            rate_per_sec: rate,
            capacity,
            tokens: capacity,
            last_refill: Instant::now(),
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.rate_per_sec).min(self.capacity);
            self.last_refill = now;
        }
    }

    pub fn try_acquire(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    pub fn time_until_ready(&mut self, now: Instant) -> Duration {
        self.refill(now);
        if self.tokens >= 1.0 {
            Duration::ZERO
        } else {
            let needed = 1.0 - self.tokens;
            Duration::from_secs_f64((needed / self.rate_per_sec).max(0.001))
        }
    }
}
