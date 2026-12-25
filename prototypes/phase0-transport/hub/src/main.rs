use std::collections::HashMap;
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::http::Version;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use pilotd_proto_p0::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto_p0::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto_p0::v1::pilotd_service_server::{PilotdService, PilotdServiceServer};
use pilotd_proto_p0::v1::{
    AgentControl, ControlPong, FlowSnapshot, FlowStreamAck, HelloAck, HubControl, MetricAck,
    TelemetryFrame,
};
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, IsCa, KeyPair, SanType};
use ring::digest::{digest, SHA256};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::version::TLS13;
use rustls::ServerConfig;
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_stream::wrappers::{ReceiverStream, UnixListenerStream};
use tokio_stream::StreamExt;
use tonic::service::Routes;
use tonic::{Request, Response, Status, Streaming};
use tower::Service;

#[derive(Clone)]
struct HubState {
    tokens: Arc<HashMap<String, [u8; 32]>>,
    conn_seq: Arc<AtomicU64>,
    keepalive_secs: u64,
    keepalive_timeout_secs: u64,
}

fn sha256_bytes(s: &str) -> [u8; 32] {
    let d = digest(&SHA256, s.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

impl HubState {
    fn verify_request<T>(&self, req: &Request<T>) -> Result<String, Status> {
        let node_id = req
            .metadata()
            .get("x-node-id")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Status::unauthenticated("missing x-node-id"))?;
        let auth = req
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Status::unauthenticated("missing authorization"))?;
        let token = auth
            .strip_prefix("Bearer ")
            .ok_or_else(|| Status::unauthenticated("invalid authorization scheme"))?;
        let expected = self
            .tokens
            .get(node_id)
            .ok_or_else(|| Status::unauthenticated("unknown node_id"))?;
        if sha256_bytes(token) != *expected {
            return Err(Status::unauthenticated("invalid token"));
        }
        Ok(node_id.to_string())
    }
}

#[derive(Clone)]
struct PilotdSvc {
    state: HubState,
}

#[tonic::async_trait]
impl PilotdService for PilotdSvc {
    type ControlStreamStream = Pin<Box<dyn tokio_stream::Stream<Item = Result<HubControl, Status>> + Send>>;
    type TelemetryStreamStream = Pin<Box<dyn tokio_stream::Stream<Item = Result<MetricAck, Status>> + Send>>;

    async fn control_stream(
        &self,
        request: Request<Streaming<AgentControl>>,
    ) -> Result<Response<Self::ControlStreamStream>, Status> {
        let _node_id = self.state.verify_request(&request)?;
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);
        let conn_seq = self.state.conn_seq.clone();

