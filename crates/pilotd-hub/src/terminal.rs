//! One disposable transport per node connection. Only the Hub's SSH client
//! can claim it. Neither the browser nor a node chooses a destination.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pilotd_proto::{v1::SshFrame, MAX_SSH_CHUNK};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::{CancellationToken, DropGuard};
use tonic::{Status, Streaming};

use crate::config::TerminalTarget;

#[derive(Clone, Default)]
pub(crate) struct Terminals(Arc<HashMap<String, Arc<Target>>>);

pub(crate) struct Target {
    pub config: TerminalTarget,
    state: Mutex<State>,
    pub handshakes: Arc<tokio::sync::Semaphore>,
}

#[derive(Default)]
struct State {
    pending: Option<(String, Option<oneshot::Sender<Transport>>)>,
    attempts: VecDeque<Instant>,
}

struct Transport {
    stream: DuplexStream,
    cancel: CancellationToken,
}

pub(crate) struct Listener {
    target: Arc<Target>,
    conn: String,
    incoming: oneshot::Receiver<Transport>,
}

impl Terminals {
    pub fn new(config: HashMap<String, TerminalTarget>) -> Self {
        Self(Arc::new(
            config
                .into_iter()
                .map(|(node, config)| {
                    (
                        node,
                        Arc::new(Target {
                            config,
                            state: Mutex::default(),
                            handshakes: Arc::new(tokio::sync::Semaphore::new(4)),
                        }),
                    )
                })
                .collect(),
        ))
    }

    pub fn get(&self, node: &str) -> Option<Arc<Target>> {
        self.0.get(node).cloned()
    }
}

impl Target {
    pub fn attach(self: Arc<Self>, conn: &str) -> Option<Listener> {
        let (tx, incoming) = oneshot::channel();
        let mut state = self.state.lock().ok()?;
        if state.pending.as_ref().is_some_and(|(id, _)| id == conn) {
            return None;
        }
        state.pending = Some((conn.to_owned(), Some(tx)));
        drop(state);
        Some(Listener {
            target: self,
            conn: conn.to_owned(),
            incoming,
        })
    }

    pub fn connect(&self, conn: &str) -> Result<(DuplexStream, DropGuard), &'static str> {
        let mut state = self.state.lock().map_err(|_| "unavailable")?;
        let now = Instant::now();
        state
            .attempts
            .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if state.attempts.len() >= 5 {
            return Err("limited");
        }
        let (id, slot) = state.pending.as_mut().ok_or("unavailable")?;
        if id != conn {
            return Err("unavailable");
        }
        let sender = slot.take().ok_or("busy")?;
        let (stream, client) = tokio::io::duplex(2 * MAX_SSH_CHUNK);
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        sender
            .send(Transport { stream, cancel })
            .map_err(|_| "unavailable")?;
        state.attempts.push_back(now);
        Ok((client, guard))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Ok(mut state) = self.target.state.lock() {
            if state
                .pending
                .as_ref()
                .is_some_and(|(id, _)| *id == self.conn)
            {
                state.pending = None;
            }
        }
    }
}

impl Listener {
    pub async fn serve(
        mut self,
        mut inbound: Streaming<SshFrame>,
        tx: mpsc::Sender<Result<SshFrame, Status>>,
    ) {
        let Ok(Transport { mut stream, cancel }) = (tokio::select! {
            _ = inbound.message() => return,
            _ = tx.closed() => return,
            open = &mut self.incoming => open,
        }) else {
            return;
        };
        let (mut reader, mut writer) = tokio::io::split(&mut stream);
        tokio::select! {
            _ = cancel.cancelled() => (),
            _ = tx.closed() => (),
            _ = async {
                while let Ok(Some(frame)) = inbound.message().await {
                    if frame.data.is_empty() || frame.data.len() > MAX_SSH_CHUNK
                        || writer.write_all(&frame.data).await.is_err() {break;}
                }
            } => (),
            _ = async {
                let mut buf = vec![0; MAX_SSH_CHUNK];
                while let Ok(n) = reader.read(&mut buf).await {
                    if n == 0 || tx.send(Ok(SshFrame {data:buf[..n].to_vec()})).await.is_err() {break;}
                }
            } => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn one_shot_transport_is_bound_to_current_connection_and_rate_limited() {
        let terminals = Terminals::new(HashMap::from([(
            "a".into(),
            TerminalTarget {
                user: "operator".into(),
                host_key_sha256: String::new(),
            },
        )]));
        assert!(terminals.get("b").is_none());
        let target = terminals.get("a").unwrap();
        let stale = target.clone().attach("old").unwrap();
        let mut listener = target.clone().attach("current").unwrap();
        drop(stale);
        assert!(target.clone().attach("current").is_none());
        assert_eq!(target.connect("old").err(), Some("unavailable"));
        let (_, guard) = target.connect("current").unwrap();
        assert_eq!(target.connect("current").err(), Some("busy"));
        let transport = (&mut listener.incoming).await.unwrap();
        drop(guard);
        assert!(transport.cancel.is_cancelled());
        drop(listener);
        for _ in 0..4 {
            let _listener = target.clone().attach("current").unwrap();
            assert!(target.connect("current").is_ok());
        }
        let _listener = target.clone().attach("next").unwrap();
        assert_eq!(target.connect("next").err(), Some("limited"));
    }
}
