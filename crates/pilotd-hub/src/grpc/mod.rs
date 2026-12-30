use std::collections::VecDeque;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::pilotd_service_server::{PilotdService, PilotdServiceServer};
use pilotd_proto::v1::{
    AgentControl, ConfigAckStatus, ConfigPush, ControlPong, CpuDetailSnapshot, CpuDetailStreamAck,
    DaeRequest, DaeResponse, DhcpRequest, DhcpResponse, DiskRequest, DiskResponse, ErrorCode,
    ErrorNotice, FirewallRequest, FirewallResponse, FlowSnapshot, FlowStreamAck,
    HardwareAssetsRequest, HardwareAssetsResponse, HelloAck, HubControl, MetricAck, ModuleConfig,
    PackagesRequest, PackagesResponse, PortsRequest, PortsResponse, ProcessRequest,
    ProcessResponse, ShellFrame, SshFrame, SystemdRequest, SystemdResponse, TelemetryFrame,
    UsersRequest, UsersResponse,
};
use pilotd_proto::validate::{
    validate_flow_snapshot, validate_hello_req, validate_stream_binding, ProtocolError,
};
use pilotd_proto::{
    MAX_SUPPORTED_PROTOCOL_VERSION, META_AUTHORIZATION, META_NODE_ID,
    MIN_SUPPORTED_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
use prost::Message;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::metadata::MetadataMap;
use tonic::{Request, Response, Status, Streaming};
use tracing::info;

use crate::auth::{CancelReason, StreamCancel, StreamRegistry, TokenStore, VerifiedToken};
use crate::ingest::{EnqueueOutcome, IngestConfig, IngestError, IngestService};
use crate::node::NodeRegistry;
use crate::realtime::{LeaseConfig, LeaseManager, RealtimeStore};
use crate::snapshot::{QueryError, Snapshot, SnapshotBroker};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

#[allow(clippy::result_large_err)]
fn authenticate_rpc(tokens: &TokenStore, metadata: &MetadataMap) -> Result<VerifiedToken, Status> {
    let node_id = metadata
        .get(META_NODE_ID)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Status::unauthenticated("missing x-node-id"))?;
    let auth = metadata
        .get(META_AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| Status::unauthenticated("missing authorization"))?;
    let raw_token = auth
        .strip_prefix("Bearer ")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Status::unauthenticated("invalid authorization scheme"))?;
    tokens
        .verify_agent_token(node_id, raw_token)
        .ok_or_else(|| Status::unauthenticated("invalid or revoked node token"))
}

fn map_ingest_err(err: IngestError) -> Status {
    match err {
        IngestError::InvalidFrame(m) => Status::invalid_argument(m),
        IngestError::ResyncRequired { .. } => Status::failed_precondition(err.to_string()),
        IngestError::SessionSuperseded => Status::aborted(err.to_string()),
        IngestError::PendingBudgetExceeded { .. } => Status::resource_exhausted(err.to_string()),
        IngestError::StorageFailed(m) => Status::unavailable(m),
        IngestError::ShuttingDown => Status::unavailable("hub shutting down"),
    }
}

struct ControlStreamGuard {
    streams: StreamRegistry,
    nodes: NodeRegistry,
    realtime: RealtimeStore,
    leases: LeaseManager,
    node_id: String,
    token_id: String,
    conn_id: Option<String>,
    cancel: StreamCancel,
}

impl Drop for ControlStreamGuard {
    fn drop(&mut self) {
        if let Some(cid) = self.conn_id.take() {
            self.nodes.remove_control_sender(&self.node_id, &cid);
            self.streams.remove_control(&self.token_id, &cid);
            if self.cancel.reason() != CancelReason::SessionSuperseded
                && self.nodes.on_disconnect(&self.node_id, &cid)
            {
                self.leases.on_node_disconnect(&self.node_id);
                self.realtime.notify_node_status(&self.node_id, false);
            }
        } else {
            self.streams
                .release_stream(&self.token_id, None, &self.cancel);
        }
    }
}

struct DataStreamGuard {
    streams: StreamRegistry,
    token_id: String,
    conn_id: String,
    cancel: StreamCancel,
}

impl Drop for DataStreamGuard {
    fn drop(&mut self) {
        self.streams
            .release_stream(&self.token_id, Some(&self.conn_id), &self.cancel);
    }
}