        tokio::spawn(async move {
            while let Some(item) = inbound.next().await {
                let msg = match item {
                    Ok(m) => m,
                    Err(_) => break,
                };
                match msg.body {
                    Some(AgentCtrlBody::Hello(hello)) => {
                        let cid = conn_seq.fetch_add(1, Ordering::Relaxed) + 1;
                        let resp = HubControl {
                            body: Some(HubCtrlBody::HelloAck(HelloAck {
                                conn_id: format!("{}-{}", hello.node_id, cid),
                                acked_seq: 0,
                            })),
                        };
                        if tx.send(Ok(resp)).await.is_err() {
                            break;
                        }
                    }
                    Some(AgentCtrlBody::Ping(ping)) => {
                        let resp = HubControl {
                            body: Some(HubCtrlBody::Pong(ControlPong {
                                id: ping.id,
                                sent_ns: ping.sent_ns,
                                server_ns: now_ns(),
                            })),
                        };
                        if tx.send(Ok(resp)).await.is_err() {
                            break;
                        }
                    }
                    None => {}
                }
            }
        });

        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn telemetry_stream(
        &self,
        request: Request<Streaming<TelemetryFrame>>,
    ) -> Result<Response<Self::TelemetryStreamStream>, Status> {
        let _node_id = self.state.verify_request(&request)?;
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel(32);

        tokio::spawn(async move {
            while let Some(item) = inbound.next().await {
                let frame = match item {
                    Ok(f) => f,
                    Err(_) => break,
                };
                let ack = MetricAck {
                    session_id: frame.session_id,
                    acked_seq: frame.seq,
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
        let _node_id = self.state.verify_request(&request)?;
        let mut inbound = request.into_inner();
        let mut count = 0u64;
        let mut bytes = 0u64;
        while let Some(item) = inbound.next().await {
            let snap = item?;
            count += 1;
            bytes += snap.payload.len() as u64;
        }
        Ok(Response::new(FlowStreamAck {
            received_snapshots: count,
            received_bytes: bytes,
        }))
    }
}

async fn healthz(version: Version) -> impl IntoResponse {
    let ver = match version {
        Version::HTTP_11 => "HTTP/1.1",
        Version::HTTP_2 => "HTTP/2",
        _ => "other",
    };
    Json(serde_json::json!({ "ok": true, "proto": ver }))
}

async fn ws_handler(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(handle_ws)
}

async fn handle_ws(mut socket: WebSocket) {
    while let Some(Ok(msg)) = socket.recv().await {
        match msg {
            WsMessage::Text(text) => {
                let reply = if let Some(rest) = text.strip_prefix("ping:") {
                    format!("pong:{rest}")
                } else {
                    format!("echo:{text}")
                };
                if socket.send(WsMessage::Text(reply.into())).await.is_err() {
                    break;
                }
            }
            WsMessage::Ping(data) => {
                if socket.send(WsMessage::Pong(data)).await.is_err() {
                    break;
                }
            }
            WsMessage::Close(_) => break,
            _ => {}
        }
    }
}

#[derive(Clone)]
struct MuxService {
    http: Router,
    grpc: Router,
}

impl Service<hyper::Request<Incoming>> for MuxService {
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: hyper::Request<Incoming>) -> Self::Future {
        let is_grpc = req
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.starts_with("application/grpc"))
            .unwrap_or(false)
            && req.uri().path().starts_with("/pilotd.v1.PilotdService/");

        if is_grpc {
            let mut grpc = self.grpc.clone();
            Box::pin(async move {
                let (parts, body) = req.into_parts();
                let axum_req = axum::http::Request::from_parts(parts, axum::body::Body::new(body));
                let res = Service::call(&mut grpc, axum_req).await;
                match res {
                    Ok(r) => Ok(r.into_response()),
                    Err(e) => match e {},
                }
            })
        } else {
            let mut http_svc = self.http.clone();
            Box::pin(async move {
                let (parts, body) = req.into_parts();
                let axum_req = axum::http::Request::from_parts(parts, axum::body::Body::new(body));
                let res = Service::call(&mut http_svc, axum_req).await;
                match res {
                    Ok(r) => Ok(r),
                    Err(e) => match e {},
                }
            })
        }
    }
}

fn generate_certs(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all(dir)?;

    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut ca_dn = DistinguishedName::new();
    ca_dn.push(rcgen::DnType::CommonName, "pilotd-p0-ca");
    ca_params.distinguished_name = ca_dn;
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    let mut srv_params = CertificateParams::new(vec![
        "localhost".into(),
        "hub.pilotd.test".into(),
    ])?;
    srv_params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse()?));
    let mut srv_dn = DistinguishedName::new();
    srv_dn.push(rcgen::DnType::CommonName, "hub.pilotd.test");
    srv_params.distinguished_name = srv_dn;
    let srv_key = KeyPair::generate()?;
    let srv_cert = srv_params.signed_by(&srv_key, &ca_cert, &ca_key)?;

    let mut wrong_ca_params = CertificateParams::default();
    wrong_ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let mut wrong_dn = DistinguishedName::new();
    wrong_dn.push(rcgen::DnType::CommonName, "pilotd-p0-wrong-ca");
    wrong_ca_params.distinguished_name = wrong_dn;
    let wrong_ca_key = KeyPair::generate()?;
    let wrong_ca_cert = wrong_ca_params.self_signed(&wrong_ca_key)?;

    fs::write(dir.join("ca.pem"), ca_cert.pem())?;
    fs::write(dir.join("server.pem"), srv_cert.pem())?;
    fs::write(dir.join("server.key"), srv_key.serialize_pem())?;
    fs::write(dir.join("wrong-ca.pem"), wrong_ca_cert.pem())?;
    Ok(())
}

