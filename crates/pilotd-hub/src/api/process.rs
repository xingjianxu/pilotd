//! Pull snapshots share the authenticated connection, never the ingest path.
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::{Extension, Path, State};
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
use tracing::info;

use crate::snapshot::QueryError;

static READERS: Semaphore = Semaphore::const_new(64);
static NEXT_ACTION_AUDIT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize)]
struct Frame<T> {
    session: String,
    #[serde(flatten)]
    body: T,
}

use super::{
    json_error, peer_ip, require_session_and_csrf, snapshot::request_error, PeerAddr, WebState,
};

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
    pid: Option<u32>,
    start_ticks: Option<String>,
    session: Option<String>,
    signal: Option<Signal>,
    ticket: Option<String>,
}

pub(super) async fn query(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    source: Option<Extension<PeerAddr>>,
    query: Result<Json<Query>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let mut response = async {
        let (sid, auth) = match require_session_and_csrf(&state, &headers) {
            Ok(info) => info,
            Err(response) => return response,
        };
        let Ok(Json(query)) = query else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        };
        let Ok(_reader) = READERS.try_acquire() else {
            return json_error(StatusCode::TOO_MANY_REQUESTS, "busy");
        };
        if matches!(
            query.scope.as_str(),
            "permissions" | "prepare" | "commit" | "observe" | "cancel"
        ) {
            let Some(action) = ActionQuery::from_query(query, auth.process_actor) else {
                return json_error(StatusCode::BAD_REQUEST, "invalid_request");
            };
            return run_action(&state, &node_id, &sid, peer_ip(source), action).await;
        }
        if query.signal.is_some() || query.ticket.is_some() {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        }
        let is_list = query.scope == "list";
        let Ok(target) = query.target() else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum Signal {
    Term,
    Kill,
    Stop,
    Cont,
}

impl Signal {
    fn name(self) -> &'static str {
        match self {
            Self::Term => "TERM",
            Self::Kill => "KILL",
            Self::Stop => "STOP",
            Self::Cont => "CONT",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionScope {
    Permissions,
    Prepare,
    Commit,
    Observe,
    Cancel,
}

struct ActionQuery {
    scope: ActionScope,
    request: ProcessRequest,
    session: String,
    signal: Option<Signal>,
}

fn valid_ticket(ticket: &str) -> bool {
    ticket.len() == 48
        && ticket
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl ActionQuery {
    fn from_query(query: Query, actor: String) -> Option<Self> {
        use ActionScope::*;
        let scope = match query.scope.as_str() {
            "permissions" => Permissions,
            "prepare" => Prepare,
            "commit" => Commit,
            "observe" => Observe,
            "cancel" => Cancel,
            _ => return None,
        };
        let (pid, ticks, session) = (query.pid?, query.start_ticks?, query.session?);
        let start_ticks = ticks.parse::<u64>().ok()?;
        if !(1..=i32::MAX as u32).contains(&pid)
            || ticks != start_ticks.to_string()
            || session.len() != 43
            || query.io
            || query.threads
            || query.inspect
        {
            return None;
        }
        match (scope, query.signal, query.ticket.as_deref()) {
            (Permissions, None, None) | (Prepare, Some(_), None) => {}
            (Commit | Observe | Cancel, Some(_), Some(ticket)) if valid_ticket(ticket) => {}
            _ => return None,
        }
        Some(Self {
            session,
            scope,
            signal: query.signal,
            request: ProcessRequest {
                pid,
                start_ticks,
                scope: query.scope,
                signal: query.signal.map_or("", Signal::name).into(),
                ticket: query.ticket.unwrap_or_default(),
                actor,
                ..Default::default()
            },
        })
    }
}

struct ActionAudit<'a> {
    request_id: u64,
    node_id: &'a str,
    source: IpAddr,
    signal: Signal,
    pid: u32,
    start_ticks: u64,
    result: &'static str,
}

impl Drop for ActionAudit<'_> {
    fn drop(&mut self) {
        info!(
            request_id = self.request_id,
            node_id = ?self.node_id,
            source = %self.source,
            signal = self.signal.name(),
            pid = self.pid,
            start_ticks = self.start_ticks,
            result = self.result,
            "process signal"
        );
    }
}

fn action_error(code: &str) -> Option<(StatusCode, &'static str)> {
    Some(match code {
        "invalid_request" => (StatusCode::BAD_REQUEST, "invalid_request"),
        "protected" => (StatusCode::FORBIDDEN, "protected"),
        "managed" => (StatusCode::FORBIDDEN, "managed"),
        "target_changed" => (StatusCode::CONFLICT, "target_changed"),
        "ticket_expired" => (StatusCode::GONE, "ticket_expired"),
        "result_unknown" => (StatusCode::GATEWAY_TIMEOUT, "result_unknown"),
        _ => return None,
    })
}

async fn run_action(
    state: &WebState,
    node_id: &str,
    sid: &str,
    source: IpAddr,
    action: ActionQuery,
) -> Response {
    let is_commit = action.scope == ActionScope::Commit;
    let mut audit = action
        .signal
        .filter(|_| is_commit)
        .map(|signal| ActionAudit {
            request_id: NEXT_ACTION_AUDIT_ID.fetch_add(1, Ordering::Relaxed),
            node_id,
            source,
            signal,
            pid: action.request.pid,
            start_ticks: action.request.start_ticks,
            result: "result_unknown",
        });

    let (conn_id, peer) = match state.nodes.process_peer(node_id) {
        Ok(peer) => peer,
        Err(error) => {
            if let Some(audit) = &mut audit {
                audit.result = error.code();
            }
            return request_error(error);
        }
    };
    let expected_session = URL_SAFE_NO_PAD.encode(digest(&SHA256, conn_id.as_bytes()));
    if action.session != expected_session {
        if let Some(audit) = &mut audit {
            audit.result = "target_changed";
        }
        return json_error(StatusCode::CONFLICT, "target_changed");
    }
    let request = action.request;
    let pid = request.pid;
    let start_ticks = request.start_ticks;
    let result = peer
        .process_action(request, || {
            state.sessions.get(sid).is_some() && state.nodes.supports_process_on(node_id, &conn_id)
        })
        .await;
    let response = match result {
        Ok(reply) if !reply.error.is_empty() => {
            let (status, error) =
                action_error(&reply.error).unwrap_or((StatusCode::BAD_GATEWAY, "failed"));
            if let Some(audit) = &mut audit {
                audit.result = error;
            }
            json_error(status, error)
        }
        Ok(reply) => match action_response(
            action.scope,
            action.signal,
            pid,
            start_ticks,
            &reply.snapshot_json,
        ) {
            Some(mut payload) => {
                if let Some(audit) = &mut audit {
                    audit.result = "sent";
                }
                payload["session"] = serde_json::Value::String(expected_session);
                Json(payload).into_response()
            }
            None if is_commit => json_error(StatusCode::GATEWAY_TIMEOUT, "result_unknown"),
            None => json_error(StatusCode::BAD_GATEWAY, "failed"),
        },
        Err(QueryError::Timeout | QueryError::Unavailable | QueryError::Failed) if is_commit => {
            json_error(StatusCode::GATEWAY_TIMEOUT, "result_unknown")
        }
        Err(error) => {
            if let Some(audit) = &mut audit {
                audit.result = error.code();
            }
            request_error(error)
        }
    };
    if state.sessions.get(sid).is_none() {
        return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
    }
    if !state.nodes.supports_process_on(node_id, &conn_id) {
        return if is_commit {
            json_error(StatusCode::GATEWAY_TIMEOUT, "result_unknown")
        } else {
            json_error(StatusCode::CONFLICT, "target_changed")
        };
    }
    response
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionReply {
    signals: Vec<Signal>,
    state: char,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedReply {
    ticket: String,
    expires_in_ms: u64,
    pid: u32,
    start_ticks: String,
    name: String,
    uid: u32,
    signal: Signal,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusReply {
    status: String,
    pid: u32,
    start_ticks: String,
    signal: Signal,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelReply {
    status: String,
}

fn action_response(
    scope: ActionScope,
    signal: Option<Signal>,
    pid: u32,
    start_ticks: u64,
    payload: &[u8],
) -> Option<serde_json::Value> {
    use ActionScope::*;
    let identity_matches = |actual_pid, ticks: &str, actual_signal| {
        actual_pid == pid && ticks == start_ticks.to_string() && Some(actual_signal) == signal
    };
    // An agent's successful action replies are small and contain only this envelope.
    if payload.len() > 2048 {
        return None;
    }
    match scope {
        Permissions => {
            let reply = serde_json::from_slice::<PermissionReply>(payload).ok()?;
            if reply.signals.len() > 4 || !matches!(reply.state, 'D' | 'I' | 'R' | 'S' | 'T') {
                return None;
            }
            serde_json::to_value(reply).ok()
        }
        Prepare => {
            let reply = serde_json::from_slice::<PreparedReply>(payload).ok()?;
            if !identity_matches(reply.pid, &reply.start_ticks, reply.signal)
                || !valid_ticket(&reply.ticket)
                || !(1..=10_000).contains(&reply.expires_in_ms)
                || reply.uid == 0
                || reply.name.len() > 256
                || reply.name.chars().any(char::is_control)
            {
                return None;
            }
            serde_json::to_value(reply).ok()
        }
        Commit | Observe => {
            let reply = serde_json::from_slice::<StatusReply>(payload).ok()?;
            if !identity_matches(reply.pid, &reply.start_ticks, reply.signal) {
                return None;
            }
            match (scope, reply.status.as_str(), reply.signal) {
                (_, "sent", _)
                | (Observe, "exited", _)
                | (Observe, "stopped", Signal::Stop)
                | (Observe, "continued", Signal::Cont) => serde_json::to_value(reply).ok(),
                _ => None,
            }
        }
        Cancel => {
            let reply = serde_json::from_slice::<CancelReply>(payload).ok()?;
            if reply.status != "cancelled" {
                return None;
            }
            serde_json::to_value(reply).ok()
        }
    }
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
    #[test]
    fn validates_action_shape_and_injects_the_actor() {
        let session = "a".repeat(43);
        let ticket = "ab".repeat(24);
        let query = |body: serde_json::Value| serde_json::from_value::<Query>(body).unwrap();
        let mut body = serde_json::json!({
            "scope": "commit", "pid": 20, "start_ticks": "987", "session": session,
            "signal": "TERM", "ticket": ticket,
        });
        let accepted = ActionQuery::from_query(query(body.clone()), "trusted".into()).unwrap();
        assert_eq!(accepted.request.actor, "trusted");
        assert_eq!(accepted.request.start_ticks, 987);
        let mut injected = body.clone();
        injected["actor"] = serde_json::json!("provided-by-client");
        assert!(serde_json::from_value::<Query>(injected).is_err());

        body["start_ticks"] = serde_json::json!("0987");
        assert!(ActionQuery::from_query(query(body.clone()), "trusted".into()).is_none());
        body["start_ticks"] = serde_json::json!("987");
        body["ticket"] = serde_json::json!("too-short");
        assert!(ActionQuery::from_query(query(body), "trusted".into()).is_none());
    }

    #[test]
    fn action_replies_use_only_expected_fields_and_target() {
        let body = br#"{"pid":20,"start_ticks":"987","signal":"STOP","status":"sent"}"#;
        assert!(action_response(ActionScope::Commit, Some(Signal::Stop), 20, 987, body).is_some());
        assert!(action_response(ActionScope::Commit, Some(Signal::Stop), 21, 987, body).is_none());
        assert!(action_response(ActionScope::Commit, Some(Signal::Term), 20, 987, body).is_none());
        let untrusted =
            br#"{"pid":20,"start_ticks":"987","signal":"STOP","status":"sent","actor":"private"}"#;
        assert!(
            action_response(ActionScope::Commit, Some(Signal::Stop), 20, 987, untrusted).is_none()
        );
        let stopped = br#"{"pid":20,"start_ticks":"987","signal":"STOP","status":"stopped"}"#;
        assert!(
            action_response(ActionScope::Commit, Some(Signal::Stop), 20, 987, stopped).is_none()
        );
        assert!(
            action_response(ActionScope::Observe, Some(Signal::Stop), 20, 987, stopped).is_some()
        );
    }

    #[test]
    fn actor_marker_is_distinct_from_the_web_credentials() {
        let store = crate::auth::SessionStore::new(60);
        let first = store.create().unwrap();
        let second = store.create().unwrap();
        let marker = store
            .verify_csrf(&first.session_id, &first.csrf_token)
            .unwrap()
            .process_actor;
        assert_ne!(marker, first.session_id);
        assert_ne!(marker, first.csrf_token);
        assert_eq!(marker, store.get(&first.session_id).unwrap().process_actor);
        assert_ne!(marker, store.get(&second.session_id).unwrap().process_actor);
        store.logout(&first.session_id);
        assert!(store.get(&first.session_id).is_none());
    }
}
