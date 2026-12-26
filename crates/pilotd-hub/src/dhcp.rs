//! Connection-bound, on-demand DHCP queries. No snapshots are retained.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pilotd_proto::dhcp_limits::{
    MAX_CLIENT_ID_BYTES, MAX_DATE_SECS, MAX_HOSTNAME_BYTES, MAX_LEASES, MAX_RESPONSE_BYTES,
};
use pilotd_proto::v1::{DhcpRequest, DhcpResponse};
use prost::Message;
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Status, Streaming};

use crate::auth::StreamCancel;

const MAX_PENDING_GLOBAL: usize = 16;
const QUERY_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy)]
pub(crate) enum DhcpError {
    Offline,
    Unsupported,
    Unavailable,
    Busy,
    Denied,
    Unconfigured,
    NotFound,
    PermissionDenied,
    Failed,
    Timeout,
}

impl DhcpError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Busy => "busy",
            Self::Denied => "denied",
            Self::Unconfigured => "unconfigured",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
        }
    }
}

type Reply = oneshot::Sender<Result<DhcpResponse, DhcpError>>;
type Outgoing = Result<DhcpRequest, Status>;

#[derive(Clone)]
pub(crate) struct DhcpBroker {
    peers: Arc<Mutex<HashMap<String, DhcpPeer>>>,
    requests: Arc<Semaphore>,
}

impl Default for DhcpBroker {
    fn default() -> Self {
        Self {
            peers: Arc::default(),
            requests: Arc::new(Semaphore::new(MAX_PENDING_GLOBAL)),
        }
    }
}

impl DhcpBroker {
    pub(crate) fn peer(&self, conn_id: &str) -> Result<DhcpPeer, DhcpError> {
        self.peers
            .lock()
            .expect("DHCP peers mutex poisoned")
            .get(conn_id)
            .filter(|peer| !peer.transport_cancel.is_cancelled() && !peer.queries.is_closed())
            .cloned()
            .ok_or(DhcpError::Unavailable)
    }

    pub(crate) fn attach(
        &self,
        conn_id: String,
        transport_cancel: StreamCancel,
    ) -> Result<(DhcpConnection, ReceiverStream<Outgoing>), DhcpError> {
        let mut peers = self.peers.lock().expect("DHCP peers mutex poisoned");
        if peers.contains_key(&conn_id) {
            return Err(DhcpError::Busy);
        }
        let (queries, incoming_queries) = mpsc::channel(1);
        let (outgoing, rx) = mpsc::channel(2);
        // Keep room for the terminal status even if the peer is slow.
        let terminal = outgoing
            .clone()
            .try_reserve_owned()
            .map_err(|_| DhcpError::Unavailable)?;
        peers.insert(
            conn_id.clone(),
            DhcpPeer {
                queries,
                transport_cancel,
                in_flight: Arc::new(Semaphore::new(1)),
                requests: self.requests.clone(),
            },
        );
        Ok((
            DhcpConnection {
                conn_id,
                broker: self.clone(),
                incoming_queries,
                outgoing,
                terminal: Some(terminal),
            },
            ReceiverStream::new(rx),
        ))
    }
}

#[derive(Clone)]
pub(crate) struct DhcpPeer {
    queries: mpsc::Sender<Reply>,
    transport_cancel: StreamCancel,
    in_flight: Arc<Semaphore>,
    requests: Arc<Semaphore>,
}

impl DhcpPeer {
    pub(crate) async fn query(&self) -> Result<DhcpResponse, DhcpError> {
        if self.transport_cancel.is_cancelled() {
            return Err(DhcpError::Unavailable);
        }
        let _node_permit = self.in_flight.try_acquire().map_err(|_| DhcpError::Busy)?;
        let _hub_permit = self.requests.try_acquire().map_err(|_| DhcpError::Busy)?;
        let (reply, receive) = oneshot::channel();
        self.queries.try_send(reply).map_err(try_send_error)?;
        tokio::select! {
            biased;
            _ = self.transport_cancel.cancelled() => Err(DhcpError::Unavailable),
            result = tokio::time::timeout(QUERY_TIMEOUT, receive) => match result {
                Err(_) => Err(DhcpError::Timeout),
                Ok(Err(_)) => Err(DhcpError::Unavailable),
                Ok(Ok(response)) => response,
            }
        }
    }
}

