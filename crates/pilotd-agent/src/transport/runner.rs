use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, BufferStats, ErrorCode, HelloReq, MetricBatch, MetricBatchFrame, MetricSample,
    ModuleCapability, ModuleStatus, NodeStatusReport, SequenceGap, TelemetryFrame,
};
use pilotd_proto::{PROTOCOL_VERSION, SESSION_ID_LEN};
use prost::Message;
use rand::RngCore;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::config::AgentConfig;
use crate::scheduler::CollectedBatch;
use crate::transport::{connect_hub_channel, read_token_file, AgentGrpcClient};
use crate::version::BuildInfo;

const FLUSH_WINDOW: Duration = Duration::from_millis(300);
const MAX_SAMPLES_PER_BATCH: usize = 64;
const MAX_BATCH_BYTES: usize = 30 * 1024;
const MAX_BUFFERED_BATCHES: usize = 512;
const MAX_BUFFERED_BYTES: usize = 4 * 1024 * 1024;
const STATUS_REPORT_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default)]
pub struct TransportStatus {
    pub connected: bool,
    pub acked_seq: u64,
    pub buffered_batches: usize,
    pub last_error: Option<String>,
}

struct QueuedBatch {
    seq: u64,
    created_at: Instant,
    encoded_bytes: usize,
    batch: MetricBatch,
}

struct PendingBuffer {
    next_seq: u64,
    acked_seq: u64,
    queue: VecDeque<QueuedBatch>,
    queued_bytes: usize,
    evicted_batches: u64,
    dropped_oversize_samples: u64,
    pending_gap: Option<(u64, u64)>,
}

impl PendingBuffer {
    fn new() -> Self {
        Self {
            next_seq: 1,
            acked_seq: 0,
            queue: VecDeque::new(),
            queued_bytes: 0,
            evicted_batches: 0,
            dropped_oversize_samples: 0,
            pending_gap: None,
        }
    }

    fn push_samples(&mut self, samples: Vec<MetricSample>) {
        if samples.is_empty() {
            return;
        }
        let mut current: Vec<MetricSample> = Vec::new();
        let mut cur_bytes = 16usize;

        for s in samples {
            let s_bytes = s.encoded_len() + 4;
            if s_bytes > MAX_BATCH_BYTES {
                self.dropped_oversize_samples = self.dropped_oversize_samples.saturating_add(1);
                continue;
            }
            if !current.is_empty()
                && (current.len() >= MAX_SAMPLES_PER_BATCH || cur_bytes + s_bytes > MAX_BATCH_BYTES)
            {
                let chunk = std::mem::take(&mut current);
                self.enqueue_batch(chunk);
                cur_bytes = 16;
            }
            cur_bytes += s_bytes;
            current.push(s);
        }
        if !current.is_empty() {
            self.enqueue_batch(current);
        }
    }

    fn enqueue_batch(&mut self, samples: Vec<MetricSample>) {
        let batch = MetricBatch {
            created_at_ms: now_ms(),
            samples,
            topologies: Vec::new(),
        };
        let encoded_bytes = batch.encoded_len() + 32;
        while !self.queue.is_empty()
            && (self.queue.len() >= MAX_BUFFERED_BATCHES
                || self.queued_bytes.saturating_add(encoded_bytes) > MAX_BUFFERED_BYTES)
        {
            if let Some(evicted) = self.queue.pop_front() {
                self.queued_bytes = self.queued_bytes.saturating_sub(evicted.encoded_bytes);
                self.evicted_batches = self.evicted_batches.saturating_add(1);
                self.pending_gap = Some(match self.pending_gap {
                    Some((first, last)) => (first.min(evicted.seq), last.max(evicted.seq)),
                    None => (evicted.seq, evicted.seq),
                });
            }
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.queued_bytes = self.queued_bytes.saturating_add(encoded_bytes);
        self.queue.push_back(QueuedBatch {
            seq,
            created_at: Instant::now(),
            encoded_bytes,
            batch,
        });
    }

    fn apply_ack(&mut self, acked_seq: u64) {
        if acked_seq <= self.acked_seq {
            return;
        }
        self.acked_seq = acked_seq;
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
        if let Some((first, last)) = self.pending_gap {
            if acked_seq >= last {
                self.pending_gap = None;
            } else if acked_seq >= first {
                self.pending_gap = Some((acked_seq + 1, last));
            }
        }
    }

    fn stats(&self, in_flight: usize) -> BufferStats {
        let oldest_age = self
            .queue
            .front()
            .map(|b| b.created_at.elapsed().as_millis() as u64)
            .unwrap_or(0);
        BufferStats {
            buffered_batches: self.queue.len() as u64,
            buffered_bytes: self.queued_bytes as u64,
            in_flight_batches: in_flight as u64,
            oldest_batch_age_ms: oldest_age,
            evicted_batches: self.evicted_batches,
            dropped_oversize_samples: self.dropped_oversize_samples,
        }
    }
}

pub struct TransportRunner {
    status: Arc<Mutex<TransportStatus>>,
    handle: tokio::task::JoinHandle<()>,
}

impl TransportRunner {
    pub fn start(
        cfg: AgentConfig,
        capabilities: Vec<ModuleCapability>,
        status_provider: Arc<dyn Fn() -> Vec<ModuleStatus> + Send + Sync>,
        sample_rx: mpsc::Receiver<CollectedBatch>,
        cancel: CancellationToken,
    ) -> Self {
        let status = Arc::new(Mutex::new(TransportStatus::default()));
        let status_bg = status.clone();
        let handle = tokio::spawn(async move {
            run_transport_loop(
                cfg,
                capabilities,
                status_provider,
                sample_rx,
                status_bg,
                cancel,
            )
            .await;
        });
        Self { status, handle }
    }

