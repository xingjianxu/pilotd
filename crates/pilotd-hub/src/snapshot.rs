//! Connection-bound, on-demand snapshot queries. No snapshots are retained.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use pilotd_proto::dhcp_limits::{
    MAX_CLIENT_ID_BYTES, MAX_DATE_SECS, MAX_HOSTNAME_BYTES, MAX_LEASES, MAX_RESPONSE_BYTES,
};
use pilotd_proto::firewall_limits::{
    MAX_RESPONSE_BYTES as MAX_FIREWALL_RESPONSE_BYTES, MAX_RESPONSE_FRAME,
};
use pilotd_proto::v1::{
    DaeRequest, DaeResponse, DhcpRequest, DhcpResponse, DiskRequest, DiskResponse, FirewallRequest,
    FirewallResponse, PortsRequest, PortsResponse, ProcessRequest, ProcessResponse,
};
use prost::Message;
use tokio::sync::{mpsc, oneshot, OnceCell, Semaphore};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Status, Streaming};

use crate::auth::StreamCancel;

const MAX_PENDING_GLOBAL: usize = 16;
const QUERY_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy)]
pub(crate) enum QueryError {
    Offline,
    Unsupported,
    Unavailable,
    Busy,
    Denied,
    Unconfigured,
    Disabled,
    NotFound,
    PermissionDenied,
    Failed,
    InvalidResponse,
    TooLarge,
    Timeout,
}

impl QueryError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Busy => "busy",
            Self::Denied => "denied",
            Self::Unconfigured => "unconfigured",
            Self::Disabled => "disabled",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::Failed => "failed",
            Self::InvalidResponse => "invalid_response",
            Self::TooLarge => "too_large",
            Self::Timeout => "timeout",
        }
    }
}

pub(crate) trait Snapshot: Clone + Send + Sync + 'static {
    type Request: Default + Send + 'static;
    fn bind(request: &mut Self::Request, request_id: u64);
    fn request_id(&self) -> u64;
    fn validate(self) -> Result<Self, QueryError>;
}

type Reply<S> = oneshot::Sender<Result<S, QueryError>>;
type Query<S> = (<S as Snapshot>::Request, Reply<S>);
type Outgoing<S> = Result<<S as Snapshot>::Request, Status>;

#[derive(Clone)]
pub(crate) struct SnapshotBroker<S: Snapshot> {
    peers: Arc<Mutex<HashMap<String, SnapshotPeer<S>>>>,
    requests: Arc<Semaphore>,
}

impl<S: Snapshot> Default for SnapshotBroker<S> {
    fn default() -> Self {
        Self {
            peers: Arc::default(),
            requests: Arc::new(Semaphore::new(MAX_PENDING_GLOBAL)),
        }
    }
}

impl<S: Snapshot> SnapshotBroker<S> {
    pub(crate) fn peer(&self, conn_id: &str) -> Result<SnapshotPeer<S>, QueryError> {
        self.peers
            .lock()
            .expect("snapshot peers mutex poisoned")
            .get(conn_id)
            .filter(|peer| !peer.transport_cancel.is_cancelled() && !peer.queries.is_closed())
            .cloned()
            .ok_or(QueryError::Unavailable)
    }

