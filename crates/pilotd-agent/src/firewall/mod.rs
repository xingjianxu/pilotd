//! On-demand nftables access. Local policy is fixed for the Agent lifetime.
//! The management worker lives outside the Hub connection/reconnect loop.
mod logs;
mod manager;
mod nft;

use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

use crate::config::AgentConfig;
use manager::Manager;
#[doc(hidden)]
pub use nft::worker_main;

type Reply<T> = Result<T, &'static str>;

#[derive(Clone)]
pub(crate) struct Firewall {
    allowed: bool,
    reads: Arc<Mutex<ReadBudget>>,
    prefixes: Arc<[String]>,
    control: Option<Arc<Control>>,
    management_enabled: bool,
}

#[derive(Serialize)]
struct Snapshot {
    collected_at_secs: u64,
    ruleset: Value,
    logs: logs::Report,
    management: Option<Value>,
}

// Bound expensive ruleset dumps even if the Hub issues back-to-back reads.
// Keep this budget across reconnects. Writes, especially rollback, never consume it.
#[derive(Default)]
struct ReadBudget {
    next: Option<Instant>,
}

impl ReadBudget {
    fn take(&mut self, now: Instant) -> Reply<()> {
        let next = self.next.unwrap_or(now).max(now);
        if next.duration_since(now) > Duration::from_secs(5) {
            return Err("busy");
        }
        self.next = Some(next + Duration::from_secs(1));
        Ok(())
    }
}

impl Firewall {
    pub(crate) fn new(cfg: &AgentConfig) -> Self {
        let policy = &cfg.policy;
        let allowed = policy.allow_firewall;
        let management_enabled = allowed && policy.allow_firewall_management;
        let prefixes = if allowed && policy.allow_firewall_logs && cfg.systemd.system_logs_enabled {
            Arc::from(policy.firewall_log_prefixes.as_slice())
        } else {
            Arc::from([])
        };
        let dir = cfg.node.state_dir.join("firewall");
        // On a policy change we must still resolve unconfirmed writes from
        // the previous process. Never load a confirmed plan while disabled.
        let control = if management_enabled || dir.is_dir() {
            Control::start(dir, management_enabled).map(Arc::new)
        } else {
            None
        };
        Self {
            allowed,
            reads: Arc::default(),
            prefixes,
            control,
            management_enabled,
        }
    }

    pub(crate) fn handle(&self, actor: &str, query: &[u8]) -> Reply<Vec<u8>> {
        if !self.allowed {
            return Err("denied");
        }
        if query == br#"{"action":"snapshot"}"# {
            self.reads
                .lock()
                .map_err(|_| "failed")?
                .take(Instant::now())?;
            let ruleset = nft::snapshot()?;
            let collected_at_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let logs = logs::rankings(&self.prefixes, collected_at_secs);
            let management = self.management_enabled.then(|| {
                self.control
                    .as_ref()
                    .ok_or("unavailable")
                    .and_then(|worker| worker.request(None))
                    .unwrap_or_else(|error| serde_json::json!({"enabled":false,"error":error}))
            });
            return serde_json::to_vec(&Snapshot {
                collected_at_secs,
                ruleset,
                logs,
                management,
            })
            .map_err(|_| "failed");
        }
        if !self.management_enabled {
            return Err("denied");
        }
        let worker = self.control.as_ref().ok_or("unavailable")?;
        let result = worker.request(Some((actor.to_owned(), query.to_vec())))?;
        serde_json::to_vec(&result).map_err(|_| "failed")
    }
}

struct Request {
    operation: Option<(String, Vec<u8>)>,
    started: Instant,
    reply: mpsc::Sender<Reply<Value>>,
}

struct Control {
    tx: Option<mpsc::SyncSender<Request>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Control {
    fn start(dir: PathBuf, enabled: bool) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("pilotd-firewall".into())
            .spawn(move || monitor(Manager::new(dir), enabled, rx))
            .map_err(|_| tracing::error!("could not start the local firewall rollback worker"))
            .ok()?;
        Some(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    fn request(&self, operation: Option<(String, Vec<u8>)>) -> Reply<Value> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .as_ref()
            .ok_or("unavailable")?
            .try_send(Request {
                operation,
                started: Instant::now(),
                reply,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => "busy",
                mpsc::TrySendError::Disconnected(_) => "unavailable",
            })?;
        rx.recv().map_err(|_| "unavailable")?
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn monitor(mut manager: Manager, enabled: bool, rx: mpsc::Receiver<Request>) {
    let mut last_error = None;
    loop {
        let result = if enabled {
            manager.tick()
        } else {
            manager.force_rollback()
        };
        if !enabled && result.is_ok() {
            return;
        }
        if let Err(code) = result {
            if last_error != Some(code) {
                tracing::warn!(code, "local firewall recovery failed");
            }
        }
        last_error = result.err();
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(request) => {
                let result = match request.operation {
                    None => Ok(manager.status()),
                    Some(_) if request.started.elapsed() >= Duration::from_secs(2) => Err("busy"),
                    Some((actor, body)) => manager.execute(&actor, &body),
                };
                let _ = request.reply.send(result);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Err(code) = manager.force_rollback() {
                    tracing::warn!(
                        code,
                        "unconfirmed firewall change needs recovery on next start"
                    );
                }
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_share_a_bounded_read_budget() {
        let mut reads = ReadBudget::default();
        let now = Instant::now();
        for _ in 0..6 {
            reads.take(now).unwrap();
        }
        assert_eq!(reads.take(now), Err("busy"));
        let later = now + Duration::from_secs(1);
        reads.take(later).unwrap();
        assert_eq!(reads.take(later), Err("busy"));
    }

    #[test]
    fn local_denials_precede_every_read_or_write() {
        let mut cfg: AgentConfig =
            toml::from_str("[hub]\ntransport = 'uds'\nuds_path = '/unused'").unwrap();
        cfg.node.state_dir =
            std::env::temp_dir().join(format!("unused-firewall-{}", std::process::id()));
        let read_only = Firewall::new(&cfg);
        assert!(read_only.control.is_none() && read_only.prefixes.is_empty());
        assert_eq!(
            read_only.handle("actor", br#"{"action":"preview"}"#),
            Err("denied")
        );
        cfg.policy.allow_firewall_management = true;
        cfg.policy.allow_firewall_logs = true;
        cfg.policy.allow_firewall = false;
        let denied = Firewall::new(&cfg);
        assert!(denied.control.is_none() && denied.prefixes.is_empty());
        assert_eq!(
            denied.handle("actor", br#"{"action":"snapshot"}"#),
            Err("denied")
        );
        assert_eq!(
            denied.handle("actor", br#"{"action":"apply"}"#),
            Err("denied")
        );
        cfg.policy.allow_firewall_management = false;
        cfg.policy.allow_firewall = true;
        assert_eq!(Firewall::new(&cfg).prefixes.len(), 2);
        cfg.systemd.system_logs_enabled = false;
        assert!(Firewall::new(&cfg).prefixes.is_empty());
    }
}
