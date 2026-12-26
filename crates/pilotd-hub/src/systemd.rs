use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pilotd_proto::v1::{SystemLogFilter, SystemdOperation, SystemdRequest, SystemdResponse};
use pilotd_proto::validate::valid_systemd_service_name;
use prost::Message;
use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt};
use tokio_util::sync::CancellationToken;
use tonic::Status;

use crate::auth::StreamCancel;

const MAX_PENDING_PER_AGENT: usize = 4;
const MAX_PENDING_GLOBAL: usize = 16;
const MAX_FOLLOWERS: usize = 64;
const MAX_SERVICES_RESPONSE_BYTES: usize = 3 * 1024 * 1024;
const MAX_LOG_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_LOG_ENTRIES: usize = 200;
const MAX_CURSOR_BYTES: usize = 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(8);
const ACTION_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
pub(crate) enum SystemdError {
    Invalid,
    UnknownNode,
    Offline,
    Unsupported,
    Unavailable,
    Busy,
    Denied,
    PermissionDenied,
    NotFound,
    CursorExpired,
    Failed,
    Timeout,
    ResultUnknown,
}

impl SystemdError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::UnknownNode | Self::NotFound => "not_found",
            Self::Offline => "offline",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Busy => "busy",
            Self::Denied => "denied",
            Self::PermissionDenied => "permission_denied",
            Self::CursorExpired => "cursor_expired",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::ResultUnknown => "result_unknown",
        }
    }
}

pub(crate) fn valid_journal_cursor(cursor: &str) -> bool {
    cursor.len() <= MAX_CURSOR_BYTES && cursor.bytes().all(|b| b.is_ascii_graphic())
}

fn is_action(operation: SystemdOperation) -> bool {
    matches!(operation, SystemdOperation::Start | SystemdOperation::Stop)
}

type Outgoing = Result<SystemdRequest, Status>;

#[derive(Clone)]
pub(crate) struct SystemdBroker {
    peers: Arc<Mutex<HashMap<String, SystemdPeer>>>,
    requests: Arc<Semaphore>,
    followers: Arc<Semaphore>,
}

impl Default for SystemdBroker {
    fn default() -> Self {
        Self {
            peers: Arc::new(Mutex::new(HashMap::new())),
            requests: Arc::new(Semaphore::new(MAX_PENDING_GLOBAL)),
            followers: Arc::new(Semaphore::new(MAX_FOLLOWERS)),
        }
    }
}

impl SystemdBroker {
    pub(crate) fn peer(&self, conn_id: &str) -> Result<SystemdPeer, SystemdError> {
        self.peers
            .lock()
            .expect("systemd peers mutex poisoned")
            .get(conn_id)
            .filter(|peer| !peer.is_closed())
            .cloned()
            .ok_or(SystemdError::Unavailable)
    }

    pub(crate) fn follow_slot(&self) -> Result<OwnedSemaphorePermit, SystemdError> {
        self.followers
            .clone()
            .try_acquire_owned()
            .map_err(|_| SystemdError::Busy)
    }

    pub(crate) fn attach(
        &self,
        conn_id: String,
        transport_cancel: StreamCancel,
    ) -> Result<
        (
            SystemdConnection,
            impl Stream<Item = Outgoing> + Send + 'static,
        ),
        SystemdError,
    > {
        let mut peers = self.peers.lock().expect("systemd peers mutex poisoned");
        if peers.contains_key(&conn_id) {
            return Err(SystemdError::Busy);
        }
        // Each request has one reserved slot for cancellation. The last slot is for terminal status.
        let (tx, rx) = mpsc::channel(2 * MAX_PENDING_PER_AGENT + 1);
        let terminal = tx
            .clone()
            .try_reserve_owned()
            .map_err(|_| SystemdError::Unavailable)?;
        let peer = SystemdPeer(Arc::new(SystemdPeerInner {
            tx,
            pending: Mutex::new(HashMap::new()),
            next_request_id: AtomicU64::new(1),
            disconnected: CancellationToken::new(),
            transport_cancel,
            requests: self.requests.clone(),
        }));
        peers.insert(conn_id.clone(), peer.clone());

        let weak_peer = Arc::downgrade(&peer.0);
        let outgoing = ReceiverStream::new(rx).filter_map(move |item| {
            if let Ok(request) = &item {
                if !weak_peer
                    .upgrade()
                    .is_some_and(|peer| peer.dispatch(request))
                {
                    return None;
                }
            }
            Some(item)
        });
        Ok((
            SystemdConnection {
                conn_id,
                broker: self.clone(),
                peer,
                terminal: Some(terminal),
            },
            outgoing,
        ))
    }
}

