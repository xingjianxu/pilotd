//! Each negotiated stream serves only its current control connection.
//! Keep the permit with the blocking read, even on disconnect or timeout.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{
    DhcpResponse, DiskResponse, HardwareAssetsResponse, PortsResponse, UsersResponse,
};
use tokio::sync::{mpsc, Semaphore};

use super::AgentGrpcClient;
use crate::config::PolicyConfig;
use crate::source::{dhcp, disk, users};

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
                    while let Ok(Some(request)) = requests.message().await {
                        let id = request_id(&request);
                        if id == 0 {
                            break;
                        }
                        let response = if let Ok(permit) = self.slot.clone().try_acquire_owned() {
                            let policy = self.policy.clone();
                            let read = read.clone();
                            let job = tokio::task::spawn_blocking(move || {
                                let _permit = permit;
                                let now = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs() as i64;
                                read(&policy, request, now)
                            });
                            match tokio::time::timeout(Duration::from_secs(8), job).await {
                                Ok(Ok(response)) => response,
                                Ok(Err(_)) => failure(id, "failed"),
                                Err(_) => failure(id, "timeout"),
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