fn cancel_notice_and_status(cancel: &StreamCancel) -> (HubControl, Status) {
    match cancel.reason() {
        CancelReason::SessionSuperseded => (
            HubControl {
                body: Some(HubCtrlBody::Error(ErrorNotice {
                    code: ErrorCode::SessionSuperseded as i32,
                    message: "connection superseded by newer handshake".into(),
                    min_supported_protocol_version: MIN_SUPPORTED_PROTOCOL_VERSION,
                    max_supported_protocol_version: MAX_SUPPORTED_PROTOCOL_VERSION,
                })),
            },
            Status::aborted("connection superseded by newer handshake"),
        ),
        _ => (revoked_notice(), Status::unauthenticated("token revoked")),
    }
}

fn data_cancel_status(cancel: &StreamCancel) -> Status {
    match cancel.reason() {
        CancelReason::SessionSuperseded => {
            Status::aborted("connection superseded by newer handshake")
        }
        _ => Status::unauthenticated("token revoked"),
    }
}

fn revoked_notice() -> HubControl {
    HubControl {
        body: Some(HubCtrlBody::Error(ErrorNotice {
            code: ErrorCode::TokenRevoked as i32,
            message: "node token revoked".into(),
            min_supported_protocol_version: MIN_SUPPORTED_PROTOCOL_VERSION,
            max_supported_protocol_version: MAX_SUPPORTED_PROTOCOL_VERSION,
        })),
    }
}

#[derive(Clone)]
pub struct PilotdGrpcService {
    tokens: TokenStore,
    ingest: IngestService,
    realtime: RealtimeStore,
    nodes: NodeRegistry,
    leases: LeaseManager,
}

impl PilotdGrpcService {
    pub fn new(tokens: TokenStore) -> Self {
        let realtime = RealtimeStore::default();
        let nodes = NodeRegistry::default();
        let leases = LeaseManager::new(LeaseConfig::default(), nodes.clone(), realtime.clone());
        let cfg = IngestConfig {
            flush_interval_ms: 50,
            ..IngestConfig::default()
        };
        let ingest =
            IngestService::start(tokens.db().clone(), realtime.clone(), nodes.clone(), cfg);
        Self {
            tokens,
            ingest,
            realtime,
            nodes,
            leases,
        }
    }

    pub fn with_services(
        tokens: TokenStore,
        ingest: IngestService,
        realtime: RealtimeStore,
        nodes: NodeRegistry,
    ) -> Self {
        let leases = LeaseManager::new(LeaseConfig::default(), nodes.clone(), realtime.clone());
        Self {
            tokens,
            ingest,
            realtime,
            nodes,
            leases,
        }
    }

    pub fn with_services_and_leases(
        tokens: TokenStore,
        ingest: IngestService,
        realtime: RealtimeStore,
        nodes: NodeRegistry,
        leases: LeaseManager,
    ) -> Self {
        Self {
            tokens,
            ingest,
            realtime,
            nodes,
            leases,
        }
    }

    #[allow(clippy::result_large_err)]
    fn bind_data_stream(
        &self,
        metadata: &MetadataMap,
    ) -> Result<(VerifiedToken, DataStreamGuard), Status> {
        let token = authenticate_rpc(&self.tokens, metadata)?;
        let binding = validate_stream_binding(metadata).map_err(|e| e.into_status())?;
        if binding.node_id != token.node_id {
            return Err(Status::unauthenticated("x-node-id mismatch"));
        }
        let streams = self.tokens.streams().clone();
        let cancel = streams
            .attach_data_stream(&token.token_id, &token.node_id, &binding.conn_id)
            .ok_or_else(|| {
                Status::unauthenticated("x-conn-id is not active for authenticated node/token")
            })?;
        let guard = DataStreamGuard {
            streams,
            token_id: token.token_id.clone(),
            conn_id: binding.conn_id,
            cancel,
        };
        if guard.cancel.is_cancelled() || !self.tokens.is_token_active(&guard.token_id) {
            return Err(data_cancel_status(&guard.cancel));
        }
        Ok((token, guard))
    }

