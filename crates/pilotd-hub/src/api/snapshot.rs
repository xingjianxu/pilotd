use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::node::NodeRegistry;
use crate::snapshot::{QueryError, Snapshot, SnapshotPeer};
use pilotd_proto::v1::{DhcpResponse, DiskDevice, DiskFilesystem, DiskResponse, DiskSubvolume};

use super::dto::{
    DhcpLeaseDto, DhcpResponseDto, DiskDeviceDto, DiskFilesystemDto, DiskResponseDto,
    DiskSubvolumeDto, LoginFailureDto, UserAccountDto, UserSessionDto, UsersSnapshotDto,
};
use super::overview::{format_ip_bytes, format_mac_bytes};
use super::{json_error, require_session, WebState};

pub(super) async fn query_leases(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    query(
        &state,
        &headers,
        &node_id,
        NodeRegistry::dhcp_peer,
        Default::default(),
        |s| Ok(DhcpResponseDto::from(s)),
    )
    .await
}

pub(super) async fn query_disks(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    query(
        &state,
        &headers,
        &node_id,
        NodeRegistry::disk_peer,
        Default::default(),
        |s| Ok(DiskResponseDto::from(s)),
    )
    .await
}

pub(super) async fn query_dae(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((node_id, view)): Path<(String, String)>,
) -> Response {
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(32);
    let mut response = async {
        let (sid, _) = match require_session(&state, &headers) {
            Ok(auth) => auth,
            Err(response) => return response,
        };
        let Some(index) = crate::snapshot::dae_view_index(&view) else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_view");
        };
        let Ok(_reader) = READERS.try_acquire() else {
            return request_error(QueryError::Busy);
        };
        let (conn_id, peer) = match state.nodes.dae_peer(&node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let result = peer.dae_snapshot(index, &view).await;
        if state.sessions.get(&sid).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        if !state.nodes.supports_dae_on(&node_id, &conn_id) {
            return request_error(QueryError::Offline);
        }
        match result {
            Ok(snapshot) => Json(snapshot).into_response(),
            Err(error) => request_error(error),
        }
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn query_users(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path((node_id, view)): Path<(String, String)>,
) -> Response {
    if !matches!(
        view.as_str(),
        "accounts" | "sessions" | "history" | "failures"
    ) {
        return json_error(StatusCode::BAD_REQUEST, "invalid_view");
    }
    query(
        &state,
        &headers,
        &node_id,
        NodeRegistry::users_peer,
        pilotd_proto::v1::UsersRequest {
            request_id: 0,
            view: view.clone(),
        },
        |s| {
            s.snapshot
                .filter(|snapshot| snapshot.view == view)
                .map(UsersSnapshotDto::from)
                .ok_or(QueryError::Failed)
        },
    )
    .await
}

async fn query<S: Snapshot, D: serde::Serialize>(
    state: &WebState,
    headers: &HeaderMap,
    node_id: &str,
    peer_for: fn(&NodeRegistry, &str) -> Result<SnapshotPeer<S>, QueryError>,
    request: S::Request,
    convert: impl FnOnce(S) -> Result<D, QueryError>,
) -> Response {
    let mut response = async {
        let session_id = match require_session(state, headers) {
            Ok((session_id, _)) => session_id,
            Err(response) => return response,
        };
        let peer = match peer_for(&state.nodes, node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let result = peer.query(request).await;
        if state.sessions.get(&session_id).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        match result.and_then(convert) {
            Ok(snapshot) => Json(snapshot).into_response(),
            Err(error) => request_error(error),
        }
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

impl From<pilotd_proto::v1::users_snapshot::Account> for UserAccountDto {
    fn from(r: pilotd_proto::v1::users_snapshot::Account) -> Self {
        Self {
            user: r.user,
            uid: r.uid,
            gid: r.gid,
            primary_group: r.primary_group,
            groups: r.groups,
            home: r.home,
            shell: r.shell,
            status: r.status,
            last_login: r.last_login,
            last_host: r.last_host,
            last_tty: r.last_tty,
            last_source: r.last_source,
        }
    }
}

impl From<pilotd_proto::v1::users_snapshot::Session> for UserSessionDto {
    fn from(r: pilotd_proto::v1::users_snapshot::Session) -> Self {
        Self {
            user: r.user,
            tty: r.tty,
            host: r.host,
            login: r.login,
            logout: r.logout,
            idle_secs: r.idle_secs,
        }
    }
}

impl From<pilotd_proto::v1::users_snapshot::Failure> for LoginFailureDto {
    fn from(r: pilotd_proto::v1::users_snapshot::Failure) -> Self {
        Self {
            user: r.user,
            host: r.host,
            reason: r.reason,
            time: r.time,
        }
    }
}

impl From<pilotd_proto::v1::UsersSnapshot> for UsersSnapshotDto {
    fn from(r: pilotd_proto::v1::UsersSnapshot) -> Self {
        Self {
            collected_at_secs: r.collected_at_secs,
            view: r.view,
            source: r.source,
            warnings: r.warnings,
            truncated: r.truncated,
            accounts: r.accounts.into_iter().map(Into::into).collect(),
            sessions: r.sessions.into_iter().map(Into::into).collect(),
            failures: r.failures.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<DhcpResponse> for DhcpResponseDto {
    fn from(snapshot: DhcpResponse) -> Self {
        DhcpResponseDto {
            collected_at_secs: snapshot.collected_at_secs,
            leases: snapshot
                .leases
                .into_iter()
                .map(|lease| DhcpLeaseDto {
                    ip: format_ip_bytes(&lease.ip).expect("validated IPv4 lease"),
                    mac: format_mac_bytes(&lease.mac),
                    hostname: lease.hostname,
                    client_id: lease.client_id,
                    expires_at_secs: lease.expires_at_secs,
                })
                .collect(),
            truncated: snapshot.truncated,
            malformed_lines: snapshot.malformed_lines,
        }
    }
}

impl From<DiskDevice> for DiskDeviceDto {
    fn from(value: DiskDevice) -> Self {
        Self {
            name: value.name,
            kind: value.kind,
            model: value.model,
            parents: value.parents,
            size_bytes: value.size_bytes,
        }
    }
}

impl From<DiskFilesystem> for DiskFilesystemDto {
    fn from(value: DiskFilesystem) -> Self {
        Self {
            id: value.id,
            fs_type: value.fs_type,
            devices: value.devices,
            mount_points: value.mount_points,
            total_bytes: value.total_bytes,
            used_bytes: value.used_bytes,
            available_bytes: value.available_bytes,
        }
    }
}

impl From<DiskSubvolume> for DiskSubvolumeDto {
    fn from(value: DiskSubvolume) -> Self {
        Self {
            filesystem_id: value.filesystem_id,
            subvol_id: value.subvol_id,
            path: value.path,
            mount_points: value.mount_points,
            quota_status: value.quota_status,
            referenced_bytes: value.referenced_bytes,
            exclusive_bytes: value.exclusive_bytes,
        }
    }
}

impl From<DiskResponse> for DiskResponseDto {
    fn from(value: DiskResponse) -> Self {
        Self {
            collected_at_secs: value.collected_at_secs,
            devices: value.devices.into_iter().map(Into::into).collect(),
            filesystems: value.filesystems.into_iter().map(Into::into).collect(),
            subvolumes: value.subvolumes.into_iter().map(Into::into).collect(),
            truncated: value.truncated,
            partial: value.partial,
        }
    }
}

pub(super) fn request_error(error: QueryError) -> Response {
    let status = match error {
        QueryError::Denied | QueryError::PermissionDenied | QueryError::Disabled => {
            StatusCode::FORBIDDEN
        }
        QueryError::NotFound => StatusCode::NOT_FOUND,
        QueryError::Offline | QueryError::Unavailable | QueryError::Unconfigured => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        QueryError::Unsupported => StatusCode::NOT_IMPLEMENTED,
        QueryError::Busy => StatusCode::TOO_MANY_REQUESTS,
        QueryError::Failed | QueryError::InvalidResponse | QueryError::TooLarge => {
            StatusCode::BAD_GATEWAY
        }
        QueryError::Timeout => StatusCode::GATEWAY_TIMEOUT,
    };
    json_error(status, error.code())
}

pub(super) async fn query_ports(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    use super::dto::{PortEndpointDto, PortOwnerDto, PortsResponseDto};
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
    shared_snapshot(
        &state,
        &headers,
        &node_id,
        &READERS,
        NodeRegistry::ports_peer,
        NodeRegistry::supports_ports_on,
        |snapshot, conn_id| {
            Json(PortsResponseDto {
                session: super::process::connection_session(conn_id),
                collected_at_secs: snapshot.collected_at_secs,
                partial: snapshot.partial,
                truncated: snapshot.truncated,
                owners_restricted: snapshot.owners_restricted,
                owners_partial: snapshot.owners_partial,
                endpoints: snapshot
                    .endpoints
                    .into_iter()
                    .map(|row| PortEndpointDto {
                        protocol: row.protocol,
                        address: format_ip_bytes(&row.address).expect("validated IP address"),
                        port: row.port,
                        ifindex: row.ifindex,
                        owners: row
                            .owners
                            .into_iter()
                            .map(|owner| PortOwnerDto {
                                pid: owner.pid,
                                name: owner.name,
                                user: owner.user,
                                start_ticks: owner.start_ticks.to_string(),
                                unit: owner.unit,
                            })
                            .collect(),
                    })
                    .collect(),
            })
        },
    )
    .await
}

pub(super) async fn query_hardware_assets(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
    shared_snapshot(
        &state,
        &headers,
        &node_id,
        &READERS,
        NodeRegistry::hardware_assets_peer,
        NodeRegistry::supports_hardware_assets_on,
        |snapshot, _| Json(super::dto::HardwareAssetsResponseDto::from(snapshot)),
    )
    .await
}

type ConnectedPeer<S> = fn(&NodeRegistry, &str) -> Result<(String, SnapshotPeer<S>), QueryError>;

async fn shared_snapshot<S: Snapshot, D: serde::Serialize>(
    state: &WebState,
    headers: &HeaderMap,
    node_id: &str,
    readers: &tokio::sync::Semaphore,
    peer_for: ConnectedPeer<S>,
    current: fn(&NodeRegistry, &str, &str) -> bool,
    render: impl FnOnce(S, &str) -> Json<D>,
) -> Response {
    let mut response = async {
        let (sid, _) = match require_session(state, headers) {
            Ok(auth) => auth,
            Err(response) => return response,
        };
        let Ok(_reader) = readers.try_acquire() else {
            return request_error(QueryError::Busy);
        };
        let (conn_id, peer) = match peer_for(&state.nodes, node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let result = peer.shared_snapshot().await;
        if state.sessions.get(&sid).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        if !current(&state.nodes, node_id, &conn_id) {
            return request_error(QueryError::Offline);
        }
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => return request_error(error),
        };
        render(snapshot, &conn_id).into_response()
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

impl From<pilotd_proto::v1::HardwareSystem> for super::dto::HardwareSystemDto {
    fn from(r: pilotd_proto::v1::HardwareSystem) -> Self {
        Self {
            cpu_model: r.cpu_model,
            cpu_vendor: r.cpu_vendor,
            arch: r.arch,
            sockets: r.sockets,
            cores: r.cores,
            threads: r.threads,
            microcode: r.microcode,
            vendor: r.vendor,
            product: r.product,
            serial: r.serial,
            uuid: r.uuid,
            board_vendor: r.board_vendor,
            board_model: r.board_model,
            board_version: r.board_version,
            board_serial: r.board_serial,
            bios_vendor: r.bios_vendor,
            bios_version: r.bios_version,
            bios_date: r.bios_date,
            boot_mode: r.boot_mode,
        }
    }
}

impl From<pilotd_proto::v1::HardwareMemory> for super::dto::HardwareMemoryDto {
    fn from(r: pilotd_proto::v1::HardwareMemory) -> Self {
        Self {
            slot: r.slot,
            locator: r.locator,
            bank: r.bank,
            present: r.present,
            size_bytes: r.size_bytes,
            kind: r.kind,
            form_factor: r.form_factor,
            speed_mts: r.speed_mts,
            configured_mts: r.configured_mts,
            manufacturer: r.manufacturer,
            part_number: r.part_number,
            serial: r.serial,
        }
    }
}

impl From<pilotd_proto::v1::HardwarePci> for super::dto::HardwarePciDto {
    fn from(r: pilotd_proto::v1::HardwarePci) -> Self {
        Self {
            address: r.address,
            class_code: r.class_code,
            class_name: r.class_name,
            vendor_id: r.vendor_id,
            device_id: r.device_id,
            vendor: r.vendor,
            model: r.model,
            driver: r.driver,
            serial: r.serial,
        }
    }
}

impl From<pilotd_proto::v1::HardwareUsb> for super::dto::HardwareUsbDto {
    fn from(r: pilotd_proto::v1::HardwareUsb) -> Self {
        Self {
            port: r.port,
            vendor_id: r.vendor_id,
            product_id: r.product_id,
            manufacturer: r.manufacturer,
            product: r.product,
            speed_mbps: r.speed_mbps,
            drivers: r.drivers,
            serial: r.serial,
        }
    }
}

impl From<pilotd_proto::v1::HardwareNic> for super::dto::HardwareNicDto {
    fn from(r: pilotd_proto::v1::HardwareNic) -> Self {
        Self {
            name: r.name,
            bus: r.bus,
            model: r.model,
            mac: format_mac_bytes(&r.mac),
            driver: r.driver,
            driver_version: r.driver_version,
            firmware: r.firmware,
        }
    }
}

impl From<pilotd_proto::v1::HardwareAssetsResponse> for super::dto::HardwareAssetsResponseDto {
    fn from(r: pilotd_proto::v1::HardwareAssetsResponse) -> Self {
        Self {
            collected_at_secs: r.collected_at_secs,
            identifiers_allowed: r.identifiers_allowed,
            system: r.system.expect("validated hardware summary").into(),
            memory: r.memory.into_iter().map(Into::into).collect(),
            pci: r.pci.into_iter().map(Into::into).collect(),
            usb: r.usb.into_iter().map(Into::into).collect(),
            nics: r.nics.into_iter().map(Into::into).collect(),
            warnings: r.warnings,
            truncated: r.truncated,
        }
    }
}
