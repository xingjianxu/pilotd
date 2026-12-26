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
    DiskSubvolumeDto,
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
        DhcpResponseDto::from,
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
        DiskResponseDto::from,
    )
    .await
}

async fn query<S: Snapshot, D: serde::Serialize>(
    state: &WebState,
    headers: &HeaderMap,
    node_id: &str,
    peer_for: fn(&NodeRegistry, &str) -> Result<SnapshotPeer<S>, QueryError>,
    convert: fn(S) -> D,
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
        let result = peer.query().await;
        if state.sessions.get(&session_id).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        match result {
            Ok(snapshot) => Json(convert(snapshot)).into_response(),
            Err(error) => request_error(error),
        }
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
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
