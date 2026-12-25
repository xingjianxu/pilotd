use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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
    MAX_SUPPORTED_PROTOCOL_VERSION, MIN_SUPPORTED_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
use prost::Message;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::{Request, Response, Status, Streaming};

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

#[derive(Clone, Default)]
pub struct ConnectionRegistry {
    seq: Arc<AtomicU64>,
    active: Arc<Mutex<HashMap<String, String>>>,
}

impl ConnectionRegistry {
    pub fn register(&self, node_id: &str) -> String {
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let conn_id = format!("{node_id}-{id}");
        if let Ok(mut guard) = self.active.lock() {
            guard.insert(conn_id.clone(), node_id.to_string());
        }
        conn_id
    }

    pub fn verify_binding(&self, node_id: &str, conn_id: &str) -> bool {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.get(conn_id).map(|n| n == node_id))
            .unwrap_or(false)
    }

    pub fn remove(&self, conn_id: &str) {
        if let Ok(mut guard) = self.active.lock() {
            guard.remove(conn_id);
        }
    }
}

#[derive(Clone, Default)]
pub struct PilotdGrpcService {
    connections: ConnectionRegistry,
}

impl PilotdGrpcService {
    pub fn new(connections: ConnectionRegistry) -> Self {
        Self { connections }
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
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);
        let connections = self.connections.clone();

        tokio::spawn(async move {
            let mut active_conn_id: Option<String> = None;
            while let Some(item) = inbound.next().await {
                let msg = match item {
                    Ok(m) => m,
                    Err(_) => break,
                };
                match msg.body {
                    Some(AgentCtrlBody::Hello(hello)) => {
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
                        if let Some(prev) = active_conn_id.take() {
                            connections.remove(&prev);
                        }
                        let conn_id = connections.register(&hello.node_id);
                        active_conn_id = Some(conn_id.clone());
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
                    | Some(AgentCtrlBody::LeaseAck(_)) => {}
                    None => {
                        let _ = tx
                            .send(Err(Status::invalid_argument("empty AgentControl body")))
                            .await;
                        break;
                    }
                }
            }
            if let Some(conn_id) = active_conn_id {
                connections.remove(&conn_id);
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn telemetry_stream(
        &self,
        request: Request<Streaming<TelemetryFrame>>,
    ) -> Result<Response<Self::TelemetryStreamStream>, Status> {
        let binding = validate_stream_binding(request.metadata()).map_err(|e| e.into_status())?;
        if !self
            .connections
            .verify_binding(&binding.node_id, &binding.conn_id)
        {
            return Err(Status::unauthenticated(
                "x-conn-id is not active for x-node-id",
            ));
        }
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);

        tokio::spawn(async move {
            let mut acked_seq = 0u64;
            while let Some(item) = inbound.next().await {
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
        let binding = validate_stream_binding(request.metadata()).map_err(|e| e.into_status())?;
        if !self
            .connections
            .verify_binding(&binding.node_id, &binding.conn_id)
        {
            return Err(Status::unauthenticated(
                "x-conn-id is not active for x-node-id",
            ));
        }
        let mut inbound = request.into_inner();
        let mut count = 0u64;
        let mut bytes = 0u64;
        while let Some(item) = inbound.next().await {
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
