//! Connection-scoped, pull-only process snapshots. There is no periodic scan.
use super::runner::TransportStatus;
use crate::scheduler::SchedulerHandle;
use crate::source::diagnostics::Diagnostics;
use crate::source::process::ProcessDir;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotd_proto::v1::{ProcessRequest, ProcessResponse};
use pilotd_proto::MAX_PROCESS_FRAME;
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use super::AgentGrpcClient;
use crate::config::AgentConfig;
use crate::source::process::Scanner;
use crate::source::process_actions::Actions;
use crate::source::process_detail::{Details, InspectionLimits};

type Sample = Result<Vec<u8>, &'static str>;

#[derive(Clone)]
pub(super) struct ProcessWorker {
    cfg: Arc<AgentConfig>,
    slot: Arc<Semaphore>,
    status: Arc<Mutex<TransportStatus>>,
    scheduler: Option<SchedulerHandle>,
    // The manual inspection cooldown must survive idle expiry and reconnect.
    inspection_limits: Arc<InspectionLimits>,
}

// Keep a bounded baseline across ordinary 5–10 second refreshes. Timers
// only discard idle data, they never initiate another read.
const IDLE: Duration = Duration::from_secs(15);

#[derive(Default)]
struct View {
    scanner: Scanner,
    latest: Option<(Instant, Sample)>,
    io_requested: Option<Instant>,
    diagnostics: Diagnostics,
    agent_frame: Option<(Instant, Value, bool)>,
    details: Details,
    actions: Actions,
}

impl View {
    fn expire(&mut self) {
        if self
            .latest
            .as_ref()
            .is_some_and(|(at, ..)| at.elapsed() >= IDLE)
        {
            self.scanner = Scanner::default();
            self.latest = None;
            self.io_requested = None;
        }
        if self
            .agent_frame
            .as_ref()
            .is_some_and(|(at, ..)| at.elapsed() >= IDLE)
        {
            self.agent_frame = None;
            self.diagnostics = Diagnostics::default();
        }
        self.details.expire();
        self.actions.expire();
    }

    fn next_expiry(&self) -> Option<Instant> {
        self.latest
            .iter()
            .map(|(at, ..)| *at + IDLE)
            .chain(self.agent_frame.iter().map(|(at, ..)| *at + IDLE))
            .chain(self.details.next_expiry())
            .chain(self.actions.next_expiry())
            .min()
    }

    fn agent(&mut self, worker: &ProcessWorker, req: &ProcessRequest) -> Sample {
        let cfg = &worker.cfg;
        if !cfg.process.allow_agent_diagnostics
            || cfg.systemd.excluded("pilotd-agent.service")
            || (!cfg.systemd.exclude.is_empty()
                && !ProcessDir::open(std::process::id())
                    .and_then(|dir| dir.placement(&cfg.systemd))
                    .is_ok_and(|p| !p.excluded))
        {
            return Err("denied");
        }
        if req.inspect {
            let value = Diagnostics::inspect(cfg, &worker.inspection_limits)?;
            return serde_json::to_vec(&value).map_err(|_| "failed");
        }
        let interval = Duration::from_millis(cfg.process.min_interval_ms);
        if let Some((at, value, expanded)) = &mut self.agent_frame {
            if at.elapsed() < interval {
                if req.threads && !*expanded {
                    self.diagnostics.add_threads(value);
                    *expanded = true;
                }
                return serde_json::to_vec(value).map_err(|_| "failed");
            }
        }
        let start = Instant::now();
        let status = worker.status.lock().map_err(|_| "failed")?.clone();
        let mut value =
            self.diagnostics
                .sample(cfg, &status, worker.scheduler.as_ref(), req.threads)?;
        // Only report metadata from an existing list. Never trigger a scan.
        if let Some((_, Ok(bytes))) = &self.latest {
            #[derive(serde::Deserialize, serde::Serialize)]
            struct Scan {
                sampled_at_ms: u64,
                scan_ms: f64,
                scanned: usize,
                incomplete: bool,
                truncated: bool,
            }
            if let Ok(scan) = serde_json::from_slice::<Scan>(bytes) {
                value["list_scan"] = serde_json::json!(scan);
            }
        }
        let bytes = serde_json::to_vec(&value).map_err(|_| "failed")?;
        self.agent_frame = Some((start, value, req.threads));
        Ok(bytes)
    }

