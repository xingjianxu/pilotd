//! Pull snapshots share the authenticated connection, never the ingest path.
use axum::extract::{Path, State};
use axum::http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use pilotd_proto::process::{FdSummary, Inspection, Memory, Resources, Snapshot, Threads};
use pilotd_proto::v1::ProcessRequest;
use pilotd_proto::validate::valid_systemd_service_name;
use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

static READERS: Semaphore = Semaphore::const_new(64);

#[derive(Serialize)]
struct Frame<T> {
    session: String,
    #[serde(flatten)]
    body: T,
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
    pid: Option<u32>,
    start_ticks: Option<String>,
    session: Option<String>,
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
        let is_list = query.scope == "list";
        let Ok(target) = query.target() else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        };
        let Ok(_reader) = READERS.try_acquire() else {
            return json_error(StatusCode::TOO_MANY_REQUESTS, "busy");
        };
        let (conn_id, peer) = match state.nodes.process_peer(&node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let session = URL_SAFE_NO_PAD.encode(digest(&SHA256, conn_id.as_bytes()));
        if target.is_some() && query.session.as_deref() != Some(&session) {
            return json_error(StatusCode::CONFLICT, "stale_target");
        }
        let (pid, ticks) = target.unwrap_or_default();
        let request = ProcessRequest {
            scope: query.scope.clone(),
            io: query.io,
            threads: query.threads,
            inspect: query.inspect,
            pid,
            start_ticks: ticks,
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
        match snapshot.error.as_str() {
            "" => {}
            "stale_target" => return json_error(StatusCode::CONFLICT, "stale_target"),
            "cooldown" => return json_error(StatusCode::TOO_MANY_REQUESTS, "cooldown"),
            "invalid_request" => return json_error(StatusCode::BAD_REQUEST, "invalid_request"),
            _ => return json_error(StatusCode::BAD_GATEWAY, "failed"),
        }
        if query.scope == "agent" {
            return super::diagnostics::agent_response(
                session,
                query.threads,
                query.inspect,
                &snapshot.snapshot_json,
            );
        }
        if is_list {
            list_response(session, query.io, &snapshot.snapshot_json)
        } else {
            inspection_response(session, &query.scope, pid, ticks, &snapshot.snapshot_json)
        }
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

impl Query {
    fn target(&self) -> Result<Option<(u32, u64)>, ()> {
        if self.scope == "agent" {
            return if self.io
                || (self.threads && self.inspect)
                || self.pid.is_some()
                || self.start_ticks.is_some()
                || self.session.is_some()
            {
                Err(())
            } else {
                Ok(None)
            };
        }
        if self.threads || self.inspect {
            return Err(());
        }
        match self.scope.as_str() {
            "list"
                if self.pid.is_none() && self.start_ticks.is_none() && self.session.is_none() =>
            {
                Ok(None)
            }
            "detail" | "threads" | "memory" | "fds" if !self.io => {
                let pid = self.pid.filter(|pid| valid_pid(*pid)).ok_or(())?;
                let ticks = self
                    .start_ticks
                    .as_deref()
                    .and_then(decimal_u64)
                    .ok_or(())?;
                self.session
                    .as_ref()
                    .filter(|session| session.len() == 43)
                    .ok_or(())?;
                Ok(Some((pid, ticks)))
            }
            _ => Err(()),
        }
    }
}

fn valid_pid(pid: u32) -> bool {
    (1..=i32::MAX as u32).contains(&pid)
}

fn decimal_u64(value: &str) -> Option<u64> {
    if value.len() > 20 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn inspection_response(
    session: String,
    scope: &str,
    pid: u32,
    ticks: u64,
    bytes: &[u8],
) -> Response {
    match scope {
        "detail" => detail_frame::<Resources>(session, pid, ticks, bytes, valid_resources),
        "threads" => detail_frame::<Threads>(session, pid, ticks, bytes, valid_threads),
        "fds" => detail_frame::<FdSummary>(session, pid, ticks, bytes, valid_fds),
        "memory" => detail_frame::<Memory>(session, pid, ticks, bytes, |_| true),
        _ => json_error(StatusCode::BAD_REQUEST, "invalid_request"),
    }
}

fn detail_frame<T: serde::de::DeserializeOwned + Serialize>(
    session: String,
    pid: u32,
    ticks: u64,
    bytes: &[u8],
    validate: fn(&T) -> bool,
) -> Response {
    let Ok(body) = serde_json::from_slice::<Inspection<T>>(bytes) else {
        return json_error(StatusCode::BAD_GATEWAY, "failed");
    };
    if body.pid != pid
        || decimal_u64(&body.start_ticks) != Some(ticks)
        || !(1000..=10000).contains(&body.min_interval_ms)
        || body
            .unit
            .as_ref()
            .is_some_and(|name| !valid_systemd_service_name(name, false))
        || (body.can_view_logs && body.unit.is_none())
        || !validate(&body.data)
    {
        return json_error(StatusCode::BAD_GATEWAY, "failed");
    }
    Json(Frame { session, body }).into_response()
}

fn valid_resources(body: &Resources) -> bool {
    [
        Some(body.minor_faults.as_str()),
        Some(body.major_faults.as_str()),
        body.voluntary_context_switches.as_deref(),
        body.involuntary_context_switches.as_deref(),
        body.read_bytes.as_deref(),
        body.write_bytes.as_deref(),
        body.logical_read_bytes.as_deref(),
        body.logical_write_bytes.as_deref(),
    ]
    .into_iter()
    .flatten()
    .all(|value| decimal_u64(value).is_some())
        && body.io_error.as_ref().is_none_or(|code| {
            matches!(code.as_str(), "permission_denied" | "not_found" | "failed")
        })
}

fn valid_threads(body: &Threads) -> bool {
    body.threads.len() <= 128
        && body.unavailable as usize <= 128 - body.threads.len()
        && body.threads.iter().all(|row| {
            valid_pid(row.tid)
                && decimal_u64(&row.start_ticks).is_some()
                && row.name.len() <= 256
                && row.state.len() == 1
                && row.allowed_cpus.as_ref().is_none_or(|list| {
                    list.len() <= 256
                        && list
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || b",-".contains(&byte))
                })
        })
}

fn valid_fds(body: &FdSummary) -> bool {
    body.count <= 256
        && u64::from(body.count)
            == [
                body.sockets,
                body.pipes,
                body.anonymous,
                body.files_or_devices,
                body.unknown,
            ]
            .into_iter()
            .map(u64::from)
            .sum::<u64>()
        && body
            .soft_limit
            .as_ref()
            .is_none_or(|limit| limit == "unlimited" || decimal_u64(limit).is_some())
}

fn list_response(session: String, io: bool, bytes: &[u8]) -> Response {
    let Ok(mut body) = serde_json::from_slice::<Snapshot>(bytes) else {
        return json_error(StatusCode::BAD_GATEWAY, "failed");
    };
    if body.rows.len() > 2000
        || body.rows.len() > body.scanned
        || !(1000..=10000).contains(&body.min_interval_ms)
        || body.rows.iter().any(|row| {
            !valid_pid(row.pid)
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

    #[tokio::test]
    async fn inspection_checks_instance_and_projects_allowed_fields() {
        let frame = br#"{
            "pid": 42,
            "start_ticks": "91",
            "sampled_at_ms": 1700000000000,
            "min_interval_ms": 1000,
            "can_view_logs": false,
            "data": {"pss_bytes": 4096, "path": "/not-exposed"}
        }"#;
        let response = inspection_response("current".into(), "memory", 42, 91, frame);
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["session"], "current");
        assert_eq!(result["data"]["pss_bytes"], 4096);
        assert!(result["data"].get("path").is_none());
        assert_eq!(
            inspection_response("current".into(), "memory", 42, 92, frame).status(),
            StatusCode::BAD_GATEWAY,
        );
    }
}