    #[allow(clippy::result_large_err)]
    fn open_snapshot<S: Snapshot>(
        &self,
        request: Request<Streaming<S>>,
        broker: &SnapshotBroker<S>,
        negotiated: fn(&NodeRegistry, &str, &str) -> bool,
    ) -> Result<Response<SnapshotStream<S::Request>>, Status> {
        let (token, guard) = self.bind_data_stream(request.metadata())?;
        if !negotiated(&self.nodes, &token.node_id, &guard.conn_id) {
            return Err(Status::failed_precondition(
                "snapshot capability was not negotiated",
            ));
        }
        let (mut stream, outgoing) = broker
            .attach(guard.conn_id.clone(), guard.cancel.clone())
            .map_err(|error| match error {
                QueryError::Busy => Status::already_exists("snapshot stream already connected"),
                _ => Status::internal("could not open snapshot stream"),
            })?;
        let inbound = request.into_inner();
        tokio::spawn(async move {
            let guard = guard;
            let status = tokio::select! {
                biased;
                _ = guard.cancel.cancelled() => Some(data_cancel_status(&guard.cancel)),
                status = stream.run(inbound) => status,
            };
            if let Some(status) = status {
                stream.close_with_status(status);
            }
        });
        Ok(Response::new(Box::pin(outgoing)))
    }

    pub fn into_server(self) -> PilotdServiceServer<Self> {
        PilotdServiceServer::new(self)
    }
}

type SnapshotStream<R> = Pin<Box<dyn tokio_stream::Stream<Item = Result<R, Status>> + Send>>;

#[tonic::async_trait]
impl PilotdService for PilotdGrpcService {
    type ControlStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<HubControl, Status>> + Send>>;
    type TelemetryStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<MetricAck, Status>> + Send>>;

    type UsersStreamStream = SnapshotStream<UsersRequest>;
    type DaeStreamStream = SnapshotStream<DaeRequest>;
    type FirewallStreamStream = SnapshotStream<FirewallRequest>;
    type HardwareAssetsStreamStream = SnapshotStream<HardwareAssetsRequest>;
    type PackagesStreamStream = SnapshotStream<PackagesRequest>;
    type PortsStreamStream = SnapshotStream<PortsRequest>;
    type DiskStreamStream = SnapshotStream<DiskRequest>;
    type ShellStreamStream = SnapshotStream<ShellFrame>;
    type TerminalStreamStream = SnapshotStream<SshFrame>;
    type ProcessStreamStream = SnapshotStream<ProcessRequest>;
    type DhcpStreamStream = SnapshotStream<DhcpRequest>;
    type SystemdStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<SystemdRequest, Status>> + Send>>;

    async fn control_stream(
        &self,
        request: Request<Streaming<AgentControl>>,
    ) -> Result<Response<Self::ControlStreamStream>, Status> {
        let verified = authenticate_rpc(&self.tokens, request.metadata())?;
        let streams = self.tokens.streams().clone();
        let token_id = verified.token_id;
        let auth_node_id = verified.node_id;

        let cancel = streams.register_pending_control(&token_id);
        if !self.tokens.is_token_active(&token_id) {
            streams.release_stream(&token_id, None, &cancel);
            return Err(Status::unauthenticated("token revoked or expired"));
        }

        let tokens = self.tokens.clone();
        let ingest = self.ingest.clone();
        let nodes = self.nodes.clone();
        let realtime = self.realtime.clone();
        let leases = self.leases.clone();
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);

