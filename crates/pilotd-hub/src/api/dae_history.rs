use axum::extract::{Path, Query, State};
use axum::http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;

use super::{json_error, now_ms, require_session, WebState};
use crate::storage::dae;

#[derive(Deserialize)]
pub(super) struct Range {
    start_ms: i64,
    end_ms: i64,
}

pub(super) async fn selections(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node): Path<String>,
    Query(range): Query<Range>,
) -> Response {
    if let Err(response) = require_session(&state, &headers) {
        return response;
    }
    if range.end_ms <= range.start_ms
        || range.end_ms.saturating_sub(range.start_ms) > super::MAX_HISTORY_SPAN_MS
    {
        return json_error(StatusCode::BAD_REQUEST, "invalid history time range");
    }
    let start_ms = range
        .start_ms
        .max(now_ms().saturating_sub(dae::RETENTION_MS));
    let db = state.db.clone();
    let mut response = match tokio::task::spawn_blocking(move || {
        db.with_read_conn(|conn| dae::query(conn, &node, start_ms, range.end_ms))
    })
    .await
    {
        Ok(Ok(events)) => Json(events).into_response(),
        _ => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "dae selection history unavailable",
        ),
    };
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
