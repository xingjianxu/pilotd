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
        QueryError::Denied | QueryError::PermissionDenied => StatusCode::FORBIDDEN,
        QueryError::NotFound => StatusCode::NOT_FOUND,
        QueryError::Offline | QueryError::Unavailable | QueryError::Unconfigured => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        QueryError::Unsupported => StatusCode::NOT_IMPLEMENTED,
        QueryError::Busy => StatusCode::TOO_MANY_REQUESTS,
        QueryError::Failed => StatusCode::BAD_GATEWAY,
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
    // Also bound HTTP waiters sharing a single Agent response.
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);
    let mut response = async {
        let (sid, _) = match require_session(&state, &headers) {
            Ok(auth) => auth,
            Err(response) => return response,
        };
        let Ok(_reader) = READERS.try_acquire() else {
            return request_error(QueryError::Busy);
        };
        let (conn_id, peer) = match state.nodes.ports_peer(&node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let result = peer.ports().await;
        if state.sessions.get(&sid).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        if !state.nodes.supports_ports_on(&node_id, &conn_id) {
            return request_error(QueryError::Offline);
        }
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => return request_error(error),
        };
        Json(PortsResponseDto {
            session: super::process::connection_session(&conn_id),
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
        .into_response()
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