pub(crate) struct SystemdConnection {
    conn_id: String,
    broker: SystemdBroker,
    peer: SystemdPeer,
    terminal: Option<mpsc::OwnedPermit<Outgoing>>,
}

impl SystemdConnection {
    pub(crate) async fn closed_by_client(&self) {
        self.peer.0.tx.closed().await;
    }

    pub(crate) fn reply(&self, response: SystemdResponse) {
        let pending = {
            let mut requests = self
                .peer
                .0
                .pending
                .lock()
                .expect("systemd pending mutex poisoned");
            if !requests
                .get(&response.request_id)
                .is_some_and(|p| p.dispatched)
            {
                return;
            }
            requests.remove(&response.request_id)
        };
        if let Some(pending) = pending {
            let result = validate_response(pending.operation, response);
            let _ = pending.reply.send(result);
        }
    }

    pub(crate) fn close_with_status(&mut self, status: Status) {
        self.peer.0.disconnected.cancel();
        if let Some(terminal) = self.terminal.take() {
            terminal.send(Err(status));
        }
    }
}

impl Drop for SystemdConnection {
    fn drop(&mut self) {
        self.peer.0.disconnected.cancel();
        self.broker
            .peers
            .lock()
            .expect("systemd peers mutex poisoned")
            .remove(&self.conn_id);
    }
}

#[derive(Clone)]
pub(crate) struct SystemdPeer(Arc<SystemdPeerInner>);

struct SystemdPeerInner {
    tx: mpsc::Sender<Outgoing>,
    pending: Mutex<HashMap<u64, Pending>>,
    next_request_id: AtomicU64,
    disconnected: CancellationToken,
    transport_cancel: StreamCancel,
    requests: Arc<Semaphore>,
}

struct Pending {
    operation: SystemdOperation,
    dispatched: bool,
    reply: oneshot::Sender<Result<SystemdResponse, SystemdError>>,
}

impl SystemdPeerInner {
    fn dispatch(&self, request: &SystemdRequest) -> bool {
        if self.disconnected.is_cancelled() || self.transport_cancel.is_cancelled() {
            return false;
        }
        if request.operation() == SystemdOperation::Cancel {
            return true;
        }
        let mut pending = self.pending.lock().expect("systemd pending mutex poisoned");
        let Some(entry) = pending.get_mut(&request.request_id) else {
            return false;
        };
        entry.dispatched = true;
        true
    }
}

impl SystemdPeer {
    fn is_closed(&self) -> bool {
        self.0.disconnected.is_cancelled()
            || self.0.transport_cancel.is_cancelled()
            || self.0.tx.is_closed()
    }

    pub(crate) async fn request(
        &self,
        operation: SystemdOperation,
        unit: String,
        cursor: String,
    ) -> Result<SystemdResponse, SystemdError> {
        self.request_filtered(operation, unit, cursor, None).await
    }

