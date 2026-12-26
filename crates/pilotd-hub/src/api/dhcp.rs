use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::dhcp::DhcpError;

use super::dto::{DhcpLeaseDto, DhcpResponseDto};
use super::overview::{format_ip_bytes, format_mac_bytes};
use super::{json_error, require_session, WebState};

pub(super) async fn query_leases(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    let mut response = query_leases_inner(&state, &headers, &node_id).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn query_leases_inner(state: &WebState, headers: &HeaderMap, node_id: &str) -> Response {
    let session_id = match require_session(state, headers) {
        Ok((session_id, _)) => session_id,
        Err(response) => return response,
    };
    let peer = match state.nodes.dhcp_peer(node_id) {
        Ok(peer) => peer,
        Err(error) => return request_error(error),
    };
    let result = peer.query().await;
    if state.sessions.get(&session_id).is_none() {
        return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    }
    match result {
        Ok(snapshot) => Json(DhcpResponseDto {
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
        })
        .into_response(),
        Err(error) => request_error(error),
    }
}

fn request_error(error: DhcpError) -> Response {
    let status = match error {
        DhcpError::Denied | DhcpError::PermissionDenied => StatusCode::FORBIDDEN,
        DhcpError::NotFound => StatusCode::NOT_FOUND,
        DhcpError::Offline | DhcpError::Unavailable | DhcpError::Unconfigured => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        DhcpError::Unsupported => StatusCode::NOT_IMPLEMENTED,
        DhcpError::Busy => StatusCode::TOO_MANY_REQUESTS,
        DhcpError::Failed => StatusCode::BAD_GATEWAY,
        DhcpError::Timeout => StatusCode::GATEWAY_TIMEOUT,
    };
    json_error(status, error.code())
}
