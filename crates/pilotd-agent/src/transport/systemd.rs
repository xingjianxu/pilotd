//! Service operations never enter the telemetry queue or survive a connection.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pilotd_proto::v1::{SystemdOperation, SystemdResponse};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::AgentGrpcClient;
use crate::config::AgentConfig;

const MAX_ACTIVE: usize = 4;

#[derive(Clone)]
pub(super) struct ServiceWorker {
    cfg: Arc<AgentConfig>,
    // The permit stays with native calls, even across stream replacement.
    slots: Arc<Semaphore>,
    control: Arc<Semaphore>,
}

impl ServiceWorker {
    pub(super) fn new(cfg: AgentConfig) -> Self {
        Self {
            cfg: Arc::new(cfg),
            slots: Arc::new(Semaphore::new(MAX_ACTIVE)),
            control: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) async fn run(self, mut client: AgentGrpcClient, conn_id: String, system_logs: bool) {
        loop {
            let (tx, rx) = mpsc::channel(2);
            match client.open_systemd_stream(&conn_id, rx).await {
                Ok(requests) => self.serve(requests, tx, system_logs).await,
                Err(e) if e.code() == tonic::Code::Unimplemented => return,
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn serve(
        &self,
        mut requests: tonic::Streaming<pilotd_proto::v1::SystemdRequest>,
        tx: mpsc::Sender<SystemdResponse>,
        system_logs: bool,
    ) {
        let mut running = HashMap::<u64, CancellationToken>::new();
        let lifetime = CancellationToken::new();
        let _guard = lifetime.clone().drop_guard();
        let mut jobs = JoinSet::new();
        loop {
            let request = tokio::select! {
                biased;
                result = jobs.join_next(), if !jobs.is_empty() => {
                    let Some(Ok((id, response))) = result else { return };
                    if running.remove(&id).is_some_and(|c| !c.is_cancelled())
                        && tx.send(response).await.is_err() {
                        return;
                    }
                    continue;
                }
                next = requests.message() => match next {
                    Ok(Some(request)) => request,
                    _ => return,
                },
            };
            let id = request.request_id;
            let op = request.operation();
            if op == SystemdOperation::Cancel {
                if let Some(token) = running.get(&id) {
                    token.cancel();
                }
                continue;
            }
            if !system_logs
                && matches!(
                    op,
                    SystemdOperation::SystemLogs | SystemdOperation::SystemFollow
                )
            {
                if tx
                    .send(SystemdResponse {
                        request_id: id,
                        error: "unsupported".into(),
                        ..Default::default()
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                continue;
            }
            if running.contains_key(&id) {
                continue;
            }
            let control = matches!(op, SystemdOperation::Start | SystemdOperation::Stop);
            let exclusive = control
                .then(|| self.control.clone().try_acquire_owned())
                .transpose();
            let (Ok(permit), Ok(action_guard)) =
                (self.slots.clone().try_acquire_owned(), exclusive)
            else {
                if tx
                    .send(SystemdResponse {
                        request_id: id,
                        error: "busy".into(),
                        ..Default::default()
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                continue;
            };
            let cfg = self.cfg.clone();
            let token = lifetime.child_token();
            running.insert(id, token.clone());
            jobs.spawn_blocking(move || {
                let _permits = (permit, action_guard);
                if token.is_cancelled() {
                    return (id, SystemdResponse::default());
                }
                (id, crate::systemd::execute(&cfg, &request))
            });
        }
    }
}
