use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::pilotd_service_server::{PilotdService, PilotdServiceServer};
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, ControlPong, ErrorCode, ErrorNotice, FlowSnapshot, FlowStreamAck, HelloAck,
    HubControl, MetricAck, TelemetryFrame,
};
use pilotd_proto::validate::{
    validate_flow_snapshot, validate_hello_req, validate_stream_binding, validate_telemetry_frame,
    ProtocolError,
};
use pilotd_proto::{
    MAX_SUPPORTED_PROTOCOL_VERSION, META_AUTHORIZATION, META_NODE_ID,
    MIN_SUPPORTED_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
use prost::Message;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::metadata::MetadataMap;
use tonic::{Request, Response, Status, Streaming};
use tracing::info;

use crate::auth::{TokenStore, VerifiedToken};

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

#[derive(Clone)]
pub struct PilotdGrpcService {
    tokens: TokenStore,
}

impl PilotdGrpcService {
    pub fn new(tokens: TokenStore) -> Self {
        Self { tokens }
    }

    pub fn into_server(self) -> PilotdServiceServer<Self> {
        PilotdServiceServer::new(self)
    }
}

#[tonic::async_trait]
impl PilotdService for PilotdGrpcService {
    type ControlStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<HubControl, Status>> + Send>>;
    type TelemetryStreamStream =
        Pin<Box<dyn tokio_stream::Stream<Item = Result<MetricAck, Status>> + Send>>;

    async fn control_stream(
        &self,
        request: Request<Streaming<AgentControl>>,
    ) -> Result<Response<Self::ControlStreamStream>, Status> {
        let verified = authenticate_rpc(&self.tokens, request.metadata())?;
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);
        let streams = self.tokens.streams().clone();
        let token_id = verified.token_id;
        let auth_node_id = verified.node_id;

        tokio::spawn(async move {
            let mut active: Option<(String, tokio_util::sync::CancellationToken)> = None;
            loop {
                let maybe_item = if let Some((_, ref cancel)) = active {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            let _ = tx.send(Ok(HubControl {
                                body: Some(HubCtrlBody::Error(ErrorNotice {
                                    code: ErrorCode::TokenRevoked as i32,
                                    message: "node token revoked".into(),
                                    min_supported_protocol_version: MIN_SUPPORTED_PROTOCOL_VERSION,
                                    max_supported_protocol_version: MAX_SUPPORTED_PROTOCOL_VERSION,
                                })),
                            })).await;
                            let _ = tx.send(Err(Status::unauthenticated("token revoked"))).await;
                            break;
                        }
                        item = inbound.next() => item,
                    }
                } else {
                    inbound.next().await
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
                        if let Some((prev, _)) = active.take() {
                            streams.remove_control(&prev);
                        }
                        let entry = streams.register_control(&token_id, &auth_node_id);
                        let conn_id = entry.conn_id.clone();
                        info!(node_id = %auth_node_id, token_id = %token_id, conn_id = %conn_id, "control stream established");
                        active = Some((conn_id.clone(), entry.cancel));
                        let ack = HubControl {
                            body: Some(HubCtrlBody::HelloAck(HelloAck {
                                conn_id,
                                acked_seq: 0,
                                negotiated_in_flight_batches: hello
                                    .max_in_flight_batches
                                    .clamp(1, 32),
                                negotiated_in_flight_bytes: hello
                                    .max_in_flight_bytes
                                    .clamp(64 * 1024, 1024 * 1024),
                                protocol_version: PROTOCOL_VERSION,
                                server_time_ms: now_ms(),
                                resync_required: false,
                            })),
                        };
                        if tx.send(Ok(ack)).await.is_err() {
                            break;
                        }
                    }
                    Some(AgentCtrlBody::Ping(ping)) => {
                        if active.is_none() {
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
                    Some(AgentCtrlBody::ConfigAck(_))
                    | Some(AgentCtrlBody::StatusReport(_))
                    | Some(AgentCtrlBody::LeaseAck(_)) => {
                        if active.is_none() {
                            let _ = tx
                                .send(Err(Status::failed_precondition(
                                    "HelloReq required before control messages",
                                )))
                                .await;
                            break;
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
            if let Some((conn_id, _)) = active {
                streams.remove_control(&conn_id);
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
        let cancel = self
            .tokens
            .streams()
            .attach_data_stream(&verified.token_id, &verified.node_id, &binding.conn_id)
            .ok_or_else(|| {
                Status::unauthenticated("x-conn-id is not active for authenticated node/token")
            })?;

        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);
        tokio::spawn(async move {
            let mut acked_seq = 0u64;
            loop {
                let maybe_item = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        let _ = tx.send(Err(Status::unauthenticated("token revoked"))).await;
                        break;
                    }
                    item = inbound.next() => item,
                };
                let Some(item) = maybe_item else {
                    break;
                };
                let frame = match item {
                    Ok(f) => f,
                    Err(_) => break,
                };
                if let Err(err) = validate_telemetry_frame(&frame) {
                    let _ = tx.send(Err(err.into_status())).await;
                    break;
                }
                let next_seq = match frame.body {
                    Some(TelBody::Batch(b)) => b.seq,
                    Some(TelBody::Gap(g)) => g.last_seq,
                    None => break,
                };
                if next_seq > acked_seq {
                    acked_seq = next_seq;
                }
                let ack = MetricAck {
                    session_id: frame.session_id,
                    acked_seq,
                };
                if tx.send(Ok(ack)).await.is_err() {
                    break;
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
        let cancel = self
            .tokens
            .streams()
            .attach_data_stream(&verified.token_id, &verified.node_id, &binding.conn_id)
            .ok_or_else(|| {
                Status::unauthenticated("x-conn-id is not active for authenticated node/token")
            })?;

        let mut inbound = request.into_inner();
        let mut count = 0u64;
        let mut bytes = 0u64;
        loop {
            let maybe_item = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(Status::unauthenticated("token revoked"));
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
        }
        Ok(Response::new(FlowStreamAck {
            received_snapshots: count,
            received_bytes: bytes,
        }))
    }
}