    fn read(&mut self, cfg: &AgentConfig, req: &ProcessRequest) -> Sample {
        let policy = &cfg.process;
        if matches!(req.scope.as_str(), "detail" | "threads" | "memory" | "fds") {
            return self
                .details
                .sample(cfg, req.pid, req.start_ticks, &req.scope);
        }
        if req.scope != "list" {
            return Err("unsupported");
        }
        if !policy.allow_list {
            return Err("denied");
        }
        // Fold requests for optional columns into the next shared scan.
        // A second reader must not cause a second scan or starve I/O users.
        if req.io && policy.allow_io_table {
            self.io_requested = Some(Instant::now());
        }
        let want_io = self.io_requested.is_some_and(|at| at.elapsed() < IDLE);
        if let Some((at, previous)) = &self.latest {
            let interval = policy.min_interval_ms.max(self.scanner.interval_ms());
            if at.elapsed() < Duration::from_millis(interval) {
                return previous.clone();
            }
        }
        let now = Instant::now();
        let frame = self.scanner.scan(policy, &cfg.systemd, want_io);
        self.latest = Some((now, frame.clone()));
        frame
    }
}

impl ProcessWorker {
    pub(super) fn new(
        cfg: AgentConfig,
        status: Arc<Mutex<TransportStatus>>,
        scheduler: Option<SchedulerHandle>,
    ) -> Self {
        Self {
            cfg: Arc::new(cfg),
            status,
            scheduler,
            slot: Arc::new(Semaphore::new(1)),
            inspection_limits: Arc::default(),
        }
    }

    fn new_view(&self) -> View {
        View {
            details: Details::with_limits(self.inspection_limits.clone()),
            ..View::default()
        }
    }

