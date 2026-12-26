//! Pull snapshots share the authenticated connection, never the ingest path.
use axum::extract::{Path, State};
use axum::http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use pilotd_proto::process::Snapshot;
use pilotd_proto::v1::ProcessRequest;
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

static READERS: Semaphore = Semaphore::const_new(64);

#[derive(Serialize)]
struct Frame {
    session: String,
    #[serde(flatten)]
    body: Snapshot,
}

use super::{json_error, require_session_and_csrf, snapshot::request_error, WebState};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    scope: String,
    #[serde(default)]
    io: bool,
    #[serde(default)]
    threads: bool,
    #[serde(default)]
    inspect: bool,
}

pub(super) async fn query(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    query: Result<Json<Query>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let mut response = async {
        let (sid, _) = match require_session_and_csrf(&state, &headers) {
            Ok(info) => info,
            Err(response) => return response,
        };
        let Ok(Json(query)) = query else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        };
        let agent = query.scope == "agent";
        if !match query.scope.as_str() {
            "list" => !query.threads && !query.inspect,
            "agent" => !query.io && !(query.threads && query.inspect),
            _ => false,
        } {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        }
        let Ok(_reader) = READERS.try_acquire() else {
            return json_error(StatusCode::TOO_MANY_REQUESTS, "busy");
        };
        let (conn_id, peer) = match state.nodes.process_peer(&node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let session = URL_SAFE_NO_PAD.encode(digest(&SHA256, conn_id.as_bytes()));
        let request = ProcessRequest {
            scope: query.scope,
            io: query.io,
            threads: query.threads,
            inspect: query.inspect,
            ..Default::default()
        };
        let result = peer.process(request).await;
        if state.sessions.get(&sid).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        if !state.nodes.supports_process_on(&node_id, &conn_id) {
            return json_error(StatusCode::SERVICE_UNAVAILABLE, "offline");
        }
        let snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => return request_error(error),
        };
        if agent {
            return agent_response(
                session,
                query.threads,
                query.inspect,
                &snapshot.snapshot_json,
            );
        }
        list_response(session, query.io, &snapshot.snapshot_json)
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn agent_response(session: String, threads: bool, inspect: bool, bytes: &[u8]) -> Response {
    use serde_json::Value;
    let invalid = || json_error(StatusCode::BAD_GATEWAY, "failed");
    let Ok(mut data) = serde_json::from_slice::<Value>(bytes) else {
        return invalid();
    };
    if !data["sampled_at_ms"].is_u64() || !data["sampling_ms"].is_number() {
        return invalid();
    }
    if inspect {
        if data.get("memory").is_none() || data.get("fd_summary").is_none() {
            return invalid();
        }
    } else {
        if !data["pid"].is_u64()
            || !data["start_ticks"].is_string()
            || !data["resource"].is_object()
            || !data["transport"].is_object()
            || !data["modules"].is_array()
            || !data["min_interval_ms"]
                .as_u64()
                .is_some_and(|n| (1000..=10000).contains(&n))
        {
            return invalid();
        }
        if !threads {
            data["threads"] = Value::Null;
        }
        if !data["threads"].is_null()
            && !data["threads"]["rows"]
                .as_array()
                .is_some_and(|rows| rows.len() <= 128)
        {
            return invalid();
        }
    }
    data["session"] = Value::String(session);
    Json(data).into_response()
}

fn list_response(session: String, io: bool, bytes: &[u8]) -> Response {
    let Ok(mut body) = serde_json::from_slice::<Snapshot>(bytes) else {
        return json_error(StatusCode::BAD_GATEWAY, "failed");
    };
    if body.rows.len() > 2000
        || body.rows.len() > body.scanned
        || !(1000..=10000).contains(&body.min_interval_ms)
        || body.rows.iter().any(|row| {
            !(1..=i32::MAX as u32).contains(&row.pid)
                || row.start_ticks.parse::<u64>().is_err()
                || row.name.len() > 256
                || row.state.len() != 1
                || row.user.len() > 256
        })
    {
        return json_error(StatusCode::BAD_GATEWAY, "failed");
    }
    if !io || !body.io_available {
        for row in &mut body.rows {
            row.read_bps = None;
            row.write_bps = None;
        }
    }
    Json(Frame { session, body }).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_process_snapshot_is_a_gateway_error() {
        assert_eq!(
            list_response(String::new(), false, br#"{"rows":[]}"#).status(),
            StatusCode::BAD_GATEWAY
        );
    }
}
