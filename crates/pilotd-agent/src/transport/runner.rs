use std::collections::VecDeque;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::{
    AgentControl, ErrorCode, HelloReq, ModuleCapability, ModuleStatus, NodeStatusReport,
};
use pilotd_proto::{PROTOCOL_VERSION, SESSION_ID_LEN};
use prost::Message;
use rand::{Rng, RngCore};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::config::{read_hostname, AgentConfig, TransportBufferConfig};
use crate::scheduler::{CollectedBatch, Delivery, FlowLeaseTarget, SchedulerHandle};
use crate::source::conntrack::{dump_conntrack_flows, FlowScanBudget};
use crate::transport::buffer::{BackfillRateLimiter, BatchAggregator, TelemetryRingBuffer};
use crate::transport::{connect_hub_channel, read_token_file, AgentGrpcClient};
use crate::version::BuildInfo;

const STATUS_REPORT_INTERVAL: Duration = Duration::from_secs(5);
const FAST_RECONNECT_DELAY: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Default)]
pub struct TransportStatus {
    pub connected: bool,
    pub acked_seq: u64,
    pub buffered_batches: usize,
    pub buffered_bytes: u64,
    pub in_flight_batches: u32,
    pub oldest_batch_age_ms: u64,
    pub evicted_batches: u64,
    pub dropped_oversize_samples: u64,
    pub hub_regression_events: u64,
    pub session_id_prefix: String,
    pub last_error: Option<String>,
    pub(crate) connected_since: Option<Instant>,
    pub(crate) last_ack_at: Option<Instant>,
    pub(crate) reconnects: u64,
    pub(crate) traffic: TrafficStatus,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TrafficStatus {
    pub(crate) started: Option<Instant>,
    pub(crate) bytes: u64,
    pub(crate) backfill_bytes: u64,
    pub(crate) ack_delay: Option<Duration>,
    pub(crate) backfill_ack_delay: Option<Duration>,
}

const MAX_TRACKED_TRANSMISSIONS: usize = 256;

#[derive(Default)]
struct TrafficObservation {
    tr: TrafficStatus,
    pending: VecDeque<(u64, Instant, bool)>,
}

impl TrafficObservation {
    fn sent(&mut self, seq: u64, sent: Instant, bytes: u64, backfill: bool) {
        self.tr.started.get_or_insert(sent);
        self.tr.bytes = self.tr.bytes.saturating_add(bytes);
        if backfill {
            self.tr.backfill_bytes = self.tr.backfill_bytes.saturating_add(bytes);
        }
        if self.pending.len() == MAX_TRACKED_TRANSMISSIONS {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, sent, backfill));
    }