fn try_send_error<T>(error: mpsc::error::TrySendError<T>) -> DhcpError {
    match error {
        mpsc::error::TrySendError::Full(_) => DhcpError::Busy,
        mpsc::error::TrySendError::Closed(_) => DhcpError::Unavailable,
    }
}

pub(crate) struct DhcpConnection {
    conn_id: String,
    broker: DhcpBroker,
    incoming_queries: mpsc::Receiver<Reply>,
    outgoing: mpsc::Sender<Outgoing>,
    terminal: Option<mpsc::OwnedPermit<Outgoing>>,
}

impl DhcpConnection {
    pub(crate) async fn run(&mut self, mut incoming: Streaming<DhcpResponse>) -> Option<Status> {
        let mut next_request_id = 1u64;
        let mut pending: Option<(u64, Reply)> = None;
        loop {
            tokio::select! {
                biased;
                _ = self.outgoing.closed() => return None,
                reply = self.incoming_queries.recv() => {
                    let reply = reply?;
                    if reply.is_closed() {
                        continue;
                    }
                    // An available query slot means any previous waiter has finished or timed out.
                    let request_id = next_request_id;
                    next_request_id += 1;
                    match self.outgoing.try_send(Ok(DhcpRequest { request_id })) {
                        Ok(()) => pending = Some((request_id, reply)),
                        Err(error) => { let _ = reply.send(Err(try_send_error(error))); }
                    }
                }
                result = incoming.message() => {
                    let response = match result {
                        Ok(Some(response)) => response,
                        Ok(None) => return None,
                        Err(_) => return Some(Status::invalid_argument("invalid DHCP response")),
                    };
                    // A late or unsolicited response cannot fulfill a different query.
                    if pending.as_ref().is_some_and(|(id, _)| *id == response.request_id) {
                        let (_, reply) = pending.take().expect("checked request ID");
                        if !reply.is_closed() {
                            let _ = reply.send(validate_response(response));
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn close_with_status(&mut self, status: Status) {
        if let Some(terminal) = self.terminal.take() {
            terminal.send(Err(status));
        }
    }
}

impl Drop for DhcpConnection {
    fn drop(&mut self) {
        self.broker
            .peers
            .lock()
            .expect("DHCP peers mutex poisoned")
            .remove(&self.conn_id);
    }
}

fn validate_response(response: DhcpResponse) -> Result<DhcpResponse, DhcpError> {
    if response.leases.len() > MAX_LEASES || response.encoded_len() > MAX_RESPONSE_BYTES {
        return Err(DhcpError::Failed);
    }
    if !response.error.is_empty() {
        return Err(match response.error.as_str() {
            "busy" => DhcpError::Busy,
            "denied" => DhcpError::Denied,
            "unconfigured" => DhcpError::Unconfigured,
            "not_found" => DhcpError::NotFound,
            "permission_denied" => DhcpError::PermissionDenied,
            _ => DhcpError::Failed,
        });
    }

    if !(1..=MAX_DATE_SECS).contains(&response.collected_at_secs)
        || response.leases.iter().any(|lease| {
            lease.ip.len() != 4
                || lease.mac.len() != 6
                || lease.hostname.len() > MAX_HOSTNAME_BYTES
                || lease.client_id.len() > MAX_CLIENT_ID_BYTES
                || lease.hostname.chars().any(char::is_control)
                || lease.client_id.chars().any(char::is_control)
                || (lease.expires_at_secs != 0
                    && (lease.expires_at_secs <= response.collected_at_secs
                        || lease.expires_at_secs > MAX_DATE_SECS))
        })
    {
        return Err(DhcpError::Failed);
    }
    Ok(response)
}