    pub fn status(&self) -> TransportStatus {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub async fn join(self) {
        let _ = self.handle.await;
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn read_hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| fs::read_to_string("/etc/hostname"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn read_kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn generate_session_id() -> Vec<u8> {
    let mut id = vec![0u8; SESSION_ID_LEN];
    rand::rng().fill_bytes(&mut id);
    id
}

async fn run_transport_loop(
    cfg: AgentConfig,
    capabilities: Vec<ModuleCapability>,
    status_provider: Arc<dyn Fn() -> Vec<ModuleStatus> + Send + Sync>,
    mut sample_rx: mpsc::Receiver<CollectedBatch>,
    status: Arc<Mutex<TransportStatus>>,
    cancel: CancellationToken,
) {
    let session_id = generate_session_id();
    let hostname = read_hostname();
    let kernel_release = read_kernel_release();
    let arch = std::env::consts::ARCH.to_string();
    let build = BuildInfo::current();

    let mut buffer = PendingBuffer::new();
    let mut staging: Vec<MetricSample> = Vec::new();
    let mut backoff = Duration::from_millis(300);

    loop {
        if cancel.is_cancelled() {
            break;
        }

        // Drain any immediately queued samples into buffer before connecting.
        while let Ok(b) = sample_rx.try_recv() {
            staging.extend(b.samples);
        }
        if !staging.is_empty() {
            buffer.push_samples(std::mem::take(&mut staging));
        }

        let token = read_token_file(&cfg.hub);
        if token.is_none() {
            update_status(
                &status,
                false,
                buffer.acked_seq,
                buffer.queue.len(),
                Some("missing token_file".into()),
            );
            if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
                break;
            }
            backoff = (backoff * 2).min(Duration::from_secs(10));
            continue;
        }

        let channel = match connect_hub_channel(&cfg.hub).await {
            Ok(ch) => ch,
            Err(err) => {
                debug!(error = %err, "hub connect failed; backing off");
                update_status(
                    &status,
                    false,
                    buffer.acked_seq,
                    buffer.queue.len(),
                    Some(err.to_string()),
                );
                if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };

        let mut client = AgentGrpcClient::new(channel, cfg.node.node_id.clone(), token);
        let (ctrl_tx, ctrl_rx) = mpsc::channel(32);

        let local_first = buffer.queue.front().map(|b| b.seq).unwrap_or(0);
        let local_last = buffer.queue.back().map(|b| b.seq).unwrap_or(0);
        let hello = HelloReq {
            node_id: cfg.node.node_id.clone(),
            session_id: session_id.clone(),
            protocol_version: PROTOCOL_VERSION,
            agent_version: build.version.to_string(),
            capabilities: capabilities.clone(),
            config_version: 0,
            last_assigned_seq: buffer.next_seq.saturating_sub(1),
            local_first_seq: local_first,
            local_last_seq: local_last,
            max_in_flight_batches: 32,
            max_in_flight_bytes: 1024 * 1024,
            hostname: hostname.clone(),
            kernel_release: kernel_release.clone(),
            arch: arch.clone(),
        };
        let _ = ctrl_tx
            .send(AgentControl {
                body: Some(AgentCtrlBody::Hello(hello)),
            })
            .await;

        let mut ctrl_in = match client.open_control_stream(ctrl_rx).await {
            Ok(s) => s,
            Err(err) => {
                debug!(error = %err, "control_stream open failed");
                update_status(
                    &status,
                    false,
                    buffer.acked_seq,
                    buffer.queue.len(),
                    Some(err.to_string()),
                );
                if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };

        let hello_ack = match tokio::time::timeout(Duration::from_secs(5), ctrl_in.message()).await
        {
            Ok(Ok(Some(msg))) => match msg.body {
                Some(HubCtrlBody::HelloAck(ack)) => ack,
                Some(HubCtrlBody::Error(err)) => {
                    warn!(code = err.code, msg = %err.message, "hub rejected handshake");
                    update_status(
                        &status,
                        false,
                        buffer.acked_seq,
                        buffer.queue.len(),
                        Some(err.message),
                    );
                    if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
                        break;
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(15));
                    continue;
                }
                _ => continue,
            },
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                update_status(
                    &status,
                    false,
                    buffer.acked_seq,
                    buffer.queue.len(),
                    Some("handshake failed".into()),
                );
                if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };

        let conn_id = hello_ack.conn_id;
        buffer.apply_ack(hello_ack.acked_seq);

        let (tel_tx, tel_rx) = mpsc::channel(64);
        let mut tel_in = match client.open_telemetry_stream(&conn_id, tel_rx).await {
            Ok(s) => s,
            Err(err) => {
                debug!(error = %err, "telemetry_stream open failed");
                update_status(
                    &status,
                    false,
                    buffer.acked_seq,
                    buffer.queue.len(),
                    Some(err.to_string()),
                );
                if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(Duration::from_secs(15));
                continue;
            }
        };

        info!(
            node_id = %cfg.node.node_id,
            conn_id = %conn_id,
            acked_seq = buffer.acked_seq,
            transport = %cfg.hub.transport,
            "agent connected to hub"
        );
        backoff = Duration::from_millis(300);
        update_status(&status, true, buffer.acked_seq, buffer.queue.len(), None);

        // Send initial status report right away
        let _ = ctrl_tx
            .send(AgentControl {
                body: Some(AgentCtrlBody::StatusReport(NodeStatusReport {
                    reported_at_ms: now_ms(),
                    config_version: 0,
                    modules: status_provider(),
                    buffer: Some(buffer.stats(0)),
                    active_leases: 0,
                })),
            })
            .await;

        let max_in_flight = hello_ack.negotiated_in_flight_batches.max(1) as usize;
        let mut sent_gap_up_to: u64 = 0;
        let mut last_sent_seq: u64 = buffer.acked_seq;
        let mut status_timer = tokio::time::interval(STATUS_REPORT_INTERVAL);
        status_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut flush_deadline: Option<tokio::time::Instant> = None;

        'connected: loop {
            // Send pending gap if needed
            if let Some((first, last)) = buffer.pending_gap {
                if last > sent_gap_up_to {
                    let frame = TelemetryFrame {
                        session_id: session_id.clone(),
                        body: Some(TelBody::Gap(SequenceGap {
                            first_seq: first,
                            last_seq: last,
                            reason: "buffer_eviction".into(),
                        })),
                    };
                    if tel_tx.send(frame).await.is_err() {
                        break 'connected;
                    }
                    sent_gap_up_to = last;
                    last_sent_seq = last_sent_seq.max(last);
                }
            }

            // Send queued batches up to negotiated window
            let mut in_flight = buffer
                .queue
                .iter()
                .filter(|b| b.seq <= last_sent_seq && b.seq > buffer.acked_seq)
                .count();
            for item in &buffer.queue {
                if item.seq <= last_sent_seq {
                    continue;
                }
                if in_flight >= max_in_flight {
                    break;
                }
                let frame = TelemetryFrame {
                    session_id: session_id.clone(),
                    body: Some(TelBody::Batch(MetricBatchFrame {
                        seq: item.seq,
                        batch: Some(item.batch.clone()),
                    })),
                };
                if tel_tx.send(frame).await.is_err() {
                    break 'connected;
                }
                last_sent_seq = item.seq;
                in_flight += 1;
            }

            update_status(&status, true, buffer.acked_seq, buffer.queue.len(), None);

            tokio::select! {
                _ = cancel.cancelled() => {
                    break 'connected;
                }
                maybe_batch = sample_rx.recv() => {
                    let Some(collected) = maybe_batch else {
                        break 'connected;
                    };
                    if staging.is_empty() {
                        flush_deadline = Some(tokio::time::Instant::now() + FLUSH_WINDOW);
                    }
                    staging.extend(collected.samples);
                    if staging.len() >= MAX_SAMPLES_PER_BATCH {
                        buffer.push_samples(std::mem::take(&mut staging));
                        flush_deadline = None;
                    }
                }
                _ = async {
                    if let Some(dl) = flush_deadline {
                        tokio::time::sleep_until(dl).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if !staging.is_empty() {
                        buffer.push_samples(std::mem::take(&mut staging));
                    }
                    flush_deadline = None;
                }
                ack_res = tel_in.message() => {
                    match ack_res {
                        Ok(Some(ack)) => {
                            if ack.session_id == session_id {
                                buffer.apply_ack(ack.acked_seq);
                                update_status(&status, true, buffer.acked_seq, buffer.queue.len(), None);
                            }
                        }
                        Ok(None) => {
                            warn!("telemetry stream closed by hub");
                            break 'connected;
                        }
                        Err(err) => {
                            warn!(error = %err, "telemetry stream error");
                            update_status(&status, false, buffer.acked_seq, buffer.queue.len(), Some(err.to_string()));
                            break 'connected;
                        }
                    }
                }
                ctrl_res = ctrl_in.message() => {
                    match ctrl_res {
                        Ok(Some(msg)) => {
                            if let Some(HubCtrlBody::Error(err)) = msg.body {
                                warn!(code = err.code, msg = %err.message, "hub control error notice");
                                if err.code == ErrorCode::TokenRevoked as i32 {
                                    update_status(&status, false, buffer.acked_seq, buffer.queue.len(), Some("token revoked".into()));
                                    break 'connected;
                                }
                            }
                        }
                        Ok(None) => {
                            warn!("control stream closed by hub");
                            break 'connected;
                        }
                        Err(err) => {
                            warn!(error = %err, "control stream error");
                            update_status(&status, false, buffer.acked_seq, buffer.queue.len(), Some(err.to_string()));
                            break 'connected;
                        }
                    }
                }
                _ = status_timer.tick() => {
                    let report = AgentControl {
                        body: Some(AgentCtrlBody::StatusReport(NodeStatusReport {
                            reported_at_ms: now_ms(),
                            config_version: 0,
                            modules: status_provider(),
                            buffer: Some(buffer.stats(in_flight)),
                            active_leases: 0,
                        })),
                    };
                    if ctrl_tx.send(report).await.is_err() {
                        break 'connected;
                    }
                }
            }
        }

        update_status(
            &status,
            false,
            buffer.acked_seq,
            buffer.queue.len(),
            Some("disconnected".into()),
        );
        if cancel.is_cancelled() {
            break;
        }
        if !sleep_or_drain(&mut sample_rx, &mut buffer, backoff, &cancel).await {
            break;
        }
        backoff = (backoff * 2).min(Duration::from_secs(15));
    }
}

async fn sleep_or_drain(
    sample_rx: &mut mpsc::Receiver<CollectedBatch>,
    buffer: &mut PendingBuffer,
    dur: Duration,
    cancel: &CancellationToken,
) -> bool {
    let sleep = tokio::time::sleep(dur);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return false,
            _ = &mut sleep => return true,
            maybe = sample_rx.recv() => {
                match maybe {
                    Some(b) => buffer.push_samples(b.samples),
                    None => return false,
                }
            }
        }
    }
}

fn update_status(
    status: &Arc<Mutex<TransportStatus>>,
    connected: bool,
    acked_seq: u64,
    buffered_batches: usize,
    last_error: Option<String>,
) {
    if let Ok(mut guard) = status.lock() {
        guard.connected = connected;
        guard.acked_seq = acked_seq;
        guard.buffered_batches = buffered_batches;
        guard.last_error = last_error;
    }
}