    fn acked(&mut self, seq: u64, now: Instant) {
        while self
            .pending
            .front()
            .is_some_and(|(sent_seq, ..)| *sent_seq <= seq)
        {
            if let Some((_, sent, backfill)) = self.pending.pop_front() {
                let latency = now.saturating_duration_since(sent);
                if backfill {
                    self.tr.backfill_ack_delay = Some(latency);
                } else {
                    self.tr.ack_delay = Some(latency);
                }
            }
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
        Self::start_with_scheduler(cfg, capabilities, status_provider, None, sample_rx, cancel)
    }

    pub fn start_with_scheduler(
        cfg: AgentConfig,
        capabilities: Vec<ModuleCapability>,
        status_provider: Arc<dyn Fn() -> Vec<ModuleStatus> + Send + Sync>,
        scheduler: Option<SchedulerHandle>,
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
                scheduler,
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

fn session_prefix(session_id: &[u8]) -> String {
    let mut s = String::with_capacity(8);
    for b in session_id.iter().take(4) {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn jittered_backoff(base: Duration, min: Duration, max: Duration) -> Duration {
    let clamped = base.clamp(min, max);
    let factor: f64 = rand::rng().random_range(0.8..=1.2);
    let ms = ((clamped.as_millis() as f64) * factor).round() as u64;
    Duration::from_millis(ms.max(min.as_millis() as u64).min(max.as_millis() as u64))
}

// Keep at most one unsent collection per module, scoped to this connection.
// Let gRPC drain between chunks without blocking regular data, ACKs or leases.
#[derive(Default)]
struct LiveQueue(VecDeque<(String, std::vec::IntoIter<pilotd_proto::v1::MetricBatch>)>);

impl LiveQueue {
    fn push(&mut self, cfg: &TransportBufferConfig, batch: CollectedBatch) {
        if self.0.iter().any(|(id, _)| *id == batch.module_id) {
            return;
        }
        // Live collections are already sealed by the tick. Only the byte
        // budget applies, and all parts of a peer window go first.
        let mut live = BatchAggregator::new(&TransportBufferConfig {
            max_samples_per_batch: usize::MAX,
            ..cfg.clone()
        });
        let mut frames = live.push_peers(batch.peer_windows);
        frames.extend(live.push_collected(batch.samples, vec![], tokio::time::Instant::now()));
        frames.extend(live.flush_now());
        if !frames.is_empty() {
            self.0.push_back((batch.module_id, frames.into_iter()));
        }
    }

    fn pop(&mut self) -> Option<pilotd_proto::v1::MetricBatch> {
        let (_, frames) = self.0.front_mut()?;
        let batch = frames.next();
        if frames.len() == 0 {
            self.0.pop_front();
        }
        batch
    }
}

fn ingest_collected_batch(
    agg: &mut BatchAggregator,
    buffer: &mut TelemetryRingBuffer,
    batch: CollectedBatch,
) -> bool {
    // Disconnected and reconnect-drain paths must never replay live samples.
    if batch.delivery == Delivery::RealtimeOnly {
        return false;
    }
    // Seal the prior regular batch so its samples still reach both stores.
    let history_only = batch.delivery == Delivery::HistoryOnly;
    let mut evicted_in_flight = history_only && flush_aggregator(agg, buffer, true);
    let mut ready =
        agg.push_collected(batch.samples, batch.topologies, tokio::time::Instant::now());
    ready.extend(agg.push_peers(batch.peer_windows));
    if history_only {
        ready.extend(agg.flush_now());
        for frame in &mut ready {
            frame.history_only = true;
        }
    }
    let dropped = agg.take_dropped_oversize();
    if dropped > 0 {
        buffer.add_dropped_oversize(dropped);
    }
    for mb in ready {
        if buffer.push_batch(mb).evicted_in_flight {
            evicted_in_flight = true;
        }
    }
    evicted_in_flight
}

fn flush_aggregator(
    agg: &mut BatchAggregator,
    buffer: &mut TelemetryRingBuffer,
    force: bool,
) -> bool {
    let sealed = if force {
        agg.flush_now()
    } else {
        agg.flush_if_due(tokio::time::Instant::now())
    };
    let mut evicted_in_flight = false;
    if let Some(mb) = sealed {
        evicted_in_flight = buffer.push_batch(mb).evicted_in_flight;
    }
    evicted_in_flight
}

async fn run_transport_loop(
    cfg: AgentConfig,
    capabilities: Vec<ModuleCapability>,
    status_provider: Arc<dyn Fn() -> Vec<ModuleStatus> + Send + Sync>,
    scheduler: Option<SchedulerHandle>,
    mut sample_rx: mpsc::Receiver<CollectedBatch>,
    status: Arc<Mutex<TransportStatus>>,
    cancel: CancellationToken,
) {
    let systemd = super::systemd::ServiceWorker::new(cfg.clone());
    let processes =
        super::process::ProcessWorker::new(cfg.clone(), status.clone(), scheduler.clone());
    let dhcp = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let dae = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let firewall_worker = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let firewall = crate::firewall::Firewall::new(&cfg);
    let users = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let hardware = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let scanner = Arc::new(crate::source::hardware::Scanner::new(
        cfg.proc_root(),
        cfg.sys_root(),
    ));
    let packages = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let ports = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let disk = super::snapshot::SnapshotWorker::new(cfg.policy.clone());
    let session_id = generate_session_id();
    let sess_prefix = session_prefix(&session_id);
    let hostname = read_hostname().unwrap_or_else(|| "unknown".to_string());
    let kernel_release = read_kernel_release();
    let arch = std::env::consts::ARCH.to_string();
    let build = BuildInfo::current();

    let min_backoff = Duration::from_millis(cfg.transport.reconnect_backoff_min_ms.max(50));
    let max_backoff =
        Duration::from_millis(cfg.transport.reconnect_backoff_max_ms).max(min_backoff);
    let mut agg = BatchAggregator::new(&cfg.transport);
    let mut buffer = TelemetryRingBuffer::from_config(&cfg.transport);
    let mut limiter = BackfillRateLimiter::new(cfg.transport.backfill_max_batches_per_sec);
    let mut backoff = min_backoff;
    let mut connected_once = false;

    update_status(
        &status,
        false,
        &buffer,
        &sess_prefix,
        Some("starting".into()),
    );

    loop {
        if cancel.is_cancelled() {
            break;
        }

        while let Ok(b) = sample_rx.try_recv() {
            ingest_collected_batch(&mut agg, &mut buffer, b);
        }
        flush_aggregator(&mut agg, &mut buffer, true);

        let token = read_token_file(&cfg.hub);
        if token.is_none() {
            update_status(
                &status,
                false,
                &buffer,
                &sess_prefix,
                Some("missing token_file".into()),
            );
            let wait = jittered_backoff(backoff, min_backoff, max_backoff);
            if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
                break;
            }
            backoff = (backoff * 2).min(max_backoff);
            continue;
        }

        let channel = match connect_hub_channel(&cfg.hub).await {
            Ok(ch) => ch,
            Err(err) => {
                debug!(error = %err, "hub connect failed; backing off");
                update_status(&status, false, &buffer, &sess_prefix, Some(err.to_string()));
                let wait = jittered_backoff(backoff, min_backoff, max_backoff);
                if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        let mut client = AgentGrpcClient::new(channel, cfg.node.node_id.clone(), token);
        let (ctrl_tx, ctrl_rx) = mpsc::channel(32);

        // Advertise only a locally provisioned socket, without activating the service.
        use std::os::unix::fs::FileTypeExt;
        let supports_packages =
            fs::symlink_metadata(pilotd_packages::SOCKET).is_ok_and(|m| m.file_type().is_socket());
        let supports_shell = cfg.policy.allow_shell
            && cfg
                .policy
                .shell_socket
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket());
        let hello = HelloReq {
            node_id: cfg.node.node_id.clone(),
            session_id: session_id.clone(),
            protocol_version: PROTOCOL_VERSION,
            agent_version: build.version.to_string(),
            capabilities: capabilities.clone(),
            config_version: scheduler.as_ref().map(|s| s.config_version()).unwrap_or(0),
            last_assigned_seq: buffer.last_assigned_seq(),
            local_first_seq: buffer.local_first_seq(),
            local_last_seq: buffer.local_last_seq(),
            max_in_flight_batches: cfg.transport.max_in_flight_batches,
            max_in_flight_bytes: cfg.transport.max_in_flight_bytes,
            hostname: hostname.clone(),
            kernel_release: kernel_release.clone(),
            arch: arch.clone(),
            supports_systemd: true,
            supports_process: true,
            supports_shell,
            supports_terminal: cfg.policy.terminal_ssh_port.is_some(),
            supports_dhcp: true,
            supports_system_logs: true,
            supports_users: true,
            supports_dae: true,
            supports_firewall: true,
            supports_disk: true,
            supports_hardware_assets: true,
            supports_ports: true,
            supports_packages,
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
                update_status(&status, false, &buffer, &sess_prefix, Some(err.to_string()));
                let wait = jittered_backoff(backoff, min_backoff, max_backoff);
                if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        let hello_ack = match tokio::time::timeout(Duration::from_secs(5), ctrl_in.message()).await
        {
            Ok(Ok(Some(msg))) => match msg.body {
                Some(HubCtrlBody::HelloAck(ack)) => ack,
                Some(HubCtrlBody::Error(err)) => {
                    warn!(code = err.code, msg = %err.message, "hub rejected handshake");
                    update_status(&status, false, &buffer, &sess_prefix, Some(err.message));
                    let wait = jittered_backoff(backoff, min_backoff, max_backoff);
                    if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
                        break;
                    }
                    backoff = (backoff * 2).min(max_backoff);
                    continue;
                }
                _ => continue,
            },
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                update_status(
                    &status,
                    false,
                    &buffer,
                    &sess_prefix,
                    Some("handshake failed".into()),
                );
                let wait = jittered_backoff(backoff, min_backoff, max_backoff);
                if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        let conn_id = hello_ack.conn_id;
        let reconcile = buffer.reconcile_on_handshake(hello_ack.acked_seq);

        let (tel_tx, tel_rx) = mpsc::channel(64);
        let mut tel_in = match client.open_telemetry_stream(&conn_id, tel_rx).await {
            Ok(s) => s,
            Err(err) => {
                debug!(error = %err, "telemetry_stream open failed");
                update_status(&status, false, &buffer, &sess_prefix, Some(err.to_string()));
                let wait = jittered_backoff(backoff, min_backoff, max_backoff);
                if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        info!(
            node_id = %cfg.node.node_id,
            conn_id = %conn_id,
            session = %sess_prefix,
            acked_seq = buffer.acked_seq(),
            buffered = buffer.len(),
            regression = reconcile.regression_detected,
            transport = %cfg.hub.transport,
            "agent connected to hub"
        );
        backoff = min_backoff;
        if let Ok(mut details) = status.lock() {
            details.connected_since = Some(Instant::now());
            details.last_ack_at = None;
            if connected_once {
                details.reconnects = details.reconnects.saturating_add(1);
            }
        }
        connected_once = true;
        update_status(&status, true, &buffer, &sess_prefix, reconcile.alert);

        let _ = ctrl_tx
            .send(AgentControl {
                body: Some(AgentCtrlBody::StatusReport(NodeStatusReport {
                    reported_at_ms: now_ms(),
                    config_version: scheduler.as_ref().map(|s| s.config_version()).unwrap_or(0),
                    modules: status_provider(),
                    buffer: Some(buffer.stats()),
                    active_leases: scheduler
                        .as_ref()
                        .map(|s| s.active_leases_count())
                        .unwrap_or(0),
                })),
            })
            .await;

        let max_in_flight_batches = hello_ack.negotiated_in_flight_batches.max(1);
        let max_in_flight_bytes = hello_ack
            .negotiated_in_flight_bytes
            .min(cfg.transport.ring_buffer_bytes as u64)
            .max(1);
        let mut sent_gap_up_to: u64 = 0;
        let mut status_timer = tokio::time::interval(STATUS_REPORT_INTERVAL);
        status_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut immediate_reconnect = false;
        let mut last_err: Option<String> = None;
        let mut flow_rx = scheduler.as_ref().map(|s| s.flow_lease_rx());
        let mut flow_cancel: Option<CancellationToken> = None;
        let mut flow_snap_seq = 0u64;
        let shell_task = (supports_shell && hello_ack.supports_shell).then(|| {
            tokio::spawn(super::terminal::run_shell(
                client.clone(),
                conn_id.clone(),
                cfg.policy.shell_socket.clone(),
            ))
        });
        let terminal_task = cfg
            .policy
            .terminal_ssh_port
            .filter(|_| hello_ack.supports_terminal)
            .map(|port| tokio::spawn(super::terminal::run(client.clone(), conn_id.clone(), port)));
        let systemd_task = hello_ack.supports_systemd.then(|| {
            tokio::spawn(systemd.clone().run(
                client.clone(),
                conn_id.clone(),
                hello_ack.supports_system_logs,
            ))
        });
        let process_task = hello_ack
            .supports_process
            .then(|| tokio::spawn(processes.clone().run(client.clone(), conn_id.clone())));
        let dhcp_task = hello_ack
            .supports_dhcp
            .then(|| tokio::spawn(dhcp.clone().run_dhcp(client.clone(), conn_id.clone())));
        let firewall_task = hello_ack.supports_firewall.then(|| {
            tokio::spawn(firewall_worker.clone().run_firewall(
                client.clone(),
                conn_id.clone(),
                firewall.clone(),
            ))
        });
        let dae_task = hello_ack.supports_dae.then(|| {
            tokio::spawn(
                dae.clone()
                    .run_dae(client.clone(), conn_id.clone(), cfg.dae_monitor()),
            )
        });
        let users_task = hello_ack.supports_users.then(|| {
            tokio::spawn(users.clone().run_users(
                client.clone(),
                conn_id.clone(),
                cfg.systemd.clone(),
                cfg.dbus_socket(),
            ))
        });
        let hardware_task = hello_ack.supports_hardware_assets.then(|| {
            tokio::spawn(hardware.clone().run_hardware(
                client.clone(),
                conn_id.clone(),
                scanner.clone(),
            ))
        });
        let packages_task = (supports_packages && hello_ack.supports_packages).then(|| {
            tokio::spawn(packages.clone().run_packages(
                client.clone(),
                conn_id.clone(),
                cfg.packages,
            ))
        });
        let ports_task = hello_ack.supports_ports.then(|| {
            tokio::spawn(ports.clone().run_ports(
                client.clone(),
                conn_id.clone(),
                cfg.process.clone(),
                cfg.systemd.clone(),
            ))
        });
        let disk_task = hello_ack
            .supports_disk
            .then(|| tokio::spawn(disk.clone().run_disk(client.clone(), conn_id.clone())));
        let cpu_detail_cancel = cancel.child_token();
        let cpu_detail_task = scheduler.as_ref().map(|sched| {
            tokio::spawn(super::cpu_detail::run(
                client.clone(),
                conn_id.clone(),
                cfg.proc_root(),
                sched.cpu_detail_lease_rx(),
                cpu_detail_cancel.clone(),
            ))
        });

        let mut traffic = TrafficObservation::default();
        let mut live_queue = LiveQueue::default();
        'connected: loop {
            let observe = scheduler
                .as_ref()
                .is_some_and(SchedulerHandle::diagnostics_active);
            if !observe && traffic.tr.started.is_some() {
                traffic = TrafficObservation::default();
                if let Ok(mut details) = status.lock() {
                    details.traffic = TrafficStatus::default();
                }
            }
            if let Some(gap_frame) = buffer.next_gap_frame(&session_id, &mut sent_gap_up_to) {
                if tel_tx.send(gap_frame).await.is_err() {
                    last_err = Some("telemetry stream send closed".into());
                    break 'connected;
                }
            }

            let mut rate_wait: Option<Duration> = None;
            let wall_now = now_ms();
            while buffer.has_unsent_batch() {
                let backfill = buffer.is_backfilling(wall_now);
                if backfill {
                    let now_mono = Instant::now();
                    if !limiter.try_acquire(now_mono) {
                        rate_wait = Some(limiter.time_until_ready(now_mono));
                        break;
                    }
                }
                let Some(frame) = buffer.next_batch_frame(
                    &session_id,
                    max_in_flight_batches,
                    max_in_flight_bytes,
                ) else {
                    break;
                };
                let measurement = match &frame.body {
                    Some(pilotd_proto::v1::telemetry_frame::Body::Batch(batch)) if observe => {
                        Some((batch.seq, Instant::now(), frame.encoded_len() as u64))
                    }
                    _ => None,
                };
                if tel_tx.send(frame).await.is_err() {
                    last_err = Some("telemetry stream send closed".into());
                    break 'connected;
                }
                if let Some((seq, at, bytes)) = measurement {
                    traffic.sent(seq, at, bytes, backfill);
                }
            }
            if observe {
                if let Ok(mut details) = status.lock() {
                    details.traffic = traffic.tr.clone();
                }
            }

            update_status(&status, true, &buffer, &sess_prefix, last_err.clone());

            let flush_deadline = agg.deadline();
            let rate_deadline = rate_wait.map(|d| tokio::time::Instant::now() + d);
            let lease_expiry_dl = scheduler.as_ref().and_then(|s| s.next_lease_expiry());

            tokio::select! {
                _ = cancel.cancelled() => {
                    break 'connected;
                }
                _ = async {
                    if let Some(dl) = lease_expiry_dl {
                        tokio::time::sleep_until(dl).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if let Some(ref sched) = scheduler {
                        sched.expire_due_leases();
                    }
                }
                res = async {
                    if let Some(ref mut rx) = flow_rx {
                        rx.changed().await
                    } else {
                        std::future::pending().await
                    }
                } => {
                    if res.is_ok() {
                        if let Some(ref rx) = flow_rx {
                            let target = rx.borrow().clone();
                            match (target, flow_cancel.as_ref()) {
                                (Some(_), Some(_)) => {}
                                (Some(_), None) => {
                                    let fc = CancellationToken::new();
                                    let fc_child = fc.clone();
                                    let mut flow_client = client.clone();
                                    let flow_conn_id = conn_id.clone();
                                    let flow_sess = session_id.clone();
                                    let mut target_rx = rx.clone();
                                    let next_seq_base = flow_snap_seq;
                                    flow_snap_seq = flow_snap_seq.saturating_add(1_000_000);
                                    tokio::spawn(async move {
                                        let latest_slot: Arc<Mutex<Option<pilotd_proto::v1::FlowSnapshot>>> =
                                            Arc::new(Mutex::new(None));
                                        let slot_notify = Arc::new(tokio::sync::Notify::new());
                                        let (ftx, frx) = mpsc::channel(1);
                                        let pump_slot = latest_slot.clone();
                                        let pump_notify = slot_notify.clone();
                                        let pump_cancel = fc_child.clone();
                                        let pump_handle = tokio::spawn(async move {
                                            loop {
                                                let next = {
                                                    pump_slot
                                                        .lock()
                                                        .ok()
                                                        .and_then(|mut g| g.take())
                                                };
                                                if let Some(snap) = next {
                                                    if ftx.send(snap).await.is_err() {
                                                        break;
                                                    }
                                                    continue;
                                                }
                                                tokio::select! {
                                                    _ = pump_cancel.cancelled() => break,
                                                    _ = pump_notify.notified() => {},
                                                }
                                            }
                                        });
                                        let send_handle = tokio::spawn(async move {
                                            let _ = flow_client.send_flow_stream(&flow_conn_id, frx).await;
                                        });
                                        let mut seq = next_seq_base;
                                        loop {
                                            let cur: Option<FlowLeaseTarget> = target_rx.borrow().clone();
                                            let Some(tgt) = cur else {
                                                break;
                                            };
                                            seq = seq.saturating_add(1);
                                            let budget = FlowScanBudget {
                                                max_display_entries: (tgt.max_entries.max(1) as usize).min(2_000),
                                                ..FlowScanBudget::default()
                                            };
                                            let sess = flow_sess.clone();
                                            let cancel_for_scan = fc_child.clone();
                                            let scan_res = tokio::task::spawn_blocking(move || {
                                                dump_conntrack_flows(&sess, seq, &budget, || {
                                                    cancel_for_scan.is_cancelled()
                                                })
                                            })
                                            .await;
                                            if fc_child.is_cancelled() || target_rx.borrow().is_none() {
                                                break;
                                            }
                                            let snap_opt = match scan_res {
                                                Ok(Ok(snap)) => Some(snap),
                                                Ok(Err(crate::source::SourceError::PermissionDenied(_))) => {
                                                    Some(pilotd_proto::v1::FlowSnapshot {
                                                        session_id: flow_sess.clone(),
                                                        snapshot_id: seq,
                                                        collected_at_ms: now_ms(),
                                                        aggregation_coverage: pilotd_proto::v1::CoverageState::Unavailable as i32,
                                                        display_truncated: false,
                                                        scan_incomplete: true,
                                                        filter_scope: "ctnetlink:permission_denied".to_string(),
                                                        total_scanned: 0,
                                                        entries: Vec::new(),
                                                        tcp_state_counts: Vec::new(),
                                                        client_active_flows: Vec::new(),
                                                    })
                                                }
                                                Ok(Err(crate::source::SourceError::Unavailable(ref msg)))
                                                    if !msg.contains("cancelled") =>
                                                {
                                                    Some(pilotd_proto::v1::FlowSnapshot {
                                                        session_id: flow_sess.clone(),
                                                        snapshot_id: seq,
                                                        collected_at_ms: now_ms(),
                                                        aggregation_coverage: pilotd_proto::v1::CoverageState::Unavailable as i32,
                                                        display_truncated: false,
                                                        scan_incomplete: true,
                                                        filter_scope: "ctnetlink:unavailable".to_string(),
                                                        total_scanned: 0,
                                                        entries: Vec::new(),
                                                        tcp_state_counts: Vec::new(),
                                                        client_active_flows: Vec::new(),
                                                    })
                                                }
                                                _ => None,
                                            };
                                            if let Some(snap) = snap_opt {
                                                if let Ok(mut g) = latest_slot.lock() {
                                                    *g = Some(snap);
                                                }
                                                slot_notify.notify_one();
                                            }
                                            let sleep_dur = Duration::from_millis(tgt.interval_ms.max(250) as u64);
                                            tokio::select! {
                                                _ = fc_child.cancelled() => break,
                                                _ = target_rx.changed() => {},
                                                _ = tokio::time::sleep(sleep_dur) => {},
                                            }
                                        }
                                        slot_notify.notify_waiters();
                                        let _ = tokio::time::timeout(Duration::from_millis(300), pump_handle).await;
                                        let _ = tokio::time::timeout(Duration::from_millis(500), send_handle).await;
                                    });
                                    flow_cancel = Some(fc);
                                }
                                (None, Some(fc)) => {
                                    fc.cancel();
                                    flow_cancel = None;
                                }
                                (None, None) => {}
                            }
                        }
                    }
                }
                permit = tel_tx.reserve(), if !live_queue.0.is_empty() => {
                    let Ok(permit) = permit else { break 'connected; };
                    if let Some(batch) = live_queue.pop() {
                        permit.send(pilotd_proto::v1::TelemetryFrame {
                            session_id: session_id.to_vec(),
                            body: Some(pilotd_proto::v1::telemetry_frame::Body::Realtime(batch)),
                        });
                    }
                }
                maybe_batch = sample_rx.recv() => {
                    let Some(collected) = maybe_batch else {
                        break 'connected;
                    };
                    if collected.delivery == Delivery::RealtimeOnly {
                        if hello_ack.supports_realtime_metrics {
                            live_queue.push(&cfg.transport, collected);
                        }
                        continue;
                    }
                    if ingest_collected_batch(&mut agg, &mut buffer, collected) {
                        warn!(session = %sess_prefix, "in-flight batch evicted; reconnecting with same session");
                        immediate_reconnect = true;
                        last_err = Some("in-flight batch evicted; resyncing".into());
                        break 'connected;
                    }
                }
                _ = async {
                    if let Some(dl) = flush_deadline {
                        tokio::time::sleep_until(dl).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    if flush_aggregator(&mut agg, &mut buffer, false) {
                        warn!(session = %sess_prefix, "in-flight batch evicted on flush; reconnecting with same session");
                        immediate_reconnect = true;
                        last_err = Some("in-flight batch evicted; resyncing".into());
                        break 'connected;
                    }
                }
                _ = async {
                    if let Some(dl) = rate_deadline {
                        tokio::time::sleep_until(dl).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
                ack_res = tel_in.message() => {
                    match ack_res {
                        Ok(Some(ack)) => {
                            if ack.session_id == session_id {
                                if ack.acked_seq > buffer.acked_seq() {
                                    let at = Instant::now();
                                    if observe {
                                        traffic.acked(ack.acked_seq, at);
                                    }
                                    if let Ok(mut details) = status.lock() {
                                        details.last_ack_at = Some(at);
                                        if observe {
                                            details.traffic = traffic.tr.clone();
                                        }
                                    }
                                }
                                buffer.apply_ack(ack.acked_seq);
                                update_status(&status, true, &buffer, &sess_prefix, last_err.clone());
                            }
                        }
                        Ok(None) => {
                            warn!("telemetry stream closed by hub");
                            last_err = Some("telemetry stream closed by hub".into());
                            break 'connected;
                        }
                        Err(err) => {
                            warn!(error = %err, "telemetry stream error");
                            last_err = Some(err.to_string());
                            break 'connected;
                        }
                    }
                }
                ctrl_res = ctrl_in.message() => {
                    match ctrl_res {
                        Ok(Some(msg)) => match msg.body {
                            Some(HubCtrlBody::ConfigPush(push)) => {
                                if let Some(ref sched) = scheduler {
                                    let ack = sched.apply_config_push(&push);
                                    if ctrl_tx
                                        .send(AgentControl {
                                            body: Some(AgentCtrlBody::ConfigAck(ack)),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        last_err = Some("control stream send closed".into());
                                        break 'connected;
                                    }
                                }
                            }
                            Some(HubCtrlBody::LeaseUpdate(upd)) => {
                                if let (Some(ref sched), Some(lease)) = (&scheduler, upd.lease) {
                                    let ack = sched.apply_boost_lease(&lease);
                                    if ctrl_tx
                                        .send(AgentControl {
                                            body: Some(AgentCtrlBody::LeaseAck(ack)),
                                        })
                                        .await
                                        .is_err()
                                    {
                                        last_err = Some("control stream send closed".into());
                                        break 'connected;
                                    }
                                }
                            }
                            Some(HubCtrlBody::LeaseRelease(rel)) => {
                                if let Some(ref sched) = scheduler {
                                    sched.release_boost_lease(&rel.lease_id);
                                }
                            }
                            Some(HubCtrlBody::Error(err)) => {
                                warn!(code = err.code, msg = %err.message, "hub control error notice");
                                if err.code == ErrorCode::TokenRevoked as i32 {
                                    last_err = Some("token revoked".into());
                                    break 'connected;
                                }
                                if err.code == ErrorCode::SessionSuperseded as i32 {
                                    last_err = Some("session superseded".into());
                                    break 'connected;
                                }
                            }
                            _ => {}
                        },
                        Ok(None) => {
                            warn!("control stream closed by hub");
                            last_err = Some("control stream closed by hub".into());
                            break 'connected;
                        }
                        Err(err) => {
                            warn!(error = %err, "control stream error");
                            last_err = Some(err.to_string());
                            break 'connected;
                        }
                    }
                }
                _ = status_timer.tick() => {
                    let report = AgentControl {
                        body: Some(AgentCtrlBody::StatusReport(NodeStatusReport {
                            reported_at_ms: now_ms(),
                            config_version: scheduler
                                .as_ref()
                                .map(|s| s.config_version())
                                .unwrap_or(0),
                            modules: status_provider(),
                            buffer: Some(buffer.stats()),
                            active_leases: scheduler
                                .as_ref()
                                .map(|s| s.active_leases_count())
                                .unwrap_or(0),
                        })),
                    };
                    if ctrl_tx.send(report).await.is_err() {
                        last_err = Some("control stream send closed".into());
                        break 'connected;
                    }
                }
            }
        }

        if let Some(fc) = flow_cancel.take() {
            fc.cancel();
        }
        if let Some(task) = systemd_task {
            task.abort();
            let _ = task.await;
        }
        for task in [
            dhcp_task,
            hardware_task,
            ports_task,
            packages_task,
            disk_task,
            users_task,
            dae_task,
            firewall_task,
            process_task,
            terminal_task,
            shell_task,
        ]
        .into_iter()
        .flatten()
        {
            task.abort();
            let _ = task.await;
        }
        cpu_detail_cancel.cancel();
        if let Some(task) = cpu_detail_task {
            let _ = task.await;
        }
        if let Some(ref sched) = scheduler {
            sched.clear_all_leases();
        }

        update_status(
            &status,
            false,
            &buffer,
            &sess_prefix,
            last_err.or_else(|| Some("disconnected".into())),
        );
        if cancel.is_cancelled() {
            break;
        }
        if immediate_reconnect {
            if !sleep_or_drain(
                &mut sample_rx,
                &mut agg,
                &mut buffer,
                FAST_RECONNECT_DELAY,
                &cancel,
            )
            .await
            {
                break;
            }
            continue;
        }
        let wait = jittered_backoff(backoff, min_backoff, max_backoff);
        if !sleep_or_drain(&mut sample_rx, &mut agg, &mut buffer, wait, &cancel).await {
            break;
        }
        backoff = (backoff * 2).min(max_backoff);
    }
}

async fn sleep_or_drain(
    sample_rx: &mut mpsc::Receiver<CollectedBatch>,
    agg: &mut BatchAggregator,
    buffer: &mut TelemetryRingBuffer,
    dur: Duration,
    cancel: &CancellationToken,
) -> bool {
    let sleep = tokio::time::sleep(dur);
    tokio::pin!(sleep);
    loop {
        let flush_dl = agg.deadline();
        tokio::select! {
            _ = cancel.cancelled() => return false,
            _ = &mut sleep => {
                flush_aggregator(agg, buffer, false);
                return true;
            }
            _ = async {
                if let Some(dl) = flush_dl {
                    tokio::time::sleep_until(dl).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                flush_aggregator(agg, buffer, false);
            }
            maybe = sample_rx.recv() => {
                match maybe {
                    Some(b) => {
                        ingest_collected_batch(agg, buffer, b);
                    }
                    None => return false,
                }
            }
        }
    }
}

fn update_status(
    status: &Arc<Mutex<TransportStatus>>,
    connected: bool,
    buffer: &TelemetryRingBuffer,
    session_prefix: &str,
    last_error: Option<String>,
) {
    let s = buffer.stats();
    if let Ok(mut guard) = status.lock() {
        guard.connected = connected;
        if !connected {
            guard.connected_since = None;
            guard.last_ack_at = None;
            guard.traffic = TrafficStatus::default();
        }
        guard.acked_seq = buffer.acked_seq();
        guard.buffered_batches = s.buffered_batches as usize;
        guard.buffered_bytes = s.buffered_bytes;
        guard.in_flight_batches = s.in_flight_batches as u32;
        guard.oldest_batch_age_ms = s.oldest_batch_age_ms;
        guard.evicted_batches = s.evicted_batches;
        guard.dropped_oversize_samples = s.dropped_oversize_samples;
        guard.hub_regression_events = buffer.hub_regression_events();
        guard.session_id_prefix = session_prefix.to_string();
        guard.last_error = last_error;
    }
}

#[cfg(test)]
mod diagnostics_tests {
    use super::*;

    #[test]
    fn large_live_collection_keeps_peers_and_drains_past_channel_capacity() {
        use pilotd_proto::v1::{LanPeerWindow, MetricSample};
        let mut queue = LiveQueue::default();
        let cfg = TransportBufferConfig {
            max_batch_bytes: 1024,
            ..Default::default()
        };
        let collection = || CollectedBatch {
            delivery: Delivery::RealtimeOnly,
            module_id: "lan_clients".into(),
            collected_at_ms: 1000,
            samples: vec![
                MetricSample {
                    metric_id: "x".repeat(64),
                    ..Default::default()
                };
                4096
            ],
            peer_windows: vec![LanPeerWindow {
                scope: "lan".into(),
                ..Default::default()
            }],
            topologies: vec![],
        };
        queue.push(&cfg, collection());
        queue.push(&cfg, collection());
        assert_eq!(queue.pop().unwrap().peer_windows[0].scope, "lan");
        let mut samples = 0;
        let mut count = 0;
        while let Some(batch) = queue.pop() {
            assert!(batch.encoded_len() <= cfg.max_batch_bytes);
            samples += batch.samples.len();
            count += 1;
        }
        assert!(count > 64);
        assert_eq!(samples, 4096);
    }

    #[test]
    fn cumulative_ack_separates_normal_and_backfill_timings() {
        let mut traffic = TrafficObservation::default();
        let sent = Instant::now();
        traffic.sent(1, sent, 20, true);
        traffic.sent(2, sent + Duration::from_millis(5), 45, false);
        traffic.sent(3, sent + Duration::from_millis(10), 20, false);
        traffic.acked(2, sent + Duration::from_millis(30));
        assert_eq!(traffic.tr.bytes, 85);
        assert_eq!(traffic.tr.backfill_bytes, 20);
        assert_eq!(traffic.tr.ack_delay, Some(Duration::from_millis(25)));
        assert_eq!(
            traffic.tr.backfill_ack_delay,
            Some(Duration::from_millis(30))
        );
        assert_eq!(traffic.pending.len(), 1);
    }
}
