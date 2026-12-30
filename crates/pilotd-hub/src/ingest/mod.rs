pub mod aggregate;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{DataQuality, MetricSample, TelemetryFrame, TopologySnapshot};
use pilotd_proto::validate::validate_telemetry_frame;
use prost::Message;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::config::{HistoryRetention, DAY_MS};
use crate::ingest::aggregate::{aggregate_sample_since, BucketDelta, BucketKey};
use crate::node::NodeRegistry;
use crate::realtime::RealtimeStore;
use crate::storage::domain_hourly::{
    aggregate_domain_sample, DomainHourlyDelta, DomainHourlyKey, DEFAULT_MAX_DOMAINS_PER_NODE_HOUR,
};
use crate::storage::lan_client_hourly::{
    aggregate_lan_client_sample, LanClientHourlyDelta, LanClientHourlyKey,
    DEFAULT_MAX_DIMENSIONS_PER_NODE_HOUR,
};
use crate::storage::observe::{StorageCapacityDto, StorageFileSampleDto, StorageObserver};
use crate::storage::rollup::{
    bucket_start_5m, run_retention_cleanup_with_policy, run_rollup_once, RetentionReport,
    RollupReport,
};
use crate::storage::{GapRecord, HubDb, SessionCommitUpdate, StorageError};

pub const DEFAULT_MAX_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Error, Clone)]
pub enum IngestError {
    #[error("invalid telemetry frame: {0}")]
    InvalidFrame(String),
    #[error("resync required: expected seq {expected}, got {got}")]
    ResyncRequired { expected: u64, got: u64 },
    #[error("connection superseded by newer handshake")]
    SessionSuperseded,
    #[error("pending write budget exceeded (pending_batches={pending_batches}, pending_bytes={pending_bytes})")]
    PendingBudgetExceeded {
        pending_batches: usize,
        pending_bytes: usize,
    },
    #[error("storage commit failed: {0}")]
    StorageFailed(String),
    #[error("ingest service shutting down")]
    ShuttingDown,
}

#[derive(Clone)]
pub struct IngestConfig {
    pub flush_interval_ms: u64,
    pub early_flush_batches: usize,
    pub early_flush_bytes: usize,
    pub max_pending_batches: usize,
    pub max_pending_bytes: usize,
    pub retention: HistoryRetention,
    pub max_future_skew_ms: i64,
    pub lan_client_max_dims_per_node_hour: usize,
    pub domain_max_dims_per_node_hour: usize,
    pub clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            flush_interval_ms: 5_000,
            early_flush_batches: 24,
            early_flush_bytes: 768 * 1024,
            max_pending_batches: 256,
            max_pending_bytes: 8 * 1024 * 1024,
            retention: HistoryRetention::DEFAULT,
            max_future_skew_ms: DEFAULT_MAX_FUTURE_SKEW_MS,
            lan_client_max_dims_per_node_hour: DEFAULT_MAX_DIMENSIONS_PER_NODE_HOUR,
            domain_max_dims_per_node_hour: DEFAULT_MAX_DOMAINS_PER_NODE_HOUR,
            clock: Arc::new(system_now_ms),
        }
    }
}

fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize)]
pub struct IngestHealthSnapshot {
    pub storage_ok: bool,
    pub pending_batches: usize,
    pub pending_bytes: usize,
    pub committed_batches: u64,
    pub committed_gaps: u64,
    pub duplicate_frames_skipped: u64,
    pub budget_rejections: u64,
    pub write_errors: u64,
    pub dropped_expired_samples: u64,
    pub dropped_anomaly_samples: u64,
    pub pending_recompute_buckets: u64,
    pub retention_deleted_rows: u64,
    pub last_write_error: Option<String>,
}