        tokio::spawn(async move {
            let mut guard = ControlStreamGuard {
                streams,
                nodes: nodes.clone(),
                realtime: realtime.clone(),
                leases: leases.clone(),
                node_id: auth_node_id.clone(),
                token_id,
                conn_id: None,
                cancel,
            };

            loop {
                let maybe_item = tokio::select! {
                    biased;
                    _ = guard.cancel.cancelled() => {
                        let (notice, status) = cancel_notice_and_status(&guard.cancel);
                        let _ = tx.send(Ok(notice)).await;
                        let _ = tx.send(Err(status)).await;
                        break;
                    }
                    item = inbound.next() => item,
                };

                let Some(item) = maybe_item else {
                    break;
                };
                let msg = match item {
                    Ok(m) => m,
                    Err(_) => break,
                };
                match msg.body {
                    Some(AgentCtrlBody::Hello(hello)) => {
                        if hello.node_id != auth_node_id {
                            let _ = tx
                                .send(Err(Status::unauthenticated(
                                    "hello.node_id does not match authenticated x-node-id",
                                )))
                                .await;
                            break;
                        }
                        if let Err(err) = validate_hello_req(&hello) {
                            let code = match err {
                                ProtocolError::UnsupportedProtocolVersion { .. } => {
                                    ErrorCode::UnsupportedProtocolVersion
                                }
                                _ => ErrorCode::InvalidFrame,
                            };
                            let _ = tx
                                .send(Ok(HubControl {
                                    body: Some(HubCtrlBody::Error(ErrorNotice {
                                        code: code as i32,
                                        message: err.to_string(),
                                        min_supported_protocol_version:
                                            MIN_SUPPORTED_PROTOCOL_VERSION,
                                        max_supported_protocol_version:
                                            MAX_SUPPORTED_PROTOCOL_VERSION,
                                    })),
                                }))
                                .await;
                            let _ = tx.send(Err(err.into_status())).await;
                            break;
                        }
                        if guard.cancel.is_cancelled() || !tokens.is_token_active(&guard.token_id) {
                            let _ = tx.send(Ok(revoked_notice())).await;
                            let _ = tx
                                .send(Err(Status::unauthenticated("token revoked or expired")))
                                .await;
                            break;
                        }
                        if let Some(prev) = guard.conn_id.take() {
                            guard.streams.remove_control(&guard.token_id, &prev);
                            guard.cancel = guard.streams.register_pending_control(&guard.token_id);
                            if !tokens.is_token_active(&guard.token_id) {
                                let _ = tx.send(Ok(revoked_notice())).await;
                                let _ = tx
                                    .send(Err(Status::unauthenticated("token revoked or expired")))
                                    .await;
                                break;
                            }
                        }
                        let (conn_id, superseded_conn) = guard.streams.bind_control_conn(
                            &guard.token_id,
                            &auth_node_id,
                            guard.cancel.clone(),
                        );
                        nodes.takeover_conn(&auth_node_id, &conn_id);
                        leases.on_cpu_connection_change(&auth_node_id);
                        guard.conn_id = Some(conn_id.clone());
                        let acked_seq = match ingest
                            .takeover_node(&auth_node_id, &conn_id, &hello.session_id)
                            .await
                        {
                            Ok(s) => s,
                            Err(e) => {
                                let _ = tx.send(Err(map_ingest_err(e))).await;
                                break;
                            }
                        };
                        if guard.cancel.is_cancelled() || !tokens.is_token_active(&guard.token_id) {
                            let (notice, status) = if guard.cancel.is_cancelled() {
                                cancel_notice_and_status(&guard.cancel)
                            } else {
                                (
                                    revoked_notice(),
                                    Status::unauthenticated("token revoked or expired"),
                                )
                            };
                            let _ = tx.send(Ok(notice)).await;
                            let _ = tx.send(Err(status)).await;
                            break;
                        }
                        let resync_required = hello.local_first_seq > 0
                            && hello.local_first_seq > acked_seq.saturating_add(1);
                        nodes.on_hello(&hello, &conn_id, acked_seq);
                        realtime.notify_node_status(&auth_node_id, true);
                        info!(
                            node_id = %auth_node_id,
                            token_id = %guard.token_id,
                            conn_id = %conn_id,
                            superseded = ?superseded_conn,
                            acked_seq,
                            resync_required,
                            "control stream established"
                        );
                        let conn_id_saved = conn_id.clone();
                        let (negotiated_batches, negotiated_bytes) =
                            crate::node::telemetry_window(&hello);
                        let ack = HubControl {
                            body: Some(HubCtrlBody::HelloAck(HelloAck {
                                conn_id,
                                acked_seq,
                                negotiated_in_flight_batches: negotiated_batches,
                                negotiated_in_flight_bytes: negotiated_bytes,
                                protocol_version: PROTOCOL_VERSION,
                                server_time_ms: now_ms(),
                                resync_required,
                                supports_systemd: hello.supports_systemd,
                                supports_process: hello.supports_process,
                                supports_shell: hello.supports_shell
                                    && nodes.shell_allowed(&auth_node_id),
                                supports_terminal: hello.supports_terminal
                                    && nodes.terminals.get(&auth_node_id).is_some(),
                                supports_dhcp: hello.supports_dhcp,
                                supports_system_logs: hello.supports_systemd
                                    && hello.supports_system_logs,
                                supports_users: hello.supports_users,
                                supports_dae: hello.supports_dae,
                                supports_firewall: hello.supports_firewall,
                                supports_disk: hello.supports_disk,
                                supports_hardware_assets: hello.supports_hardware_assets,
                                supports_ports: hello.supports_ports,
                                supports_packages: hello.supports_packages,
                                supports_realtime_metrics: true,
                            })),
                        };
                        if tx.send(Ok(ack)).await.is_err() {
                            break;
                        }
                        nodes.register_control_sender(&auth_node_id, &conn_id_saved, tx.clone());
                        if let Ok(Some(desired)) = tokens.db().get_node_config(&auth_node_id) {
                            if desired.desired_version > hello.config_version {
                                let push = HubControl {
                                    body: Some(HubCtrlBody::ConfigPush(ConfigPush {
                                        version: desired.desired_version,
                                        modules: desired
                                            .desired_modules
                                            .into_iter()
                                            .map(|m| ModuleConfig {
                                                module_id: m.module_id,
                                                enabled: m.enabled,
                                                realtime_interval_ms: m.realtime_interval_ms,
                                                interval_ms: m.interval_ms,
                                                topology_every_n: m.topology_every_n,
                                                details_allowed: m.details_allowed,
                                                probe_targets: m.probe_targets,
                                            })
                                            .collect(),
                                    })),
                                };
                                let _ = tx.send(Ok(push)).await;
                            }
                        }
                        leases.replay_for_node(&auth_node_id);
                    }
                    Some(AgentCtrlBody::Ping(ping)) => {
                        if guard.conn_id.is_none() {
                            let _ = tx
                                .send(Err(Status::failed_precondition(
                                    "HelloReq required before ControlPing",
                                )))
                                .await;
                            break;
                        }
                        let pong = HubControl {
                            body: Some(HubCtrlBody::Pong(ControlPong {
                                id: ping.id,
                                sent_ns: ping.sent_ns,
                                server_ns: now_ns(),
                            })),
                        };
                        if tx.send(Ok(pong)).await.is_err() {
                            break;
                        }
                    }
                    Some(AgentCtrlBody::StatusReport(report)) => {
                        let Some(cid) = guard.conn_id.as_deref() else {
                            let _ = tx
                                .send(Err(Status::failed_precondition(
                                    "HelloReq required before control messages",
                                )))
                                .await;
                            break;
                        };
                        nodes.on_status_report_for_conn(&auth_node_id, cid, &report);
                    }
                    Some(AgentCtrlBody::ConfigAck(ack)) => {
                        let Some(cid) = guard.conn_id.as_deref() else {
                            let _ = tx
                                .send(Err(Status::failed_precondition(
                                    "HelloReq required before control messages",
                                )))
                                .await;
                            break;
                        };
                        let status_str = match ConfigAckStatus::try_from(ack.status)
                            .unwrap_or(ConfigAckStatus::Unspecified)
                        {
                            ConfigAckStatus::Applied => "applied",
                            ConfigAckStatus::Clamped => "clamped",
                            ConfigAckStatus::RejectedPolicy => "rejected_policy",
                            ConfigAckStatus::RejectedStale => "rejected_stale",
                            ConfigAckStatus::RejectedInvalid => "rejected_invalid",
                            ConfigAckStatus::Unspecified => "unspecified",
                        };
                        let eff: Vec<crate::storage::StoredModuleConfig> = ack
                            .effective_modules
                            .iter()
                            .map(|m| crate::storage::StoredModuleConfig {
                                module_id: m.module_id.clone(),
                                enabled: m.enabled,
                                realtime_interval_ms: m.realtime_interval_ms,
                                interval_ms: m.interval_ms,
                                topology_every_n: m.topology_every_n,
                                details_allowed: m.details_allowed,
                                probe_targets: m.probe_targets.clone(),
                            })
                            .collect();
                        if nodes.on_config_ack_for_conn(&auth_node_id, cid, &ack) {
                            let _ = tokens.db().record_node_config_ack(
                                &auth_node_id,
                                ack.version,
                                status_str,
                                &eff,
                                &ack.reason,
                                now_ms(),
                            );
                            realtime.notify_node_status(&auth_node_id, true);
                        }
                    }
                    Some(AgentCtrlBody::LeaseAck(ack)) => {
                        let Some(cid) = guard.conn_id.as_deref() else {
                            let _ = tx
                                .send(Err(Status::failed_precondition(
                                    "HelloReq required before control messages",
                                )))
                                .await;
                            break;
                        };
                        if nodes.get(&auth_node_id).and_then(|r| r.conn_id).as_deref() == Some(cid)
                        {
                            leases.on_lease_ack(&auth_node_id, &ack);
                        }
                    }
                    None => {
                        let _ = tx
                            .send(Err(Status::invalid_argument("empty AgentControl body")))
                            .await;
                        break;
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn telemetry_stream(
        &self,
        request: Request<Streaming<TelemetryFrame>>,
    ) -> Result<Response<Self::TelemetryStreamStream>, Status> {
        let verified = authenticate_rpc(&self.tokens, request.metadata())?;
        let binding = validate_stream_binding(request.metadata()).map_err(|e| e.into_status())?;
        if binding.node_id != verified.node_id {
            return Err(Status::unauthenticated("x-node-id mismatch"));
        }
        let streams = self.tokens.streams().clone();
        let cancel = streams
            .attach_data_stream(&verified.token_id, &verified.node_id, &binding.conn_id)
            .ok_or_else(|| {
                Status::unauthenticated("x-conn-id is not active for authenticated node/token")
            })?;

        let ingest = self.ingest.clone();
        let node_id = verified.node_id;
        let conn_id_for_ingest = binding.conn_id.clone();
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(64);
        let guard = DataStreamGuard {
            streams,
            token_id: verified.token_id,
            conn_id: binding.conn_id,
            cancel,
        };

        tokio::spawn(async move {
            let _guard = guard;
            let mut active_wait: Option<(Vec<u8>, oneshot::Receiver<Result<u64, IngestError>>)> =
                None;
            let mut queued_waits: VecDeque<(Vec<u8>, oneshot::Receiver<Result<u64, IngestError>>)> =
                VecDeque::new();
            let mut inbound_eof = false;

            loop {
                if active_wait.is_none() {
                    active_wait = queued_waits.pop_front();
                }
                if inbound_eof && active_wait.is_none() {
                    break;
                }

                tokio::select! {
                    biased;
                    _ = _guard.cancel.cancelled() => {
                        let _ = tx.send(Err(data_cancel_status(&_guard.cancel))).await;
                        break;
                    }
                    res = async {
                        let (_, rx_ack) = active_wait.as_mut().expect("checked is_some");
                        rx_ack.await
                    }, if active_wait.is_some() => {
                        let (session_id, _) = active_wait.take().unwrap();
                        match res {
                            Ok(Ok(acked_seq)) => {
                                let ack = MetricAck {
                                    session_id,
                                    acked_seq,
                                };
                                if tx.send(Ok(ack)).await.is_err() {
                                    break;
                                }
                            }
                            Ok(Err(err)) => {
                                let _ = tx.send(Err(map_ingest_err(err))).await;
                                break;
                            }
                            Err(_) => {
                                let _ = tx.send(Err(Status::unavailable("ingest commit cancelled"))).await;
                                break;
                            }
                        }
                    }
                    item = inbound.next(), if !inbound_eof => {
                        let Some(item) = item else {
                            inbound_eof = true;
                            ingest.trigger_flush();
                            continue;
                        };
                        let frame = match item {
                            Ok(f) => f,
                            Err(_) => break,
                        };
                        let session_id = frame.session_id.clone();
                        match ingest.enqueue_frame_for_conn(&node_id, &conn_id_for_ingest, frame) {
                            Ok(EnqueueOutcome::Realtime) => {}
                            Ok(EnqueueOutcome::AlreadyAcked(acked_seq)) => {
                                if active_wait.is_none() && queued_waits.is_empty() {
                                    if tx.send(Ok(MetricAck { session_id, acked_seq })).await.is_err() {
                                        break;
                                    }
                                } else {
                                    let (imm_tx, imm_rx) = oneshot::channel();
                                    let _ = imm_tx.send(Ok(acked_seq));
                                    queued_waits.push_back((session_id, imm_rx));
                                }
                            }
                            Ok(EnqueueOutcome::PendingCommit(ack_rx)) => {
                                queued_waits.push_back((session_id, ack_rx));
                            }
                            Err(err) => {
                                let _ = tx.send(Err(map_ingest_err(err))).await;
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn flow_stream(
        &self,
        request: Request<Streaming<FlowSnapshot>>,
    ) -> Result<Response<FlowStreamAck>, Status> {
        let verified = authenticate_rpc(&self.tokens, request.metadata())?;
        let binding = validate_stream_binding(request.metadata()).map_err(|e| e.into_status())?;
        if binding.node_id != verified.node_id {
            return Err(Status::unauthenticated("x-node-id mismatch"));
        }
        let streams = self.tokens.streams().clone();
        let cancel = streams
            .attach_data_stream(&verified.token_id, &verified.node_id, &binding.conn_id)
            .ok_or_else(|| {
                Status::unauthenticated("x-conn-id is not active for authenticated node/token")
            })?;
        let _guard = DataStreamGuard {
            streams,
            token_id: verified.token_id,
            conn_id: binding.conn_id,
            cancel,
        };

        let mut inbound = request.into_inner();
        let mut count = 0u64;
        let mut bytes = 0u64;
        loop {
            let maybe_item = tokio::select! {
                biased;
                _ = _guard.cancel.cancelled() => {
                    return Err(data_cancel_status(&_guard.cancel));
                }
                item = inbound.next() => item,
            };
            let Some(item) = maybe_item else {
                break;
            };
            let snap = item?;
            validate_flow_snapshot(&snap).map_err(|e| e.into_status())?;
            count += 1;
            bytes += snap.encoded_len() as u64;
            // Strictly in-memory latest snapshot replacement; never persisted to SQLite.
            self.realtime.update_flow_snapshot(&verified.node_id, snap);
        }
        Ok(Response::new(FlowStreamAck {
            received_snapshots: count,
            received_bytes: bytes,
        }))
    }

    async fn cpu_detail_stream(
        &self,
        request: Request<Streaming<CpuDetailSnapshot>>,
    ) -> Result<Response<CpuDetailStreamAck>, Status> {
        let verified = authenticate_rpc(&self.tokens, request.metadata())?;
        let binding = validate_stream_binding(request.metadata()).map_err(|e| e.into_status())?;
        if binding.node_id != verified.node_id {
            return Err(Status::unauthenticated("x-node-id mismatch"));
        }
        let streams = self.tokens.streams().clone();
        let cancel = streams
            .attach_data_stream(&verified.token_id, &verified.node_id, &binding.conn_id)
            .ok_or_else(|| {
                Status::unauthenticated("x-conn-id is not active for authenticated node/token")
            })?;
        let guard = DataStreamGuard {
            streams,
            token_id: verified.token_id,
            conn_id: binding.conn_id,
            cancel,
        };

        let mut inbound = request.into_inner();
        let mut received_snapshots = 0u64;
        loop {
            let item = tokio::select! {
                biased;
                _ = guard.cancel.cancelled() => return Err(data_cancel_status(&guard.cancel)),
                item = inbound.next() => item,
            };
            let Some(snapshot) = item else { break };
            let snapshot = snapshot?;
            if snapshot.cores.len() > pilotd_proto::MAX_CPU_DETAIL_CORES
                || !snapshot
                    .cores
                    .windows(2)
                    .all(|pair| pair[0].cpu < pair[1].cpu)
                || snapshot.cores.iter().any(|core| {
                    [core.utilization_pct, core.softirq_pct, core.iowait_pct]
                        .into_iter()
                        .flatten()
                        .any(|value| !(0.0..=100.0).contains(&value))
                        || [core.net_rx_per_sec, core.net_tx_per_sec]
                            .into_iter()
                            .flatten()
                            .any(|value| !value.is_finite() || value < 0.0)
                })
            {
                return Err(Status::invalid_argument("invalid CPU detail snapshot"));
            }
            if self
                .leases
                .store_cpu_detail(&verified.node_id, &guard.conn_id, snapshot, now_ms())
            {
                received_snapshots = received_snapshots.saturating_add(1);
            }
        }
        Ok(Response::new(CpuDetailStreamAck { received_snapshots }))
    }

    async fn process_stream(
        &self,
        request: Request<Streaming<ProcessResponse>>,
    ) -> Result<Response<Self::ProcessStreamStream>, Status> {
        self.open_snapshot(
            request,
            &self.nodes.process,
            NodeRegistry::supports_process_on,
        )
    }

    async fn dhcp_stream(
        &self,
        request: Request<Streaming<DhcpResponse>>,
    ) -> Result<Response<Self::DhcpStreamStream>, Status> {
        self.open_snapshot(request, &self.nodes.dhcp, NodeRegistry::supports_dhcp_on)
    }

    async fn disk_stream(
        &self,
        request: Request<Streaming<DiskResponse>>,
    ) -> Result<Response<Self::DiskStreamStream>, Status> {
        self.open_snapshot(request, &self.nodes.disk, NodeRegistry::supports_disk_on)
    }

    async fn hardware_assets_stream(
        &self,
        request: Request<Streaming<HardwareAssetsResponse>>,
    ) -> Result<Response<Self::HardwareAssetsStreamStream>, Status> {
        self.open_snapshot(
            request,
            &self.nodes.hardware_assets,
            NodeRegistry::supports_hardware_assets_on,
        )
    }

    async fn ports_stream(
        &self,
        request: Request<Streaming<PortsResponse>>,
    ) -> Result<Response<Self::PortsStreamStream>, Status> {
        self.open_snapshot(request, &self.nodes.ports, NodeRegistry::supports_ports_on)
    }

    async fn packages_stream(
        &self,
        request: Request<Streaming<PackagesResponse>>,
    ) -> Result<Response<Self::PackagesStreamStream>, Status> {
        self.open_snapshot(
            request,
            &self.nodes.packages,
            NodeRegistry::supports_packages_on,
        )
    }

    async fn firewall_stream(
        &self,
        request: Request<Streaming<FirewallResponse>>,
    ) -> Result<Response<Self::FirewallStreamStream>, Status> {
        self.open_snapshot(
            request,
            &self.nodes.firewall,
            NodeRegistry::supports_firewall_on,
        )
    }

    async fn dae_stream(
        &self,
        request: Request<Streaming<DaeResponse>>,
    ) -> Result<Response<Self::DaeStreamStream>, Status> {
        self.open_snapshot(request, &self.nodes.dae, NodeRegistry::supports_dae_on)
    }

    async fn users_stream(
        &self,
        request: Request<Streaming<UsersResponse>>,
    ) -> Result<Response<Self::UsersStreamStream>, Status> {
        self.open_snapshot(request, &self.nodes.users, NodeRegistry::supports_users_on)
    }

    async fn terminal_stream(
        &self,
        request: Request<Streaming<SshFrame>>,
    ) -> Result<Response<Self::TerminalStreamStream>, Status> {
        let (token, guard) = self.bind_data_stream(request.metadata())?;
        let listener = self
            .nodes
            .attach_terminal(&token.node_id, &guard.conn_id)
            .map_err(|error| match error {
                QueryError::Busy => Status::already_exists("terminal stream already attached"),
                _ => Status::permission_denied("terminal not negotiated"),
            })?;
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            let guard = guard;
            tokio::select! {
                biased;
                _ = guard.cancel.cancelled() => (),
                _ = listener.serve(request.into_inner(), tx) => (),
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn shell_stream(
        &self,
        request: Request<Streaming<ShellFrame>>,
    ) -> Result<Response<Self::ShellStreamStream>, Status> {
        let (token, guard) = self.bind_data_stream(request.metadata())?;
        let listener = self
            .nodes
            .attach_shell(&token.node_id, &guard.conn_id)
            .map_err(|error| match error {
                QueryError::Busy => Status::already_exists("shell stream already attached"),
                _ => Status::permission_denied("shell not negotiated"),
            })?;
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            let guard = guard;
            tokio::select! {
                biased;
                _ = guard.cancel.cancelled() => (),
                _ = listener.serve(request.into_inner(), tx) => (),
            }
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn systemd_stream(
        &self,
        request: Request<Streaming<SystemdResponse>>,
    ) -> Result<Response<Self::SystemdStreamStream>, Status> {
        let (token, guard) = self.bind_data_stream(request.metadata())?;
        if !self
            .nodes
            .supports_systemd_on(&token.node_id, &guard.conn_id)
        {
            return Err(Status::failed_precondition(
                "systemd capability was not negotiated",
            ));
        }
        let (mut stream, outgoing) = self
            .nodes
            .systemd
            .attach(guard.conn_id.clone(), guard.cancel.clone())
            .map_err(|error| match error {
                crate::systemd::SystemdError::Busy => {
                    Status::already_exists("systemd stream already connected")
                }
                _ => Status::internal("could not open systemd stream"),
            })?;
        let mut inbound = request.into_inner();
        tokio::spawn(async move {
            let guard = guard;
            let status = loop {
                tokio::select! {
                    biased;
                    _ = guard.cancel.cancelled() => break Some(data_cancel_status(&guard.cancel)),
                    _ = stream.closed_by_client() => break None,
                    result = inbound.message() => match result {
                        Ok(Some(response)) => stream.reply(response),
                        Ok(None) => break None,
                        Err(_) => break Some(Status::invalid_argument("invalid systemd response")),
                    }
                }
            };
            if let Some(status) = status {
                stream.close_with_status(status);
            }
        });
        Ok(Response::new(Box::pin(outgoing)))
    }
}