    pub(crate) async fn request_filtered(
        &self,
        operation: SystemdOperation,
        unit: String,
        cursor: String,
        system_filter: Option<SystemLogFilter>,
    ) -> Result<SystemdResponse, SystemdError> {
        if self.is_closed() {
            return Err(SystemdError::Unavailable);
        }
        let _permit = self
            .0
            .requests
            .try_acquire()
            .map_err(|_| SystemdError::Busy)?;
        let reserve_slot = || {
            self.0
                .tx
                .clone()
                .try_reserve_owned()
                .map_err(|err| match err {
                    mpsc::error::TrySendError::Full(_) => SystemdError::Busy,
                    mpsc::error::TrySendError::Closed(_) => SystemdError::Unavailable,
                })
        };
        let send_request = reserve_slot()?;
        let send_cancel = reserve_slot()?;
        let request_id = self.0.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (reply, receive) = oneshot::channel();
        {
            let mut pending = self
                .0
                .pending
                .lock()
                .expect("systemd pending mutex poisoned");
            if pending.len() >= MAX_PENDING_PER_AGENT {
                return Err(SystemdError::Busy);
            }
            pending.insert(
                request_id,
                Pending {
                    operation,
                    dispatched: false,
                    reply,
                },
            );
        }
        let _guard = PendingGuard {
            peer: self,
            request_id,
            send_cancel: Some(send_cancel),
        };
        send_request.send(Ok(SystemdRequest {
            request_id,
            operation: operation.into(),
            unit,
            cursor,
            system_filter,
        }));

        let timeout = if is_action(operation) {
            ACTION_TIMEOUT
        } else {
            READ_TIMEOUT
        };
        tokio::select! {
            biased;
            _ = self.0.transport_cancel.cancelled() => Err(incomplete(operation, SystemdError::Unavailable)),
            _ = self.0.disconnected.cancelled() => Err(incomplete(operation, SystemdError::Unavailable)),
            result = tokio::time::timeout(timeout, receive) => match result {
                Err(_) => Err(incomplete(operation, SystemdError::Timeout)),
                Ok(Err(_)) => Err(incomplete(operation, SystemdError::Unavailable)),
                Ok(Ok(result)) => result,
            }
        }
    }
}

fn incomplete(operation: SystemdOperation, read_error: SystemdError) -> SystemdError {
    if is_action(operation) {
        SystemdError::ResultUnknown
    } else {
        read_error
    }
}

struct PendingGuard<'a> {
    peer: &'a SystemdPeer,
    request_id: u64,
    send_cancel: Option<mpsc::OwnedPermit<Outgoing>>,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        let pending = self
            .peer
            .0
            .pending
            .lock()
            .expect("systemd pending mutex poisoned")
            .remove(&self.request_id);
        if pending.is_some_and(|p| p.dispatched) && !self.peer.is_closed() {
            if let Some(send_cancel) = self.send_cancel.take() {
                send_cancel.send(Ok(SystemdRequest {
                    request_id: self.request_id,
                    operation: SystemdOperation::Cancel.into(),
                    unit: String::new(),
                    cursor: String::new(),
                    system_filter: None,
                }));
            }
        }
    }
}