    pub(super) async fn run(self, client: AgentGrpcClient, conn_id: String) {
        loop {
            let (tx, rx) = mpsc::channel(1);
            match client.open_process_stream(&conn_id, rx).await {
                Ok(mut requests) => {
                    let mut view = self.new_view();
                    let connection = CancellationToken::new();
                    let _cancel_connection = connection.clone().drop_guard();
                    loop {
                        let wait = async {
                            match view.next_expiry() {
                                Some(at) => tokio::time::sleep_until(at.into()).await,
                                None => std::future::pending().await,
                            }
                        };
                        let request = tokio::select! {
                            _ = wait => {view.expire(); continue;},
                            result = requests.message() => match result {
                                Ok(Some(req)) if req.request_id != 0 => req,
                                _ => break,
                            }
                        };
                        let request_id = request.request_id;
                        let observe = request.scope == "agent" && !request.inspect;
                        // A cancelled or timed-out task still owns the permit until the
                        // blocking syscall exits, including across reconnects.
                        let sample = if let Ok(permit) = self.slot.clone().try_acquire_owned() {
                            let worker = self.clone();
                            let cancel = connection.child_token();
                            let _cancel_request = cancel.clone().drop_guard();
                            let job = tokio::task::spawn_blocking(move || {
                                let _permit = permit;
                                view.expire();
                                let sample = if matches!(
                                    request.scope.as_str(),
                                    "permissions" | "prepare" | "commit" | "observe" | "cancel"
                                ) {
                                    view.actions
                                        .handle(&worker.cfg, &request, &cancel)
                                        .and_then(|value| {
                                            serde_json::to_vec(&value).map_err(|_| "failed")
                                        })
                                } else if request.scope == "agent" {
                                    view.agent(&worker, &request)
                                } else {
                                    view.read(&worker.cfg, &request)
                                };
                                (view, sample)
                            });
                            match tokio::time::timeout(Duration::from_secs(6), job).await {
                                Ok(Ok((next, sample))) => {
                                    view = next;
                                    sample
                                }
                                _ => {
                                    view = self.new_view();
                                    Err("timeout")
                                }
                            }
                        } else {
                            Err("busy")
                        };
                        let mut response = ProcessResponse {
                            request_id,
                            ..Default::default()
                        };
                        match sample {
                            Ok(bytes) if bytes.len() <= MAX_PROCESS_FRAME - 32 => {
                                // Only the connected async task can renew the lease. Blocking
                                // jobs may outlive cancellation or the response deadline.
                                if observe {
                                    if let Some(scheduler) = &self.scheduler {
                                        scheduler.refresh_diagnostics();
                                    }
                                }
                                response.snapshot_json = bytes
                            }
                            Ok(_) => response.error = "failed".into(),
                            Err(code) => response.error = code.into(),
                        }
                        if tx.send(response).await.is_err() {
                            break;
                        }
                    }
                }
                Err(e) if e.code() == tonic::Code::Unimplemented => return,
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AgentConfig {
        toml::from_str(
            r#"[node]
node_id = "test"
[hub]
transport = "uds"
uds_path = "/run/pilotd/hub.sock""#,
        )
        .unwrap()
    }

    #[test]
    fn diagnostics_are_independent_and_respect_local_exclusions() {
        let req = ProcessRequest {
            scope: "agent".into(),
            ..Default::default()
        };
        let worker = |cfg| ProcessWorker::new(cfg, Default::default(), None);
        let mut view = View::default();
        let mut cfg = config();
        cfg.process.allow_list = false;
        cfg.process.allow_memory_inspect = false;
        cfg.process.allow_fd_summary = false;
        let agent = worker(cfg.clone());
        let frame = view.agent(&agent, &req).unwrap();
        assert_eq!(view.agent(&agent, &req).unwrap(), frame);
        assert!(view.latest.is_none());
        assert_eq!(
            view.agent(
                &agent,
                &ProcessRequest {
                    inspect: true,
                    ..req.clone()
                }
            ),
            Err("denied")
        );
        cfg.process.allow_agent_diagnostics = false;
        assert_eq!(view.agent(&worker(cfg.clone()), &req), Err("denied"));
        cfg.process.allow_agent_diagnostics = true;
        cfg.systemd.exclude.push("pilotd-agent.service".into());
        assert_eq!(view.agent(&worker(cfg), &req), Err("denied"));
        view.agent_frame.as_mut().unwrap().0 -= IDLE;
        view.expire();
        assert!(view.next_expiry().is_none());
    }

    #[test]
    fn rejects_disabled_list_and_invalid_local_limits() {
        let mut cfg = config();
        let mut view = View::default();
        let request = ProcessRequest {
            scope: "list".into(),
            ..Default::default()
        };
        cfg.process.allow_list = false;
        assert_eq!(view.read(&cfg, &request), Err("denied"));
        assert!(view.next_expiry().is_none());
        cfg.validate(true).unwrap();
        cfg.process.min_interval_ms = 999;
        assert!(cfg.validate(true).is_err());
        cfg.process.min_interval_ms = 1000;
        cfg.process.max_rows = 2001;
        assert!(cfg.validate(true).is_err());
    }

    #[test]
    fn different_column_sets_share_a_scan_and_expire_without_a_reader() {
        let cfg = config();
        let mut view = View {
            latest: Some((Instant::now(), Ok(vec![1]))),
            ..Default::default()
        };
        for io in [true, false] {
            let req = ProcessRequest {
                scope: "list".into(),
                io,
                ..Default::default()
            };
            assert_eq!(view.read(&cfg, &req), Ok(vec![1]));
        }
        assert!(view.io_requested.is_some());
        view.latest.as_mut().unwrap().0 -= IDLE;
        view.expire();
        assert!(view.latest.is_none());
        assert!(view.io_requested.is_none());
        assert!(view.next_expiry().is_none());
    }
}