pub enum EnqueueOutcome {
    Realtime,
    AlreadyAcked(u64),
    PendingCommit(oneshot::Receiver<Result<u64, IngestError>>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SessionKey {
    node_id: String,
    session_id: Vec<u8>,
}

#[derive(Debug, Clone)]
struct SessionProgress {
    acked_seq: u64,
    staged_seq: u64,
}

enum PendingPayload {
    Batch {
        seq: u64,
        samples: Vec<MetricSample>,
        topologies: Vec<TopologySnapshot>,
        peers: Vec<Arc<pilotd_proto::v1::LanPeerWindow>>,
        history_only: bool,
    },
    Gap {
        first_seq: u64,
        last_seq: u64,
        reason: String,
    },
}

struct PendingItem {
    commit_id: u64,
    session: SessionKey,
    encoded_bytes: usize,
    enqueued_at: Instant,
    is_backfill: bool,
    payload: PendingPayload,
    waiters: Vec<oneshot::Sender<Result<u64, IngestError>>>,
}

impl PendingItem {
    fn covers_seq(&self, seq: u64) -> bool {
        match &self.payload {
            PendingPayload::Batch { seq: s, .. } => *s == seq,
            PendingPayload::Gap {
                first_seq,
                last_seq,
                ..
            } => seq >= *first_seq && seq <= *last_seq,
        }
    }

    fn end_seq(&self) -> u64 {
        match &self.payload {
            PendingPayload::Batch { seq, .. } => *seq,
            PendingPayload::Gap { last_seq, .. } => *last_seq,
        }
    }
}

struct InFlightItem {
    session: SessionKey,
    first_seq: u64,
    last_seq: u64,
    waiters: Vec<oneshot::Sender<Result<u64, IngestError>>>,
}

struct IngestState {
    next_commit_id: u64,
    active_conns: HashMap<String, String>,
    sessions: HashMap<SessionKey, SessionProgress>,
    pending: Vec<PendingItem>,
    in_flight: Vec<InFlightItem>,
    pending_bytes: usize,
    committed_batches: u64,
    committed_gaps: u64,
    duplicate_frames_skipped: u64,
    budget_rejections: u64,
    write_errors: u64,
    dropped_expired_samples: u64,
    dropped_anomaly_samples: u64,
    retention_deleted_rows: u64,
    last_write_error: Option<String>,
    shutting_down: bool,
}

#[derive(Clone)]
pub struct IngestService {
    db: HubDb,
    realtime: RealtimeStore,
    nodes: NodeRegistry,
    cfg: IngestConfig,
    storage_observer: StorageObserver,
    state: Arc<Mutex<IngestState>>,
    flush_lock: Arc<tokio::sync::Mutex<()>>,
    notify: Arc<Notify>,
    backfill_pending: Arc<Notify>,
    cancel: CancellationToken,
    _writer_task: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl IngestService {
    pub fn start(
        db: HubDb,
        realtime: RealtimeStore,
        nodes: NodeRegistry,
        cfg: IngestConfig,
    ) -> Self {
        let state = Arc::new(Mutex::new(IngestState {
            next_commit_id: 1,
            active_conns: HashMap::new(),
            sessions: HashMap::new(),
            pending: Vec::new(),
            in_flight: Vec::new(),
            pending_bytes: 0,
            committed_batches: 0,
            committed_gaps: 0,
            duplicate_frames_skipped: 0,
            budget_rejections: 0,
            write_errors: 0,
            dropped_expired_samples: 0,
            dropped_anomaly_samples: 0,
            retention_deleted_rows: 0,
            last_write_error: None,
            shutting_down: false,
        }));
        let flush_lock = Arc::new(tokio::sync::Mutex::new(()));
        let notify = Arc::new(Notify::new());
        let cancel = CancellationToken::new();
        let storage_observer = StorageObserver::new(&db, (cfg.clock)(), cfg.retention);

        let svc = Self {
            db,
            realtime,
            nodes,
            cfg,
            storage_observer,
            state,
            flush_lock,
            notify,
            backfill_pending: Arc::new(Notify::new()),
            cancel,
            _writer_task: Arc::new(Mutex::new(None)),
        };

        let bg = svc.clone();
        let handle = tokio::spawn(async move {
            tokio::join!(
                bg.writer_loop(),
                bg.storage_observer.run(
                    bg.db.clone(),
                    bg.cfg.clock.clone(),
                    bg.cfg.retention,
                    bg.cancel.clone(),
                ),
            );
        });
        if let Ok(mut guard) = svc._writer_task.lock() {
            *guard = Some(handle);
        }
        svc
    }

    pub fn session_acked_seq(&self, node_id: &str, session_id: &[u8]) -> Result<u64, StorageError> {
        let key = SessionKey {
            node_id: node_id.to_string(),
            session_id: session_id.to_vec(),
        };
        if let Ok(guard) = self.state.lock() {
            if let Some(p) = guard.sessions.get(&key) {
                return Ok(p.acked_seq);
            }
        }
        let persisted = self.db.load_session_acked_seq(node_id, session_id)?;
        if let Ok(mut guard) = self.state.lock() {
            guard.sessions.entry(key).or_insert(SessionProgress {
                acked_seq: persisted,
                staged_seq: persisted,
            });
        }
        Ok(persisted)
    }

    /// Atomically fences any previous active connection for `node_id`, waits for any in-flight
    /// SQLite commit to finish, settles (or rolls back on write error) pending items belonging to
    /// the prior connection, and then returns the persisted `acked_seq` for `session_id`.
    pub async fn takeover_node(
        &self,
        node_id: &str,
        new_conn_id: &str,
        session_id: &[u8],
    ) -> Result<u64, IngestError> {
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| IngestError::StorageFailed("ingest lock poisoned".into()))?;
            if guard.shutting_down {
                return Err(IngestError::ShuttingDown);
            }
            guard
                .active_conns
                .insert(node_id.to_string(), new_conn_id.to_string());
        }

        let _flush_guard = self.flush_lock.lock().await;
        let has_pending_for_node = self
            .state
            .lock()
            .map(|g| g.pending.iter().any(|item| item.session.node_id == node_id))
            .unwrap_or(false);
        if has_pending_for_node {
            // Settle or roll back old pending items before returning handshake progress.
            // Storage failure rolls back cleanly and is reflected in persisted `acked_seq`.
            let _ = self.flush_pending_once_locked().await;
        }

        self.session_acked_seq(node_id, session_id)
            .map_err(|e| IngestError::StorageFailed(e.to_string()))
    }

    pub fn enqueue_frame(
        &self,
        node_id: &str,
        frame: TelemetryFrame,
    ) -> Result<EnqueueOutcome, IngestError> {
        self.enqueue_frame_inner(node_id, None, frame)
    }

    pub fn enqueue_frame_for_conn(
        &self,
        node_id: &str,
        conn_id: &str,
        frame: TelemetryFrame,
    ) -> Result<EnqueueOutcome, IngestError> {
        self.enqueue_frame_inner(node_id, Some(conn_id), frame)
    }

    fn enqueue_frame_inner(
        &self,
        node_id: &str,
        conn_id: Option<&str>,
        frame: TelemetryFrame,
    ) -> Result<EnqueueOutcome, IngestError> {
        validate_telemetry_frame(&frame).map_err(|e| IngestError::InvalidFrame(e.to_string()))?;

        if let Some(TelBody::Realtime(mut batch)) = frame.body {
            // Connection fencing applies to both paths. Live frames must not
            // wait for SQLite or allocate any replay/ACK state.
            let guard = self
                .state
                .lock()
                .map_err(|_| IngestError::StorageFailed("ingest lock poisoned".into()))?;
            if guard.shutting_down {
                return Err(IngestError::ShuttingDown);
            }
            if let Some(cid) = conn_id {
                if guard
                    .active_conns
                    .get(node_id)
                    .is_none_or(|active| active != cid)
                {
                    return Err(IngestError::SessionSuperseded);
                }
            }
            let now = (self.cfg.clock)();
            batch.samples.retain(|s| {
                s.collected_at_ms <= now.saturating_add(self.cfg.max_future_skew_ms)
                    && !s.metric_id.starts_with("dae.")
                    && !s.labels.iter().any(|label| {
                        label.key == "cpu"
                            && pilotd_proto::is_per_core_cpu_metric(&s.metric_id, &label.value)
                    })
            });
            if !batch.peer_windows.is_empty() {
                let windows: Vec<_> = batch
                    .peer_windows
                    .into_iter()
                    .filter(|w| {
                        w.collected_at_ms <= now.saturating_add(self.cfg.max_future_skew_ms)
                            && crate::storage::peers::valid(w)
                    })
                    .map(|w| (node_id.to_owned(), Arc::new(w)))
                    .collect();
                if let Ok(mut peers) = self.db.peers.lock() {
                    peers.publish(&windows, now);
                }
            }
            // ID zero is reserved for samples that have no write transaction.
            let event = self
                .realtime
                .stage_samples_locked(node_id, &batch.samples, 0, now);
            drop(guard);
            if let Some(event) = event {
                self.realtime.publish_event(event);
            }
            return Ok(EnqueueOutcome::Realtime);
        }
        let encoded_bytes = frame.encoded_len();
        let session_key = SessionKey {
            node_id: node_id.to_string(),
            session_id: frame.session_id.clone(),
        };

        // Check in-memory session cache first so active frames never stall on the SQLite writer lock.
        let cached_acked = self
            .state
            .lock()
            .ok()
            .and_then(|g| g.sessions.get(&session_key).map(|p| p.acked_seq));
        let persisted_acked = match cached_acked {
            Some(seq) => seq,
            None => self
                .db
                .load_session_acked_seq(node_id, &frame.session_id)
                .map_err(|e| IngestError::StorageFailed(e.to_string()))?,
        };

        let now = (self.cfg.clock)();
        let mut rt_event = None;
        let should_notify;
        let outcome;

        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| IngestError::StorageFailed("ingest lock poisoned".into()))?;
            if guard.shutting_down {
                return Err(IngestError::ShuttingDown);
            }
            if let Some(cid) = conn_id {
                if let Some(active) = guard.active_conns.get(node_id) {
                    if active != cid {
                        return Err(IngestError::SessionSuperseded);
                    }
                }
            }

            let progress = guard
                .sessions
                .entry(session_key.clone())
                .or_insert(SessionProgress {
                    acked_seq: persisted_acked,
                    staged_seq: persisted_acked,
                });
            let acked = progress.acked_seq;
            let staged = progress.staged_seq;

            match frame.body {
                Some(TelBody::Realtime(_)) => {
                    unreachable!("live frames returned before session lookup")
                }
                Some(TelBody::Batch(batch_frame)) => {
                    let seq = batch_frame.seq;
                    if seq <= acked {
                        guard.duplicate_frames_skipped =
                            guard.duplicate_frames_skipped.saturating_add(1);
                        return Ok(EnqueueOutcome::AlreadyAcked(acked));
                    }
                    if seq <= staged {
                        // Already pending or committing: attach waiter without re-aggregating or early ACK.
                        guard.duplicate_frames_skipped =
                            guard.duplicate_frames_skipped.saturating_add(1);
                        let (tx, rx) = oneshot::channel();
                        if let Some(existing) = guard
                            .pending
                            .iter_mut()
                            .find(|item| item.session == session_key && item.covers_seq(seq))
                        {
                            existing.waiters.push(tx);
                            return Ok(EnqueueOutcome::PendingCommit(rx));
                        }
                        if let Some(inflight) = guard.in_flight.iter_mut().find(|item| {
                            item.session == session_key
                                && seq >= item.first_seq
                                && seq <= item.last_seq
                        }) {
                            inflight.waiters.push(tx);
                            return Ok(EnqueueOutcome::PendingCommit(rx));
                        }
                        return Ok(EnqueueOutcome::AlreadyAcked(acked));
                    }
                    if seq != staged + 1 {
                        return Err(IngestError::ResyncRequired {
                            expected: staged + 1,
                            got: seq,
                        });
                    }

                    if guard.pending.len() >= self.cfg.max_pending_batches
                        || guard.pending_bytes.saturating_add(encoded_bytes)
                            > self.cfg.max_pending_bytes
                    {
                        guard.budget_rejections = guard.budget_rejections.saturating_add(1);
                        let pb = guard.pending.len();
                        let pby = guard.pending_bytes;
                        drop(guard);
                        self.notify.notify_one();
                        return Err(IngestError::PendingBudgetExceeded {
                            pending_batches: pb,
                            pending_bytes: pby,
                        });
                    }

                    let batch = batch_frame.batch.unwrap_or_default();
                    let (mut samples, topologies) = (batch.samples, batch.topologies);
                    let peers: Vec<_> = batch.peer_windows.into_iter().map(Arc::new).collect();
                    samples.retain(|sample| {
                        !sample.labels.iter().any(|label| {
                            label.key == "cpu"
                                && pilotd_proto::is_per_core_cpu_metric(
                                    &sample.metric_id,
                                    &label.value,
                                )
                        })
                    });
                    let commit_id = guard.next_commit_id;
                    guard.next_commit_id = guard.next_commit_id.saturating_add(1);

                    let (tx, rx) = oneshot::channel();
                    if !batch.history_only {
                        let valid_rt_samples: Vec<MetricSample> = samples
                            .iter()
                            .filter(|s| {
                                s.collected_at_ms <= now.saturating_add(self.cfg.max_future_skew_ms)
                                    && !s.metric_id.starts_with("dae.")
                            })
                            .cloned()
                            .collect();
                        // Stage while holding `guard` so flush/rollback cannot race with this commit_id.
                        rt_event = self.realtime.stage_samples_locked(
                            node_id,
                            &valid_rt_samples,
                            commit_id,
                            now,
                        );
                    }
                    let is_backfill = peers
                        .iter()
                        .any(|w| now.saturating_sub(w.collected_at_ms) >= 5000)
                        || samples
                            .iter()
                            .any(|s| now.saturating_sub(s.collected_at_ms) >= 5_000);
                    if is_backfill && !guard.pending.iter().any(|item| item.is_backfill) {
                        self.backfill_pending.notify_one();
                    }
                    guard.pending.push(PendingItem {
                        commit_id,
                        session: session_key.clone(),
                        encoded_bytes,
                        enqueued_at: Instant::now(),
                        is_backfill,
                        payload: PendingPayload::Batch {
                            seq,
                            samples,
                            topologies,
                            peers,
                            history_only: batch.history_only,
                        },
                        waiters: vec![tx],
                    });
                    guard.pending_bytes = guard.pending_bytes.saturating_add(encoded_bytes);
                    if let Some(p) = guard.sessions.get_mut(&session_key) {
                        p.staged_seq = seq;
                    }
                    let (node_batches, node_bytes) = guard
                        .pending
                        .iter()
                        .filter(|it| it.session.node_id == node_id)
                        .fold((0usize, 0usize), |(c, b), it| {
                            (c + 1, b.saturating_add(it.encoded_bytes))
                        });
                    should_notify = guard.pending.len() >= self.cfg.early_flush_batches
                        || guard.pending_bytes >= self.cfg.early_flush_bytes
                        || conn_id
                            .and_then(|id| self.nodes.telemetry_window_for_conn(node_id, id))
                            .is_some_and(|(batches, bytes)| {
                                node_batches >= (3 * batches as usize).div_ceil(4)
                                    || node_bytes >= (3 * bytes as usize).div_ceil(4)
                            });
                    outcome = EnqueueOutcome::PendingCommit(rx);
                }
                Some(TelBody::Gap(gap)) => {
                    if gap.last_seq <= acked {
                        guard.duplicate_frames_skipped =
                            guard.duplicate_frames_skipped.saturating_add(1);
                        return Ok(EnqueueOutcome::AlreadyAcked(acked));
                    }
                    if gap.last_seq <= staged {
                        guard.duplicate_frames_skipped =
                            guard.duplicate_frames_skipped.saturating_add(1);
                        let (tx, rx) = oneshot::channel();
                        if let Some(existing) = guard.pending.iter_mut().find(|item| {
                            item.session == session_key && item.covers_seq(gap.last_seq)
                        }) {
                            existing.waiters.push(tx);
                            return Ok(EnqueueOutcome::PendingCommit(rx));
                        }
                        if let Some(inflight) = guard.in_flight.iter_mut().find(|item| {
                            item.session == session_key
                                && gap.last_seq >= item.first_seq
                                && gap.last_seq <= item.last_seq
                        }) {
                            inflight.waiters.push(tx);
                            return Ok(EnqueueOutcome::PendingCommit(rx));
                        }
                        return Ok(EnqueueOutcome::AlreadyAcked(acked));
                    }
                    if gap.first_seq > staged + 1 {
                        return Err(IngestError::ResyncRequired {
                            expected: staged + 1,
                            got: gap.first_seq,
                        });
                    }

                    if guard.pending.len() >= self.cfg.max_pending_batches
                        || guard.pending_bytes.saturating_add(encoded_bytes)
                            > self.cfg.max_pending_bytes
                    {
                        guard.budget_rejections = guard.budget_rejections.saturating_add(1);
                        let pb = guard.pending.len();
                        let pby = guard.pending_bytes;
                        drop(guard);
                        self.notify.notify_one();
                        return Err(IngestError::PendingBudgetExceeded {
                            pending_batches: pb,
                            pending_bytes: pby,
                        });
                    }

                    // Trim already-processed prefix from gap range.
                    let eff_first = gap.first_seq.max(staged + 1);
                    let eff_last = gap.last_seq;
                    let commit_id = guard.next_commit_id;
                    guard.next_commit_id = guard.next_commit_id.saturating_add(1);

                    let (tx, rx) = oneshot::channel();
                    guard.pending.push(PendingItem {
                        commit_id,
                        session: session_key.clone(),
                        encoded_bytes,
                        enqueued_at: Instant::now(),
                        is_backfill: false,
                        payload: PendingPayload::Gap {
                            first_seq: eff_first,
                            last_seq: eff_last,
                            reason: gap.reason,
                        },
                        waiters: vec![tx],
                    });
                    guard.pending_bytes = guard.pending_bytes.saturating_add(encoded_bytes);
                    if let Some(p) = guard.sessions.get_mut(&session_key) {
                        p.staged_seq = eff_last;
                    }
                    should_notify = guard.pending.len() >= self.cfg.early_flush_batches
                        || guard.pending_bytes >= self.cfg.early_flush_bytes;
                    outcome = EnqueueOutcome::PendingCommit(rx);
                }
                None => {
                    return Err(IngestError::InvalidFrame(
                        "empty TelemetryFrame body".into(),
                    ));
                }
            }
        }