fn validate_response(
    operation: SystemdOperation,
    response: SystemdResponse,
) -> Result<SystemdResponse, SystemdError> {
    if !response.error.is_empty() {
        return Err(match response.error.as_str() {
            "invalid" => SystemdError::Invalid,
            "unsupported" => SystemdError::Unsupported,
            "denied" => SystemdError::Denied,
            "permission_denied" => SystemdError::PermissionDenied,
            "not_found" => SystemdError::NotFound,
            "cursor_expired" => SystemdError::CursorExpired,
            "timeout" => incomplete(operation, SystemdError::Timeout),
            "busy" => SystemdError::Busy,
            "failed" => SystemdError::Failed,
            _ => incomplete(operation, SystemdError::Failed),
        });
    }

    let valid = match operation {
        SystemdOperation::List | SystemdOperation::Start | SystemdOperation::Stop => {
            response.entries.is_empty()
                && !response.has_more
                && (!is_action(operation) || response.services.len() <= 1)
                && response.encoded_len() <= MAX_SERVICES_RESPONSE_BYTES
                && response
                    .services
                    .iter()
                    .all(|row| valid_systemd_service_name(&row.name, !is_action(operation)))
        }
        SystemdOperation::Logs
        | SystemdOperation::Follow
        | SystemdOperation::SystemLogs
        | SystemdOperation::SystemFollow => {
            let system = matches!(
                operation,
                SystemdOperation::SystemLogs | SystemdOperation::SystemFollow
            );
            response.services.is_empty()
                && valid_journal_cursor(&response.scan_cursor)
                && valid_journal_cursor(&response.newest_cursor)
                && (!system
                    || (!response.has_more && response.entries.is_empty())
                    || !response.scan_cursor.is_empty())
                && response.entries.len() <= MAX_LOG_ENTRIES
                && response.encoded_len() <= MAX_LOG_RESPONSE_BYTES
                && response.entries.iter().all(|entry| {
                    !entry.cursor.is_empty()
                        && valid_journal_cursor(&entry.cursor)
                        && entry.priority <= 7
                        && (!system
                            || (entry.message.len() <= 4096
                                && !entry.source.is_empty()
                                && entry.source.len() <= 255
                                && match entry.category.as_str() {
                                    "alert" => entry.priority <= 4,
                                    "host" | "login" | "oom" | "service" => true,
                                    _ => false,
                                }))
                })
        }
        _ => false,
    };
    if valid {
        Ok(response)
    } else {
        Err(incomplete(operation, SystemdError::Failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::CancelReason;
    use pilotd_proto::v1::JournalEntry;

    #[tokio::test]
    async fn dropped_request_cancels_only_its_own_work_and_ignores_late_reply() {
        let broker = SystemdBroker::default();
        let (conn, mut outgoing) = broker.attach("a".into(), StreamCancel::new()).unwrap();
        let peer = broker.peer("a").unwrap();
        let follow = || {
            peer.request(
                SystemdOperation::Follow,
                "a.service".into(),
                "cursor".into(),
            )
        };
        let first = {
            let mut request = Box::pin(follow());
            tokio::select! {
                biased;
                _ = &mut request => panic!("request finished without an agent reply"),
                msg = outgoing.next() => msg.unwrap().unwrap(),
            }
        };
        let cancel = outgoing.next().await.unwrap().unwrap();
        assert_eq!(cancel.operation(), SystemdOperation::Cancel);
        assert_eq!(cancel.request_id, first.request_id);
        conn.reply(SystemdResponse {
            request_id: first.request_id,
            error: "failed".into(),
            ..Default::default()
        });
        let respond = async {
            let next = outgoing.next().await.unwrap().unwrap();
            assert_ne!(next.request_id, first.request_id);
            conn.reply(SystemdResponse {
                request_id: next.request_id,
                ..Default::default()
            });
        };
        let (result, ()) = tokio::join!(follow(), respond);
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn takeover_reports_uncertain_action_and_does_not_replay() {
        let broker = SystemdBroker::default();
        let cancel = StreamCancel::new();
        let (conn, mut outgoing) = broker.attach("old".into(), cancel.clone()).unwrap();
        let peer = broker.peer("old").unwrap();
        let stop = peer.request(SystemdOperation::Stop, "test.service".into(), String::new());
        let disconnect = async {
            let op = outgoing.next().await.unwrap().unwrap();
            assert_eq!(op.operation(), SystemdOperation::Stop);
            cancel.cancel_with(CancelReason::SessionSuperseded);
        };
        let (result, ()) = tokio::join!(stop, disconnect);
        assert!(matches!(result, Err(SystemdError::ResultUnknown)));
        drop(conn);
        assert!(broker.peer("old").is_err());
        let (_conn, mut next) = broker.attach("new".into(), StreamCancel::new()).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), next.next())
            .await
            .is_err());
    }

    #[test]
    fn refuses_malformed_and_oversized_journal_replies() {
        let entry = JournalEntry {
            cursor: "cursor".into(),
            ..Default::default()
        };
        for entries in [
            vec![entry.clone(); MAX_LOG_ENTRIES + 1],
            vec![JournalEntry {
                message: "x".repeat(MAX_LOG_RESPONSE_BYTES),
                ..entry.clone()
            }],
            vec![JournalEntry {
                priority: 8,
                ..entry
            }],
            vec![JournalEntry::default()],
        ] {
            let reply = SystemdResponse {
                entries,
                ..Default::default()
            };
            assert!(validate_response(SystemdOperation::Logs, reply).is_err());
        }
    }
}
