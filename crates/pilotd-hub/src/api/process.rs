//! Pull snapshots share the authenticated connection, never the ingest path.
use axum::extract::{Path, State};
use axum::http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use pilotd_proto::v1::ProcessRequest;
use ring::digest::{digest, SHA256};
use serde::Deserialize;
use serde_json::Value;

use super::{json_error, require_session_and_csrf, snapshot::request_error, WebState};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    scope: String,
    #[serde(default)]
    io: bool,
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
        if query.scope != "list" {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        }
        let (conn_id, peer) = match state.nodes.process_peer(&node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let session = URL_SAFE_NO_PAD.encode(digest(&SHA256, conn_id.as_bytes()));
        let request = ProcessRequest {
            scope: query.scope,
            io: query.io,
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
        let Ok(Value::Object(mut body)) = serde_json::from_slice(&snapshot.snapshot_json) else {
            return json_error(StatusCode::BAD_GATEWAY, "failed");
        };
        let valid_rows = body
            .get("rows")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.len() <= 2000
                    && rows.iter().all(|row| {
                        row["pid"]
                            .as_u64()
                            .is_some_and(|n| (1..=i32::MAX as u64).contains(&n))
                            && row["start_ticks"]
                                .as_str()
                                .is_some_and(|s| s.parse::<u64>().is_ok())
                            && row["name"].is_string()
                    })
            });
        if !valid_rows {
            return json_error(StatusCode::BAD_GATEWAY, "failed");
        }
        if !query.io {
            if let Some(rows) = body.get_mut("rows").and_then(Value::as_array_mut) {
                for row in rows {
                    row["read_bps"] = Value::Null;
                    row["write_bps"] = Value::Null;
                }
            }
        }
        body.insert("session".into(), Value::String(session));
        Json(body).into_response()
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