        if let Some(ev) = rt_event {
            self.realtime.publish_event(ev);
        }
        if should_notify {
            self.notify.notify_one();
        }
        Ok(outcome)
    }

    pub fn trigger_flush(&self) {
        self.notify.notify_one();
    }

    pub async fn flush_now(&self) -> Result<(), IngestError> {
        self.flush_pending_once().await
    }

    pub async fn rollup_now(&self) -> Result<RollupReport, StorageError> {
        let db = self.db.clone();
        let now = (self.cfg.clock)();
        tokio::task::spawn_blocking(move || run_rollup_once(&db, now, 1_000))
            .await
            .map_err(|e| StorageError::Io(std::io::Error::other(e.to_string())))?
    }

    pub async fn cleanup_retention_now(&self) -> Result<RetentionReport, StorageError> {
        let _flush_guard = self.flush_lock.lock().await;
        let db = self.db.clone();
        let now = (self.cfg.clock)();
        let retention = self.cfg.retention;
        let report = tokio::task::spawn_blocking(move || {
            run_retention_cleanup_with_policy(&db, now, 5_000, retention)
        })
        .await
        .map_err(|e| StorageError::Io(std::io::Error::other(e.to_string())))??;
        let count = [
            report.deleted_10s,
            report.deleted_5m,
            report.deleted_1h,
            report.deleted_lan_client_hourly,
            report.deleted_domain_hourly,
            report.deleted_lan_peers,
            report.deleted_dae_events,
        ]
        .into_iter()
        .map(|count| count as u64)
        .fold(0, u64::saturating_add);
        if let Ok(mut state) = self.state.lock() {
            state.retention_deleted_rows = state.retention_deleted_rows.saturating_add(count);
        }
        Ok(report)
    }

    pub fn pending_recompute_buckets(&self) -> u64 {
        self.storage_observer.files().pending_rollups.unwrap_or(0)
    }

    pub(crate) fn storage_capacity(&self) -> StorageCapacityDto {
        self.storage_observer.snapshot()
    }

    pub(crate) fn history_retention(&self) -> HistoryRetention {
        self.cfg.retention
    }

    pub(crate) fn storage_files(&self) -> StorageFileSampleDto {
        self.storage_observer.files()
    }

    pub fn health(&self) -> IngestHealthSnapshot {
        let pending_recompute_buckets = self.pending_recompute_buckets();
        if let Ok(guard) = self.state.lock() {
            IngestHealthSnapshot {
                storage_ok: guard.last_write_error.is_none(),
                pending_batches: guard.pending.len(),
                pending_bytes: guard.pending_bytes,
                committed_batches: guard.committed_batches,
                committed_gaps: guard.committed_gaps,
                duplicate_frames_skipped: guard.duplicate_frames_skipped,
                budget_rejections: guard.budget_rejections,
                write_errors: guard.write_errors,
                dropped_expired_samples: guard.dropped_expired_samples,
                dropped_anomaly_samples: guard.dropped_anomaly_samples,
                pending_recompute_buckets,
                retention_deleted_rows: guard.retention_deleted_rows,
                last_write_error: guard.last_write_error.clone(),
            }
        } else {
            IngestHealthSnapshot {
                storage_ok: false,
                pending_batches: 0,
                pending_bytes: 0,
                committed_batches: 0,
                committed_gaps: 0,
                duplicate_frames_skipped: 0,
                budget_rejections: 0,
                write_errors: 1,
                dropped_expired_samples: 0,
                dropped_anomaly_samples: 0,
                pending_recompute_buckets,
                retention_deleted_rows: 0,
                last_write_error: Some("ingest lock poisoned".into()),
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.shutting_down = true;
        }
        self.cancel.cancel();
        self.notify.notify_one();
        let handle = self._writer_task.lock().ok().and_then(|mut g| g.take());
        if let Some(h) = handle {
            let _ = h.await;
        }
    }

    async fn writer_loop(&self) {
        let interval = Duration::from_millis(self.cfg.flush_interval_ms.max(10));
        let backfill_max_wait = Duration::from_secs(1);
        let mut last_rollup = Instant::now();
        let rollup_every = Duration::from_secs(15);
        loop {
            let sleep_dur = {
                let oldest_backfill_wait = self.state.lock().ok().and_then(|g| {
                    g.pending
                        .iter()
                        .filter(|it| it.is_backfill)
                        .map(|it| it.enqueued_at)
                        .min()
                });
                match oldest_backfill_wait {
                    Some(ts) => {
                        let rem = backfill_max_wait.saturating_sub(ts.elapsed());
                        interval.min(rem)
                    }
                    None => interval,
                }
            };
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    let _ = self.flush_pending_once().await;
                    break;
                }
                _ = self.notify.notified() => {
                    let _ = self.flush_pending_once().await;
                }
                _ = self.backfill_pending.notified() => continue,
                _ = tokio::time::sleep(sleep_dur) => {
                    let _ = self.flush_pending_once().await;
                }
            }
            if last_rollup.elapsed() >= rollup_every {
                last_rollup = Instant::now();
                let _ = self.rollup_now().await;
                let _ = self.cleanup_retention_now().await;
            }
        }
    }

    async fn flush_pending_once(&self) -> Result<(), IngestError> {
        let _flush_guard = self.flush_lock.lock().await;
        self.flush_pending_once_locked().await
    }

    async fn flush_pending_once_locked(&self) -> Result<(), IngestError> {
        let items: Vec<PendingItem> = {
            let Ok(mut guard) = self.state.lock() else {
                return Err(IngestError::StorageFailed("ingest lock poisoned".into()));
            };
            if guard.pending.is_empty() {
                return Ok(());
            }
            guard.pending_bytes = 0;
            let taken = std::mem::take(&mut guard.pending);
            guard.in_flight = taken
                .iter()
                .map(|item| {
                    let (first_seq, last_seq) = match &item.payload {
                        PendingPayload::Batch { seq, .. } => (*seq, *seq),
                        PendingPayload::Gap {
                            first_seq,
                            last_seq,
                            ..
                        } => (*first_seq, *last_seq),
                    };
                    InFlightItem {
                        session: item.session.clone(),
                        first_seq,
                        last_seq,
                        waiters: Vec::new(),
                    }
                })
                .collect();
            taken
        };

        let now = (self.cfg.clock)();
        let archive_cutoff = now.saturating_sub(DAY_MS);
        let late_cutoff = now.saturating_sub(self.cfg.retention.late_window_ms());
        let source_floor = self.db.raw_retention_floor();
        let trend_cutoff = late_cutoff.max(source_floor);
        let first_source_bucket = bucket_start_5m(late_cutoff).max(source_floor);
        let future_limit = now.saturating_add(self.cfg.max_future_skew_ms);

        let mut buckets: BTreeMap<BucketKey, BucketDelta> = BTreeMap::new();
        let mut dae_selections = Vec::new();
        let mut lan_client_deltas: BTreeMap<LanClientHourlyKey, LanClientHourlyDelta> =
            BTreeMap::new();
        let mut domain_deltas: BTreeMap<DomainHourlyKey, DomainHourlyDelta> = BTreeMap::new();
        let mut windows = Vec::new();
        let mut live_windows = Vec::new();
        let mut gaps: Vec<GapRecord> = Vec::new();
        let mut sess_updates: HashMap<SessionKey, SessionCommitUpdate> = HashMap::new();
        let mut latest_sample_by_node: HashMap<String, i64> = HashMap::new();
        let mut commit_ids: Vec<u64> = Vec::with_capacity(items.len());
        let mut affected_nodes_set: HashSet<String> = HashSet::new();
        let mut batch_count = 0u64;
        let mut gap_count = 0u64;
        let mut total_expired = 0u64;
        let mut total_anomaly = 0u64;

        for item in &items {
            commit_ids.push(item.commit_id);
            affected_nodes_set.insert(item.session.node_id.clone());
            let upd =
                sess_updates
                    .entry(item.session.clone())
                    .or_insert_with(|| SessionCommitUpdate {
                        node_id: item.session.node_id.clone(),
                        session_id: item.session.session_id.clone(),
                        acked_seq: 0,
                        now_ms: now,
                        dropped_expired_delta: 0,
                        dropped_anomaly_delta: 0,
                        gap_count_delta: 0,
                    });
            upd.acked_seq = upd.acked_seq.max(item.end_seq());

            match &item.payload {
                PendingPayload::Batch {
                    samples,
                    peers,
                    history_only,
                    ..
                } => {
                    for w in peers {
                        if w.collected_at_ms < archive_cutoff {
                            upd.dropped_expired_delta += 1;
                            total_expired += 1;
                        } else if w.collected_at_ms > future_limit
                            || !crate::storage::peers::valid(w)
                        {
                            upd.dropped_anomaly_delta += 1;
                            total_anomaly += 1;
                        } else {
                            if !history_only {
                                live_windows.push((item.session.node_id.clone(), w.clone()));
                            }
                            windows.push((item.session.node_id.clone(), w.clone()));
                        }
                    }
                    batch_count += 1;
                    for s in samples {
                        let q =
                            DataQuality::try_from(s.quality).unwrap_or(DataQuality::Unspecified);
                        if s.collected_at_ms < archive_cutoff {
                            upd.dropped_expired_delta += 1;
                            total_expired += 1;
                            continue;
                        }
                        if s.collected_at_ms > future_limit || q == DataQuality::ClockAnomaly {
                            upd.dropped_anomaly_delta += 1;
                            total_anomaly += 1;
                            continue;
                        }
                        if s.metric_id == pilotd_proto::dae_history::SELECTION_CHANGE {
                            if let Some(event) = crate::storage::dae::parse_event(s) {
                                dae_selections.push((item.session.node_id.clone(), event));
                            } else {
                                upd.dropped_anomaly_delta += 1;
                                total_anomaly += 1;
                            }
                            continue;
                        }
                        if s.metric_id.starts_with("dae.") && !crate::storage::dae::valid_trend(s) {
                            upd.dropped_anomaly_delta += 1;
                            total_anomaly += 1;
                            continue;
                        }
                        aggregate_lan_client_sample(
                            &mut lan_client_deltas,
                            &item.session.node_id,
                            s,
                        );
                        aggregate_domain_sample(&mut domain_deltas, &item.session.node_id, s);
                        if s.collected_at_ms < trend_cutoff
                            || (s.collected_at_ms == first_source_bucket
                                && s.covered_duration_ms.unwrap_or_default() > 0)
                        {
                            upd.dropped_expired_delta += 1;
                            total_expired += 1;
                            continue;
                        }
                        aggregate_sample_since(
                            &mut buckets,
                            &item.session.node_id,
                            s,
                            first_source_bucket,
                        );
                        latest_sample_by_node
                            .entry(item.session.node_id.clone())
                            .and_modify(|ts| *ts = (*ts).max(s.collected_at_ms))
                            .or_insert(s.collected_at_ms);
                    }
                }
                PendingPayload::Gap {
                    first_seq,
                    last_seq,
                    reason,
                } => {
                    gap_count += 1;
                    upd.gap_count_delta += 1;
                    gaps.push(GapRecord {
                        node_id: item.session.node_id.clone(),
                        session_id: item.session.session_id.clone(),
                        first_seq: *first_seq,
                        last_seq: *last_seq,
                        reason: reason.clone(),
                        recorded_at_ms: now,
                    });
                }
            }
        }

        let updates_vec: Vec<SessionCommitUpdate> = sess_updates.values().cloned().collect();
        let db = self.db.clone();
        let lan_max_dims = self.cfg.lan_client_max_dims_per_node_hour;
        let domain_max_dims = self.cfg.domain_max_dims_per_node_hour;

        let commit_res = tokio::task::spawn_blocking(move || {
            db.commit_ingest_batch_with_all_hourly(
                &buckets,
                &lan_client_deltas,
                lan_max_dims,
                &domain_deltas,
                domain_max_dims,
                &windows,
                &dae_selections,
                &gaps,
                &updates_vec,
            )
        })
        .await;

        let affected_nodes: Vec<String> = affected_nodes_set.into_iter().collect();

        match commit_res {
            Ok(Ok(())) => {
                debug!(
                    batches = batch_count,
                    gaps = gap_count,
                    "committed ingest transaction"
                );
                let inflight_taken = if let Ok(mut guard) = self.state.lock() {
                    for (sk, upd) in &sess_updates {
                        if let Some(p) = guard.sessions.get_mut(sk) {
                            p.acked_seq = p.acked_seq.max(upd.acked_seq);
                        }
                    }
                    guard.committed_batches = guard.committed_batches.saturating_add(batch_count);
                    guard.committed_gaps = guard.committed_gaps.saturating_add(gap_count);
                    guard.dropped_expired_samples =
                        guard.dropped_expired_samples.saturating_add(total_expired);
                    guard.dropped_anomaly_samples =
                        guard.dropped_anomaly_samples.saturating_add(total_anomaly);
                    guard.last_write_error = None;
                    std::mem::take(&mut guard.in_flight)
                } else {
                    Vec::new()
                };

                if !live_windows.is_empty() {
                    if let Ok(mut live) = self.db.peers.lock() {
                        live.publish(&live_windows, now);
                    }
                }
                self.realtime.mark_committed(&commit_ids, &affected_nodes);
                for (sk, upd) in &sess_updates {
                    let latest = latest_sample_by_node.get(&sk.node_id).copied();
                    self.nodes.on_telemetry_committed(
                        &sk.node_id,
                        &sk.session_id,
                        upd.acked_seq,
                        latest,
                    );
                }

                // Release cumulative ACKs ONLY after transaction commit succeeded.
                for item in items {
                    let fallback_seq = match &item.payload {
                        PendingPayload::Batch { seq, .. } => *seq,
                        PendingPayload::Gap { last_seq, .. } => *last_seq,
                    };
                    if let PendingPayload::Batch { topologies, .. } = item.payload {
                        for topo in topologies {
                            self.realtime.ingest_topology_chunk_for_session(
                                &item.session.node_id,
                                &item.session.session_id,
                                topo,
                            );
                        }
                    }
                    let acked = sess_updates
                        .get(&item.session)
                        .map(|u| u.acked_seq)
                        .unwrap_or(fallback_seq);
                    for w in item.waiters {
                        let _ = w.send(Ok(acked));
                    }
                }
                for inf in inflight_taken {
                    let acked = sess_updates
                        .get(&inf.session)
                        .map(|u| u.acked_seq)
                        .unwrap_or(inf.last_seq);
                    for w in inf.waiters {
                        let _ = w.send(Ok(acked));
                    }
                }
                Ok(())
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                warn!(error = %msg, "SQLite ingest transaction failed; rolling back staged progress");
                self.rollback_failed_commit(items, &commit_ids, &affected_nodes, msg.clone());
                Err(IngestError::StorageFailed(msg))
            }
            Err(join_err) => {
                let msg = format!("writer task join error: {join_err}");
                warn!(error = %msg, "SQLite writer task failed");
                self.rollback_failed_commit(items, &commit_ids, &affected_nodes, msg.clone());
                Err(IngestError::StorageFailed(msg))
            }
        }
    }

    fn rollback_failed_commit(
        &self,
        items: Vec<PendingItem>,
        commit_ids: &[u64],
        affected_nodes: &[String],
        reason: String,
    ) {
        let mut failed_sessions: HashSet<SessionKey> = HashSet::new();
        for item in &items {
            failed_sessions.insert(item.session.clone());
        }

        // Also fail any newly arrived subsequent frames for the same sessions so
        // sequence continuity cannot diverge after a rolled-back batch.
        let mut extra_waiters = Vec::new();
        let mut extra_commit_ids = Vec::new();
        if let Ok(mut guard) = self.state.lock() {
            guard.write_errors = guard.write_errors.saturating_add(1);
            guard.last_write_error = Some(reason.clone());
            for inf in std::mem::take(&mut guard.in_flight) {
                extra_waiters.extend(inf.waiters);
            }
            for sk in &failed_sessions {
                if let Some(p) = guard.sessions.get_mut(sk) {
                    p.staged_seq = p.acked_seq;
                }
            }
            let mut kept = Vec::new();
            let mut kept_bytes = 0usize;
            for item in std::mem::take(&mut guard.pending) {
                if failed_sessions.contains(&item.session) {
                    extra_commit_ids.push(item.commit_id);
                    extra_waiters.extend(item.waiters);
                } else {
                    kept_bytes = kept_bytes.saturating_add(item.encoded_bytes);
                    kept.push(item);
                }
            }
            guard.pending = kept;
            guard.pending_bytes = kept_bytes;
        }

        let mut all_ids = commit_ids.to_vec();
        all_ids.extend(extra_commit_ids);
        self.realtime
            .rollback_staged(&all_ids, affected_nodes, &reason);

        for item in items {
            for w in item.waiters {
                let _ = w.send(Err(IngestError::StorageFailed(reason.clone())));
            }
        }
        for w in extra_waiters {
            let _ = w.send(Err(IngestError::StorageFailed(reason.clone())));
        }
    }
}
