//! Each negotiated stream serves only its current control connection.
//! Keep the permit with the blocking read, even on disconnect or timeout.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pilotd_proto::dae::MAX_BYTES;
use pilotd_proto::firewall_limits::{MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES};
use pilotd_proto::v1::{
    DaeResponse, DhcpResponse, DiskResponse, FirewallRequest, FirewallResponse,
    HardwareAssetsResponse, PortsResponse, UsersResponse,
};
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use super::AgentGrpcClient;
use crate::config::{DaeConfig, PolicyConfig};
use crate::source::{dae, dhcp, disk, users};

#[derive(Clone)]
pub(super) struct SnapshotWorker {
    policy: Arc<PolicyConfig>,
    slot: Arc<Semaphore>,
}

impl SnapshotWorker {
    pub(super) fn new(policy: PolicyConfig) -> Self {
        Self {
            policy: Arc::new(policy),
            slot: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) async fn run_hardware(
        self,
        client: AgentGrpcClient,
        conn_id: String,
        scanner: Arc<crate::source::hardware::Scanner>,
    ) {
        self.serve(
            |rx| client.open_hardware_assets_stream(&conn_id, rx),
            |request| request.request_id,
            move |policy, request, now| scanner.read(policy, request.request_id, now),
            |request_id, error| HardwareAssetsResponse {
                request_id,
                error: error.into(),
                ..Default::default()
            },
        )
        .await;
    }

    pub(super) async fn run_packages(
        self,
        client: AgentGrpcClient,
        conn_id: String,
        policy: pilotd_packages::Policy,
    ) {
        use pilotd_proto::v1::PackagesResponse;
        let binding = conn_id.clone();
        self.serve(
            |rx| client.open_packages_stream(&conn_id, rx),
            |r| r.request_id,
            move |_, r, _| {
                let mut reply = PackagesResponse {
                    request_id: r.request_id,
                    ..Default::default()
                };
                match package_response(&binding, policy, r) {
                    Ok(body) => reply.reply_json = body,
                    Err(code) => reply.error = code.into(),
                }
                reply
            },
            |request_id, error| PackagesResponse {
                request_id,
                error: error.into(),
                ..Default::default()
            },
        )
        .await;
    }

    pub(super) async fn run_ports(
        self,
        client: AgentGrpcClient,
        conn_id: String,
        process: crate::config::ProcessConfig,
        systemd: crate::config::SystemdConfig,
    ) {
        let scanner = Arc::new(crate::source::ports::Scanner::default());
        self.serve(
            |rx| client.open_ports_stream(&conn_id, rx),
            |request| request.request_id,
            move |policy, request, now| {
                scanner.read(policy, &process, &systemd, request.request_id, now)
            },
            |request_id, error| PortsResponse {
                request_id,
                error: error.into(),
                ..Default::default()
            },
        )
        .await;
    }

    pub(super) async fn run_disk(self, client: AgentGrpcClient, conn_id: String) {
        self.serve(
            |rx| client.open_disk_stream(&conn_id, rx),
            |request| request.request_id,
            |policy, request, now| {
                let id = request.request_id;
                if policy.allow_disk_query {
                    disk::read_snapshot(id, now)
                } else {
                    DiskResponse {
                        request_id: id,
                        error: "denied".into(),
                        ..Default::default()
                    }
                }
            },
            |request_id, error| DiskResponse {
                request_id,
                error: error.into(),
                ..Default::default()
            },
        )
        .await;
    }

    pub(super) async fn run_dhcp(self, client: AgentGrpcClient, conn_id: String) {
        self.serve(
            |rx| client.open_dhcp_stream(&conn_id, rx),
            |request| request.request_id,
            |policy, request, now| dhcp::read_snapshot(policy, request.request_id, now),
            |request_id, error| DhcpResponse {
                request_id,
                error: error.into(),
                ..Default::default()
            },
        )
        .await;
    }

    pub(super) async fn run_firewall(
        self,
        client: AgentGrpcClient,
        conn_id: String,
        firewall: crate::firewall::Firewall,
    ) {
        self.serve(
            |rx| client.open_firewall_stream(&conn_id, rx),
            |request| request.request_id,
            move |_, request, _| firewall_response(&firewall, request),
            firewall_error,
        )
        .await;
    }

    pub(super) async fn run_dae(self, client: AgentGrpcClient, conn_id: String, config: DaeConfig) {
        self.serve(
            |rx| client.open_dae_stream(&conn_id, rx),
            |request| request.request_id,
            move |_, request, _| match dae_snapshot(&config, &request.view) {
                Ok(snapshot_json) => DaeResponse {
                    request_id: request.request_id,
                    snapshot_json,
                    ..Default::default()
                },
                Err(error) => dae_error(request.request_id, error),
            },
            dae_error,
        )
        .await;
    }

    pub(super) async fn run_users(
        self,
        client: AgentGrpcClient,
        conn_id: String,
        systemd: crate::config::SystemdConfig,
        socket: std::path::PathBuf,
    ) {
        self.serve(
            |rx| client.open_users_stream(&conn_id, rx),
            |request| request.request_id,
            move |policy, request, now| {
                users::read_snapshot(policy, &systemd, &socket, request, now)
            },
            |request_id, error| UsersResponse {
                request_id,
                error: error.into(),
                ..Default::default()
            },
        )
        .await;
    }

    async fn serve<Q: Send + 'static, F, R: Send + 'static>(
        &self,
        open: impl Fn(mpsc::Receiver<R>) -> F,
        request_id: fn(&Q) -> u64,
        read: impl Fn(&PolicyConfig, Q, i64) -> R + Clone + Send + Sync + 'static,
        failure: fn(u64, &str) -> R,
    ) where
        F: std::future::Future<Output = Result<tonic::Streaming<Q>, tonic::Status>> + Send,
    {
        loop {
            let (tx, rx) = mpsc::channel(1);
            match open(rx).await {
                Ok(mut requests) => {
                    let lifetime = CancellationToken::new();
                    let _cancel = lifetime.clone().drop_guard();
                    while let Ok(Some(request)) = requests.message().await {
                        let id = request_id(&request);
                        if id == 0 {
                            break;
                        }
                        let response = if let Ok(permit) = self.slot.clone().try_acquire_owned() {
                            let policy = self.policy.clone();
                            let read = read.clone();
                            let lifetime = lifetime.clone();
                            let mut job = tokio::task::spawn_blocking(move || {
                                let _permit = permit;
                                if lifetime.is_cancelled() {
                                    return failure(id, "unavailable");
                                }
                                let now = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs() as i64;
                                read(&policy, request, now)
                            });
                            let outcome = tokio::select! {
                                biased;
                                _ = tx.closed() => {
                                    job.abort();
                                    break;
                                }
                                result = tokio::time::timeout(Duration::from_secs(8), &mut job) => result,
                            };
                            match outcome {
                                Ok(Ok(response)) => response,
                                Ok(Err(_)) => failure(id, "failed"),
                                Err(_) => {
                                    // Cancellation discards a queued job. A running job
                                    // retains its slot and can still finish on this node.
                                    job.abort();
                                    failure(id, "timeout")
                                }
                            }
                        } else {
                            failure(id, "busy")
                        };
                        if tx.send(response).await.is_err() {
                            break;
                        }
                    }
                }
                Err(error) if error.code() == tonic::Code::Unimplemented => return,
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

fn firewall_response(
    firewall: &crate::firewall::Firewall,
    request: FirewallRequest,
) -> FirewallResponse {
    if request.actor.len() != 43
        || !request
            .actor
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || request.query_json.len() > MAX_REQUEST_BYTES
    {
        return firewall_error(request.request_id, "invalid_request");
    }
    match firewall.handle(&request.actor, &request.query_json) {
        Ok(reply_json) if reply_json.len() <= MAX_RESPONSE_BYTES => FirewallResponse {
            request_id: request.request_id,
            error: String::new(),
            reply_json,
        },
        Ok(_) => firewall_error(request.request_id, "too_large"),
        Err(error) => firewall_error(request.request_id, error),
    }
}

fn firewall_error(request_id: u64, error: &str) -> FirewallResponse {
    FirewallResponse {
        request_id,
        error: error.into(),
        reply_json: Vec::new(),
    }
}

fn dae_snapshot(config: &DaeConfig, view: &str) -> Result<Vec<u8>, &'static str> {
    let snapshot = dae::read(config, view)?;
    if !snapshot.validate(view) {
        return Err("invalid_response");
    }
    let bytes = serde_json::to_vec(&snapshot).map_err(|_| "invalid_response")?;
    if bytes.len() > MAX_BYTES {
        return Err("too_large");
    }
    Ok(bytes)
}

fn dae_error(request_id: u64, error: &str) -> DaeResponse {
    DaeResponse {
        request_id,
        error: error.into(),
        snapshot_json: Vec::new(),
    }
}

fn package_response(
    connection: &str,
    policy: pilotd_packages::Policy,
    r: pilotd_proto::v1::PackagesRequest,
) -> Result<Vec<u8>, &'static str> {
    use pilotd_packages::{Envelope, Request, LIMIT, SOCKET};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let request: Request = serde_json::from_slice(&r.query_json).map_err(|_| "invalid_request")?;
    if !request.valid() || r.actor.len() != 43 {
        return Err("invalid_request");
    }
    if !request.allowed(policy) {
        return Err("denied");
    }
    let mut socket = UnixStream::connect(SOCKET).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "unsupported",
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        _ => "unavailable",
    })?;
    socket
        .set_read_timeout(Some(Duration::from_secs(7)))
        .map_err(|_| "failed")?;
    socket
        .set_write_timeout(Some(Duration::from_secs(1)))
        .map_err(|_| "failed")?;
    let env = Envelope {
        actor: r.actor,
        connection: connection.into(),
        request,
    };
    let bytes = serde_json::to_vec(&env).map_err(|_| "failed")?;
    socket
        .write_all(&bytes)
        .and_then(|_| socket.shutdown(std::net::Shutdown::Write))
        .map_err(|_| "failed")?;
    let mut buf = Vec::new();
    socket
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "timeout")?;
    if buf.is_empty() || buf.len() > LIMIT {
        return Err("failed");
    }
    Ok(buf)
}
