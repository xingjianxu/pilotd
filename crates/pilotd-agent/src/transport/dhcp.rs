//! A DHCP request reads one local snapshot and lives only on its control connection.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::{DhcpRequest, DhcpResponse};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;

use super::AgentGrpcClient;
use crate::config::PolicyConfig;
use crate::source::dhcp::read_snapshot;

#[derive(Clone)]
pub(super) struct DhcpWorker {
    policy: Arc<PolicyConfig>,
    // Keep the permit with the file read if the connection closes during the read.
    slot: Arc<Semaphore>,
}

impl DhcpWorker {
    pub(super) fn new(policy: PolicyConfig) -> Self {
        Self {
            policy: Arc::new(policy),
            slot: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) async fn run(self, mut client: AgentGrpcClient, conn_id: String) {
        loop {
            let (tx, rx) = mpsc::channel(1);
            match client.open_dhcp_stream(&conn_id, rx).await {
                Ok(requests) => self.serve(requests, tx).await,
                Err(error) if error.code() == tonic::Code::Unimplemented => return,
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn serve(
        &self,
        mut requests: tonic::Streaming<DhcpRequest>,
        tx: mpsc::Sender<DhcpResponse>,
    ) {
        while let Ok(Some(request)) = requests.message().await {
            let id = request.request_id;
            if id == 0 || tx.send(self.query(id).await).await.is_err() {
                return;
            }
        }
    }

    async fn query(&self, request_id: u64) -> DhcpResponse {
        let Ok(permit) = self.slot.clone().try_acquire_owned() else {
            return error_response(request_id, "busy");
        };
        let policy = self.policy.clone();
        let mut jobs = JoinSet::new();
        jobs.spawn_blocking(move || {
            let _permit = permit;
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|d| d.as_secs().try_into().ok())
                .unwrap_or(0);
            read_snapshot(&policy, request_id, now_secs)
        });
        match jobs.join_next().await {
            Some(Ok(response)) => response,
            _ => error_response(request_id, "failed"),
        }
    }
}

fn error_response(request_id: u64, error: &str) -> DhcpResponse {
    DhcpResponse {
        request_id,
        error: error.into(),
        ..Default::default()
    }
}