    pub(crate) fn attach(
        &self,
        conn_id: String,
        transport_cancel: StreamCancel,
    ) -> Result<(SnapshotConnection<S>, ReceiverStream<Outgoing<S>>), QueryError> {
        let mut peers = self.peers.lock().expect("snapshot peers mutex poisoned");
        if peers.contains_key(&conn_id) {
            return Err(QueryError::Busy);
        }
        let (queries, incoming_queries) = mpsc::channel(1);
        let (outgoing, rx) = mpsc::channel(2);
        // Keep room for the terminal status even if the peer is slow.
        let terminal = outgoing
            .clone()
            .try_reserve_owned()
            .map_err(|_| QueryError::Unavailable)?;
        peers.insert(
            conn_id.clone(),
            SnapshotPeer {
                queries,
                transport_cancel,
                in_flight: Arc::new(Semaphore::new(1)),
                requests: self.requests.clone(),
                shared: Arc::default(),
            },
        );
        Ok((
            SnapshotConnection {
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

// Concurrent clients share one request. Weak references do not retain
// snapshots when the last HTTP handler completes or is cancelled.
type SharedRead<S> = Weak<OnceCell<Result<S, QueryError>>>;

#[derive(Clone)]
pub(crate) struct SnapshotPeer<S: Snapshot> {
    queries: mpsc::Sender<Query<S>>,
    shared: Arc<Mutex<[SharedRead<S>; 4]>>,
    transport_cancel: StreamCancel,
    in_flight: Arc<Semaphore>,
    requests: Arc<Semaphore>,
}

impl<S: Snapshot> SnapshotPeer<S> {
    pub(crate) async fn query(&self, request: S::Request) -> Result<S, QueryError> {
        self.send(request, false, || true).await
    }

    async fn shared_query(&self, index: usize, request: S::Request) -> Result<S, QueryError> {
        let shared = {
            let mut slots = self.shared.lock().expect("snapshot sharing poisoned");
            let slot = &mut slots[index];
            slot.upgrade().unwrap_or_else(|| {
                let next = Arc::new(OnceCell::new());
                *slot = Arc::downgrade(&next);
                next
            })
        };
        shared
            .get_or_init(|| self.send(request, true, || true))
            .await
            .clone()
    }

    async fn send(
        &self,
        request: S::Request,
        wait: bool,
        authorize: impl FnOnce() -> bool,
    ) -> Result<S, QueryError> {
        if self.transport_cancel.is_cancelled() {
            return Err(QueryError::Unavailable);
        }
        let _hub_permit = self.requests.try_acquire().map_err(|_| QueryError::Busy)?;
        // Bounded wait for concurrent process views on the same node.
        let _node_permit = if wait {
            tokio::time::timeout(Duration::from_secs(1), self.in_flight.acquire())
                .await
                .map_err(|_| QueryError::Busy)?
                .map_err(|_| QueryError::Unavailable)?
        } else {
            self.in_flight.try_acquire().map_err(|_| QueryError::Busy)?
        };
        if !authorize() {
            return Err(QueryError::Denied);
        }
        let (reply, receive) = oneshot::channel();
        self.queries
            .try_send((request, reply))
            .map_err(try_send_error)?;
        tokio::select! {
            biased;
            _ = self.transport_cancel.cancelled() => Err(QueryError::Unavailable),
            result = tokio::time::timeout(QUERY_TIMEOUT, receive) => match result {
                Err(_) => Err(QueryError::Timeout),
                Ok(Err(_)) => Err(QueryError::Unavailable),
                Ok(Ok(response)) => response,
            }
        }
    }
}

fn try_send_error<T>(error: mpsc::error::TrySendError<T>) -> QueryError {
    match error {
        mpsc::error::TrySendError::Full(_) => QueryError::Busy,
        mpsc::error::TrySendError::Closed(_) => QueryError::Unavailable,
    }
}

pub(crate) struct SnapshotConnection<S: Snapshot> {
    conn_id: String,
    broker: SnapshotBroker<S>,
    incoming_queries: mpsc::Receiver<Query<S>>,
    outgoing: mpsc::Sender<Outgoing<S>>,
    terminal: Option<mpsc::OwnedPermit<Outgoing<S>>>,
}

impl<S: Snapshot> SnapshotConnection<S> {
    pub(crate) async fn run(&mut self, mut incoming: Streaming<S>) -> Option<Status> {
        let mut next_request_id = 1u64;
        let mut pending: Option<(u64, Reply<S>)> = None;
        loop {
            tokio::select! {
                biased;
                _ = self.outgoing.closed() => return None,
                reply = self.incoming_queries.recv() => {
                    let (mut request, reply) = reply?;
                    if reply.is_closed() {
                        continue;
                    }
                    // An available query slot means any previous waiter has finished or timed out.
                    let request_id = next_request_id;
                    next_request_id += 1;
                    S::bind(&mut request, request_id);
                    match self.outgoing.try_send(Ok(request)) {
                        Ok(()) => pending = Some((request_id, reply)),
                        Err(error) => { let _ = reply.send(Err(try_send_error(error))); }
                    }
                }
                result = incoming.message() => {
                    let response = match result {
                        Ok(Some(response)) => response,
                        Ok(None) => return None,
                        Err(_) => return Some(Status::invalid_argument("invalid snapshot response")),
                    };
                    // A late or unsolicited response cannot fulfill a different query.
                    if pending.as_ref().is_some_and(|(id, _)| *id == response.request_id()) {
                        let (_, reply) = pending.take().expect("checked request ID");
                        if !reply.is_closed() {
                            let _ = reply.send(response.validate());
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

impl<S: Snapshot> Drop for SnapshotConnection<S> {
    fn drop(&mut self) {
        self.broker
            .peers
            .lock()
            .expect("snapshot peers mutex poisoned")
            .remove(&self.conn_id);
    }
}

fn check_error(code: &str) -> Result<(), QueryError> {
    if !code.is_empty() {
        return Err(match code {
            "busy" => QueryError::Busy,
            "timeout" => QueryError::Timeout,
            "denied" => QueryError::Denied,
            "unconfigured" => QueryError::Unconfigured,
            "not_found" => QueryError::NotFound,
            "permission_denied" => QueryError::PermissionDenied,
            _ => QueryError::Failed,
        });
    }

    Ok(())
}

impl SnapshotPeer<ProcessResponse> {
    pub(crate) async fn process(
        &self,
        request: ProcessRequest,
    ) -> Result<ProcessResponse, QueryError> {
        if request.scope != "list" {
            return self.send(request, true, || true).await;
        }
        self.shared_query(usize::from(request.io), request).await
    }

    pub(crate) async fn process_action(
        &self,
        request: ProcessRequest,
        authorize: impl FnOnce() -> bool,
    ) -> Result<ProcessResponse, QueryError> {
        self.send(request, true, authorize).await
    }
}

impl Snapshot for ProcessResponse {
    type Request = ProcessRequest;

    fn bind(request: &mut ProcessRequest, request_id: u64) {
        request.request_id = request_id;
    }

    fn request_id(&self) -> u64 {
        self.request_id
    }

    fn validate(self) -> Result<Self, QueryError> {
        if self.encoded_len() > pilotd_proto::MAX_PROCESS_FRAME {
            return Err(QueryError::Failed);
        }
        if self.error == "unsupported" {
            return Err(QueryError::Unsupported);
        }
        if matches!(
            self.error.as_str(),
            "invalid_request"
                | "cooldown"
                | "stale_target"
                | "protected"
                | "managed"
                | "target_changed"
                | "ticket_expired"
                | "result_unknown"
        ) {
            return if self.snapshot_json.is_empty() {
                Ok(self)
            } else {
                Err(QueryError::Failed)
            };
        }
        check_error(&self.error)?;
        Ok(self)
    }
}

impl Snapshot for DhcpResponse {
    type Request = DhcpRequest;
    fn bind(request: &mut Self::Request, request_id: u64) {
        request.request_id = request_id;
    }
    fn request_id(&self) -> u64 {
        self.request_id
    }
    fn validate(self) -> Result<Self, QueryError> {
        if self.leases.len() > MAX_LEASES || self.encoded_len() > MAX_RESPONSE_BYTES {
            return Err(QueryError::Failed);
        }
        check_error(&self.error)?;
        if !(1..=MAX_DATE_SECS).contains(&self.collected_at_secs)
            || self.leases.iter().any(|lease| {
                lease.ip.len() != 4
                    || lease.mac.len() != 6
                    || lease.hostname.len() > MAX_HOSTNAME_BYTES
                    || lease.client_id.len() > MAX_CLIENT_ID_BYTES
                    || lease.hostname.chars().any(char::is_control)
                    || lease.client_id.chars().any(char::is_control)
                    || (lease.expires_at_secs != 0
                        && (lease.expires_at_secs <= self.collected_at_secs
                            || lease.expires_at_secs > MAX_DATE_SECS))
            })
        {
            return Err(QueryError::Failed);
        }
        Ok(self)
    }
}

pub(crate) fn dae_view_index(view: &str) -> Option<usize> {
    ["overview", "connections", "dns", "diagnostics"]
        .iter()
        .position(|candidate| *candidate == view)
}

impl SnapshotPeer<DaeResponse> {
    pub(crate) async fn dae_snapshot(
        &self,
        index: usize,
        view: &str,
    ) -> Result<pilotd_proto::dae::Snapshot, QueryError> {
        let response = self
            .shared_query(
                index,
                DaeRequest {
                    view: view.to_owned(),
                    ..Default::default()
                },
            )
            .await?;
        let snapshot: pilotd_proto::dae::Snapshot = serde_json::from_slice(&response.snapshot_json)
            .map_err(|_| QueryError::InvalidResponse)?;
        if !snapshot.validate(view) {
            return Err(QueryError::InvalidResponse);
        }
        Ok(snapshot)
    }
}

impl Snapshot for DaeResponse {
    type Request = DaeRequest;

    fn bind(request: &mut Self::Request, request_id: u64) {
        request.request_id = request_id;
    }

    fn request_id(&self) -> u64 {
        self.request_id
    }

    fn validate(self) -> Result<Self, QueryError> {
        if self.snapshot_json.len() > pilotd_proto::dae::MAX_BYTES {
            return Err(QueryError::TooLarge);
        }
        if !self.error.is_empty() && !self.snapshot_json.is_empty() {
            return Err(QueryError::InvalidResponse);
        }
        match self.error.as_str() {
            "" if !self.snapshot_json.is_empty() => Ok(self),
            "disabled" => Err(QueryError::Disabled),
            "denied" => Err(QueryError::Denied),
            "permission_denied" => Err(QueryError::PermissionDenied),
            "not_found" => Err(QueryError::NotFound),
            "unconfigured" => Err(QueryError::Unconfigured),
            "unsupported" => Err(QueryError::Unsupported),
            "unavailable" => Err(QueryError::Unavailable),
            "timeout" => Err(QueryError::Timeout),
            "busy" => Err(QueryError::Busy),
            "too_large" => Err(QueryError::TooLarge),
            _ => Err(QueryError::InvalidResponse),
        }
    }
}

impl Snapshot for pilotd_proto::v1::UsersResponse {
    type Request = pilotd_proto::v1::UsersRequest;
    fn bind(request: &mut Self::Request, request_id: u64) {
        request.request_id = request_id;
    }
    fn request_id(&self) -> u64 {
        self.request_id
    }
    fn validate(self) -> Result<Self, QueryError> {
        if self.encoded_len() > pilotd_proto::MAX_USERS_BYTES {
            return Err(QueryError::Failed);
        }
        if self.error == "unsupported" {
            return Err(QueryError::Unsupported);
        }
        check_error(&self.error)?;
        let s = self.snapshot.as_ref().ok_or(QueryError::Failed)?;
        let date = |v| (1..=MAX_DATE_SECS).contains(&v);
        let valid = |v: &str| v.len() <= 1024 && !v.chars().any(char::is_control);
        let source_matches = matches!(
            (s.view.as_str(), s.source.as_str()),
            ("accounts", "passwd")
                | ("sessions", "utmp" | "logind")
                | ("history", "wtmp" | "journal")
                | ("failures", "btmp" | "journal")
        );
        if !date(s.collected_at_secs)
            || !source_matches
            || s.warnings.len() > 16
            || !s.warnings.iter().all(|w| valid(w))
            || s.accounts.len() + s.sessions.len() + s.failures.len() > pilotd_proto::MAX_USERS_ROWS
            || s.accounts.iter().any(|r| {
                s.view != "accounts"
                    || r.user.is_empty()
                    || ![
                        &r.user,
                        &r.home,
                        &r.shell,
                        &r.primary_group,
                        &r.status,
                        &r.last_host,
                        &r.last_tty,
                        &r.last_source,
                    ]
                    .iter()
                    .all(|x| valid(x))
                    || !r.last_login.is_none_or(date)
                    || r.groups.len() > 128
                    || !r.groups.iter().all(|g| valid(g))
            })
            || s.sessions.iter().any(|r| {
                !matches!(s.view.as_str(), "sessions" | "history")
                    || r.user.is_empty()
                    || ![&r.user, &r.tty, &r.host].iter().all(|x| valid(x))
                    || !date(r.login)
                    || r.logout.is_some_and(|t| t < r.login || !date(t))
                    || r.idle_secs
                        .is_some_and(|t| !(0..=MAX_DATE_SECS).contains(&t))
            })
            || s.failures.iter().any(|r| {
                s.view != "failures"
                    || !date(r.time)
                    || ![&r.user, &r.host, &r.reason].iter().all(|x| valid(x))
            })
        {
            return Err(QueryError::Failed);
        }
        Ok(self)
    }
}

impl<S: Snapshot> SnapshotPeer<S> {
    pub(crate) async fn shared_snapshot(&self) -> Result<S, QueryError> {
        self.shared_query(0, S::Request::default()).await
    }
}

impl Snapshot for pilotd_proto::v1::HardwareAssetsResponse {
    type Request = pilotd_proto::v1::HardwareAssetsRequest;
    fn bind(request: &mut Self::Request, request_id: u64) {
        request.request_id = request_id;
    }
    fn request_id(&self) -> u64 {
        self.request_id
    }
    fn validate(self) -> Result<Self, QueryError> {
        use pilotd_proto::hardware_limits::*;
        if self.encoded_len() > MAX_RESPONSE_BYTES {
            return Err(QueryError::Failed);
        }
        check_error(&self.error)?;
        let sys = self.system.as_ref().ok_or(QueryError::Failed)?;
        let safe = |values: &[&str]| {
            values
                .iter()
                .all(|s| s.len() <= MAX_TEXT && !s.chars().any(char::is_control))
        };
        let allowed = |s: &str| (self.identifiers_allowed || s.is_empty()) && safe(&[s]);
        let hex =
            |s: &str, n| s.is_empty() || (s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if !(1..=MAX_DATE_SECS).contains(&self.collected_at_secs)
            || self.memory.len() > MAX_SLOTS
            || self.pci.len() > MAX_PCI
            || self.usb.len() > MAX_USB
            || self.nics.len() > MAX_NICS
            || self.warnings.len() > 32
            || self.warnings.iter().any(|w| {
                !matches!(
                    w.split_once(':'),
                    Some((
                        "cpu" | "board" | "memory" | "pci" | "usb" | "nics" | "bios",
                        "unavailable" | "permission" | "partial" | "truncated"
                    ))
                )
            })
            || !safe(&[
                &sys.cpu_model,
                &sys.cpu_vendor,
                &sys.arch,
                &sys.microcode,
                &sys.vendor,
                &sys.product,
                &sys.board_vendor,
                &sys.board_model,
                &sys.board_version,
                &sys.bios_vendor,
                &sys.bios_version,
                &sys.bios_date,
                &sys.boot_mode,
            ])
            || !allowed(&sys.serial)
            || !allowed(&sys.uuid)
            || !allowed(&sys.board_serial)
            || self.memory.iter().any(|m| {
                !allowed(&m.serial)
                    || !safe(&[
                        &m.locator,
                        &m.bank,
                        &m.kind,
                        &m.form_factor,
                        &m.manufacturer,
                        &m.part_number,
                    ])
                    || m.size_bytes
                        .is_some_and(|n| n == 0 || n > (1 << 53) - 1 || m.present != Some(true))
            })
            || self.pci.iter().any(|p| {
                p.address.is_empty()
                    || !allowed(&p.serial)
                    || !safe(&[&p.address, &p.class_name, &p.vendor, &p.model, &p.driver])
                    || !hex(&p.vendor_id, 4)
                    || !hex(&p.device_id, 4)
                    || !hex(&p.class_code, 6)
            })
            || self.usb.iter().any(|u| {
                u.port.is_empty()
                    || !allowed(&u.serial)
                    || !hex(&u.vendor_id, 4)
                    || !hex(&u.product_id, 4)
                    || !safe(&[
                        &u.port,
                        &u.manufacturer,
                        &u.product,
                        &u.speed_mbps,
                        &u.drivers,
                    ])
            })
            || self.nics.iter().any(|n| {
                n.name.is_empty()
                    || (!n.mac.is_empty() && (!self.identifiers_allowed || n.mac.len() != 6))
                    || !safe(&[
                        &n.name,
                        &n.bus,
                        &n.model,
                        &n.driver,
                        &n.driver_version,
                        &n.firmware,
                    ])
            })
        {
            return Err(QueryError::Failed);
        }
        Ok(self)
    }
}

impl Snapshot for PortsResponse {
    type Request = PortsRequest;
    fn bind(request: &mut PortsRequest, request_id: u64) {
        request.request_id = request_id;
    }
    fn request_id(&self) -> u64 {
        self.request_id
    }
    fn validate(self) -> Result<Self, QueryError> {
        use pilotd_proto::ports_limits::*;
        use pilotd_proto::validate::valid_systemd_service_name;
        if self.encoded_len() > MAX_RESPONSE_BYTES || self.endpoints.len() > MAX_ENDPOINTS {
            return Err(QueryError::Failed);
        }
        if self.error == "unsupported" {
            return Err(QueryError::Unsupported);
        }
        check_error(&self.error)?;
        if !(1..=MAX_DATE_SECS).contains(&self.collected_at_secs) {
            return Err(QueryError::Failed);
        }
        let label = |s: &str| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control);
        let mut seen = std::collections::HashSet::new();
        let mut owners = 0;
        for row in &self.endpoints {
            owners += row.owners.len();
            if owners > MAX_OWNERS
                || (self.owners_restricted && !row.owners.is_empty())
                || !matches!(row.protocol.as_str(), "tcp" | "udp")
                || !matches!(row.address.len(), 4 | 16)
                || !(1..=65535).contains(&row.port)
                || !seen.insert((&row.protocol, &row.address, row.port, row.ifindex))
                || row.owners.iter().any(|owner| {
                    !(1..=i32::MAX as u32).contains(&owner.pid)
                        || !label(&owner.name)
                        || !label(&owner.user)
                        || owner
                            .unit
                            .as_ref()
                            .is_some_and(|name| !valid_systemd_service_name(name, false))
                })
            {
                return Err(QueryError::Failed);
            }
        }
        Ok(self)
    }
}

impl Snapshot for DiskResponse {
    type Request = DiskRequest;
    fn bind(request: &mut Self::Request, request_id: u64) {
        request.request_id = request_id;
    }
    fn request_id(&self) -> u64 {
        self.request_id
    }
    fn validate(self) -> Result<Self, QueryError> {
        use pilotd_proto::disk_limits::{
            MAX_ITEMS, MAX_NAME_BYTES, MAX_PATH_BYTES, MAX_RESPONSE_BYTES,
        };
        if self.encoded_len() > MAX_RESPONSE_BYTES
            || self.devices.len() > MAX_ITEMS
            || self.filesystems.len() > MAX_ITEMS
            || self.subvolumes.len() > MAX_ITEMS
        {
            return Err(QueryError::Failed);
        }
        check_error(&self.error)?;
        let name = |s: &str| {
            !s.is_empty() && s.len() <= MAX_NAME_BYTES && !s.chars().any(char::is_control)
        };
        let names = |items: &[String]| items.len() <= MAX_ITEMS && items.iter().all(|s| name(s));
        let path = |s: &str| {
            s.starts_with('/') && s.len() <= MAX_PATH_BYTES && !s.chars().any(char::is_control)
        };
        let mounts = |items: &[String]| {
            !items.is_empty() && items.len() <= MAX_ITEMS && items.iter().all(|s| path(s))
        };
        if !(1..=MAX_DATE_SECS).contains(&self.collected_at_secs)
            || self.devices.iter().any(|d| {
                !name(&d.name)
                    || !name(&d.kind)
                    || (!d.model.is_empty() && !name(&d.model))
                    || !names(&d.parents)
            })
            || self.filesystems.iter().any(|fs| {
                let usage_ok = match (fs.total_bytes, fs.used_bytes, fs.available_bytes) {
                    (Some(total), Some(used), Some(available)) => {
                        used <= total && available <= total
                    }
                    (None, None, None) => true,
                    _ => false,
                };
                !name(&fs.id)
                    || !name(&fs.fs_type)
                    || !names(&fs.devices)
                    || !mounts(&fs.mount_points)
                    || !usage_ok
            })
            || self.subvolumes.iter().any(|v| {
                let quota_ok = match (
                    v.quota_status.as_str(),
                    v.referenced_bytes,
                    v.exclusive_bytes,
                ) {
                    ("ok", Some(referenced), Some(exclusive)) => exclusive <= referenced,
                    (
                        "disabled" | "simple" | "inconsistent" | "unavailable"
                        | "permission_denied",
                        None,
                        None,
                    ) => true,
                    _ => false,
                };
                !name(&v.filesystem_id) || !path(&v.path) || !mounts(&v.mount_points) || !quota_ok
            })
        {
            return Err(QueryError::Failed);
        }
        Ok(self)
    }
}

impl Snapshot for FirewallResponse {
    type Request = FirewallRequest;

    fn bind(request: &mut Self::Request, request_id: u64) {
        request.request_id = request_id;
    }

    fn request_id(&self) -> u64 {
        self.request_id
    }

    fn validate(self) -> Result<Self, QueryError> {
        if self.reply_json.len() > MAX_FIREWALL_RESPONSE_BYTES
            || self.encoded_len() > MAX_RESPONSE_FRAME
        {
            return Err(QueryError::TooLarge);
        }
        if !self.error.is_empty() && !self.reply_json.is_empty() {
            return Err(QueryError::InvalidResponse);
        }
        match self.error.as_str() {
            "unsupported" => Err(QueryError::Unsupported),
            "unavailable" => Err(QueryError::Unavailable),
            "disabled" => Err(QueryError::Disabled),
            "too_large" => Err(QueryError::TooLarge),
            "invalid_response" => Err(QueryError::InvalidResponse),
            "invalid_request" | "stale" | "expired" | "conflict" => Ok(self),
            _ => {
                check_error(&self.error)?;
                Ok(self)
            }
        }
    }
}

impl SnapshotPeer<FirewallResponse> {
    pub(crate) async fn firewall(
        &self,
        request: FirewallRequest,
        authorize: impl FnOnce() -> bool,
    ) -> Result<FirewallResponse, QueryError> {
        self.send(request, false, authorize).await
    }
}

impl Snapshot for pilotd_proto::v1::PackagesResponse {
    type Request = pilotd_proto::v1::PackagesRequest;
    fn bind(r: &mut Self::Request, id: u64) {
        r.request_id = id;
    }
    fn request_id(&self) -> u64 {
        self.request_id
    }
    fn validate(self) -> Result<Self, QueryError> {
        if self.reply_json.len() > pilotd_packages::LIMIT {
            return Err(QueryError::Failed);
        }
        match self.error.as_str() {
            "unsupported" => return Err(QueryError::Unsupported),
            "unavailable" => return Err(QueryError::Unavailable),
            _ => check_error(&self.error)?,
        }
        Ok(self)
    }
}

impl SnapshotPeer<pilotd_proto::v1::PackagesResponse> {
    pub(crate) async fn package(
        &self,
        request: pilotd_proto::v1::PackagesRequest,
        authorize: impl FnOnce() -> bool,
    ) -> Result<pilotd_proto::v1::PackagesResponse, QueryError> {
        self.send(request, true, authorize).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotd_proto::v1::{DiskDevice, DiskSubvolume};

    #[test]
    fn hardware_identifiers_and_invalid_payloads() {
        use pilotd_proto::v1::{HardwareAssetsResponse, HardwareNic, HardwareSystem};
        let mut snapshot = HardwareAssetsResponse {
            collected_at_secs: 101,
            system: Some(HardwareSystem::default()),
            nics: vec![HardwareNic {
                name: "eth0".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(snapshot.clone().validate().is_ok());
        snapshot.system.as_mut().unwrap().serial = "test-serial".into();
        assert!(snapshot.clone().validate().is_err());
        snapshot.system.as_mut().unwrap().serial.clear();
        snapshot.nics[0].mac = vec![2, 1, 2, 3, 4, 5];
        assert!(snapshot.clone().validate().is_err());
        snapshot.identifiers_allowed = true;
        assert!(snapshot.clone().validate().is_ok());
        snapshot.nics[0].mac.pop();
        assert!(snapshot.clone().validate().is_err());
        snapshot.nics[0].mac.clear();
        snapshot.nics[0].driver = "bad\nname".into();
        assert!(snapshot.clone().validate().is_err());
        snapshot.nics[0].driver.clear();
        snapshot.warnings.push("not-a-code".into());
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn validate_port_identity_and_coverage() {
        use pilotd_proto::v1::{PortEndpoint, PortOwner};
        let mut snapshot = PortsResponse {
            collected_at_secs: 123,
            endpoints: vec![PortEndpoint {
                address: vec![127, 0, 0, 1],
                port: 8080,
                protocol: "tcp".into(),
                owners: vec![PortOwner {
                    pid: 1,
                    start_ticks: 222,
                    name: "proc".into(),
                    user: "user".into(),
                    unit: Some("example.service".into()),
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(snapshot.clone().validate().is_ok());
        snapshot.owners_restricted = true;
        assert!(snapshot.clone().validate().is_err());
        snapshot.owners_restricted = false;
        snapshot.endpoints[0].owners[0].unit = Some("../hidden.service".into());
        assert!(snapshot.clone().validate().is_err());
        snapshot.endpoints[0].owners.clear();
        snapshot.endpoints.push(snapshot.endpoints[0].clone());
        assert!(snapshot.clone().validate().is_err());
        snapshot.endpoints[1].port = 65536;
        assert!(snapshot.clone().validate().is_err());
        snapshot.endpoints[1].port = 22;
        snapshot.endpoints[1].address.pop();
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn reject_oversized_or_misleading_disk_data() {
        let mut snapshot = DiskResponse {
            collected_at_secs: 123,
            subvolumes: vec![DiskSubvolume {
                filesystem_id: "fs".into(),
                subvol_id: 256,
                path: "/@home".into(),
                mount_points: vec!["/home".into()],
                quota_status: "ok".into(),
                referenced_bytes: Some(20),
                exclusive_bytes: Some(0),
            }],
            ..Default::default()
        };
        assert!(snapshot.clone().validate().is_ok());
        snapshot.subvolumes[0].quota_status = "inconsistent".into();
        assert!(snapshot.clone().validate().is_err());
        snapshot.subvolumes.clear();
        snapshot.devices = vec![
            DiskDevice {
                name: "a".into(),
                kind: "disk".into(),
                ..Default::default()
            };
            pilotd_proto::disk_limits::MAX_ITEMS + 1
        ];
        assert!(snapshot.validate().is_err());
    }
}