fn load_tls_config(cert_path: &Path, key_path: &Path) -> Result<ServerConfig, Box<dyn std::error::Error>> {
    let cert_bytes = fs::read(cert_path)?;
    let key_bytes = fs::read(key_path)?;
    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut cert_bytes.as_slice()).collect::<Result<_, _>>()?;
    let key: PrivateKeyDer<'static> =
        rustls_pemfile::private_key(&mut key_bytes.as_slice())?
            .ok_or("no private key found")?;
    let mut cfg = ServerConfig::builder_with_protocol_versions(&[&TLS13])
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(cfg)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    let mut gen_certs_dir: Option<PathBuf> = None;
    let mut listen_addr: Option<SocketAddr> = None;
    let mut uds_path: Option<PathBuf> = None;
    let mut cert_path: Option<PathBuf> = None;
    let mut key_path: Option<PathBuf> = None;
    let mut node_tokens: HashMap<String, [u8; 32]> = HashMap::new();
    let mut keepalive_secs = 20u64;
    let mut keepalive_timeout_secs = 45u64;

    while i < args.len() {
        match args[i].as_str() {
            "--gen-certs" => {
                i += 1;
                gen_certs_dir = Some(PathBuf::from(&args[i]));
            }
            "--listen" => {
                i += 1;
                listen_addr = Some(args[i].parse()?);
            }
            "--uds" => {
                i += 1;
                uds_path = Some(PathBuf::from(&args[i]));
            }
            "--cert" => {
                i += 1;
                cert_path = Some(PathBuf::from(&args[i]));
            }
            "--key" => {
                i += 1;
                key_path = Some(PathBuf::from(&args[i]));
            }
            "--token" => {
                i += 1;
                let (node, tok) = args[i]
                    .split_once('=')
                    .ok_or("--token expects node_id=token")?;
                node_tokens.insert(node.to_string(), sha256_bytes(tok));
            }
            "--keepalive-secs" => {
                i += 1;
                keepalive_secs = args[i].parse()?;
            }
            "--keepalive-timeout-secs" => {
                i += 1;
                keepalive_timeout_secs = args[i].parse()?;
            }
            other => return Err(format!("unknown arg: {other}").into()),
        }
        i += 1;
    }

    if let Some(dir) = gen_certs_dir {
        generate_certs(&dir)?;
        println!("generated certs in {}", dir.display());
        return Ok(());
    }

    let state = HubState {
        tokens: Arc::new(node_tokens),
        conn_seq: Arc::new(AtomicU64::new(0)),
        keepalive_secs,
        keepalive_timeout_secs,
    };

    let uds_state = state.clone();
    let uds_task = if let Some(path) = uds_path {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o660))?;
        let uds_stream = UnixListenerStream::new(listener);
        let svc = PilotdServiceServer::new(PilotdSvc { state: uds_state });
        Some(tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .http2_keepalive_interval(Some(Duration::from_secs(keepalive_secs)))
                .http2_keepalive_timeout(Some(Duration::from_secs(keepalive_timeout_secs)))
                .add_service(svc)
                .serve_with_incoming(uds_stream)
                .await;
        }))
    } else {
        None
    };

    if let Some(addr) = listen_addr {
        let tls_cfg = load_tls_config(
            cert_path.as_deref().ok_or("--cert required with --listen")?,
            key_path.as_deref().ok_or("--key required with --listen")?,
        )?;
        let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
        let tcp = TcpListener::bind(addr).await?;
        eprintln!("READY tls={} keepalive={}s/{}s", addr, state.keepalive_secs, state.keepalive_timeout_secs);

        let http_router = Router::new()
            .route("/healthz", get(healthz))
            .route("/ws", get(ws_handler));

        let grpc_routes = Routes::new(PilotdServiceServer::new(PilotdSvc {
            state: state.clone(),
        }))
        .into_axum_router();

        let mux = MuxService {
            http: http_router,
            grpc: grpc_routes,
        };

        let ka = Duration::from_secs(state.keepalive_secs);
        let ka_to = Duration::from_secs(state.keepalive_timeout_secs);

        loop {
            tokio::select! {
                accepted = tcp.accept() => {
                    let (stream, _peer) = accepted?;
                    let acceptor = acceptor.clone();
                    let mux = mux.clone();
                    tokio::spawn(async move {
                        let tls_stream = match acceptor.accept(stream).await {
                            Ok(s) => s,
                            Err(_) => return,
                        };
                        let io = TokioIo::new(tls_stream);
                        let mut builder = AutoBuilder::new(TokioExecutor::new());
                        builder
                            .http2()
                            .timer(TokioTimer::new())
                            .keep_alive_interval(Some(ka))
                            .keep_alive_timeout(ka_to);
                        let _ = builder
                            .serve_connection_with_upgrades(io, TowerToHyperService::new(mux))
                            .await;
                    });
                }
                _ = tokio::signal::ctrl_c() => break,
            }
        }
    } else if uds_task.is_some() {
        eprintln!("READY uds-only");
        let _ = tokio::signal::ctrl_c().await;
    }

    if let Some(t) = uds_task {
        t.abort();
    }
    Ok(())
}
