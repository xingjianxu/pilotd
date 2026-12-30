//! Request-scoped firewall access over the authenticated Agent connection.
use super::{
    json_error, require_session, require_session_and_csrf, snapshot::request_error, WebState,
};
use axum::{
    extract::{Path, Request, State},
    http::{header::CACHE_CONTROL, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use pilotd_proto::{firewall_limits::MAX_REQUEST_BYTES, v1::FirewallRequest};
use ring::digest::{Context, SHA256};
use serde::Deserialize;

use crate::snapshot::QueryError;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Preview,
    Apply,
    Confirm,
    Rollback,
    Restore,
}

#[derive(Deserialize)]
struct Command {
    action: Operation,
}

fn parse_command(body: &[u8]) -> Option<Operation> {
    if body.iter().find(|c| !c.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    serde_json::from_slice::<Command>(body)
        .ok()
        .map(|command| command.action)
}

fn bound_actor(session_actor: &str, conn_id: &str) -> String {
    let mut digest = Context::new(&SHA256);
    digest.update(b"pilotd/firewall/actor/v1\0");
    digest.update(session_actor.as_bytes());
    digest.update(b"\0");
    digest.update(conn_id.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.finish())
}

pub(super) async fn handle(
    State(state): State<WebState>,
    Path(node_id): Path<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let is_write = parts.method == Method::POST;
    let session = if is_write {
        require_session_and_csrf(&state, &parts.headers)
    } else {
        require_session(&state, &parts.headers)
    };
    let mut response = async {
        let (sid, auth) = match session {
            Ok(auth) => auth,
            Err(response) => return response,
        };
        if parts.uri.query().is_some() {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        }
        let (query_json, action) = if is_write {
            let Ok(body) = axum::body::to_bytes(body, MAX_REQUEST_BYTES).await else {
                return json_error(StatusCode::BAD_REQUEST, "invalid_request");
            };
            // The selector rejects duplicate actions. The node validates the
            // full operation, with the original JSON and no injected fields.
            let Some(action) = parse_command(&body) else {
                return json_error(StatusCode::BAD_REQUEST, "invalid_request");
            };
            (body.to_vec(), Some(action))
        } else {
            (br#"{"action":"snapshot"}"#.to_vec(), None)
        };
        let (conn_id, peer) = match state.nodes.firewall_peer(&node_id) {
            Ok(peer) => peer,
            Err(error) => return request_error(error),
        };
        let current = || {
            state.sessions.get(&sid).is_some()
                && state.nodes.supports_firewall_on(&node_id, &conn_id)
        };
        let reply = peer
            .firewall(
                FirewallRequest {
                    request_id: 0,
                    actor: bound_actor(&auth.process_actor, &conn_id),
                    query_json,
                },
                current,
            )
            .await;
        if let Some(action) = action {
            tracing::info!(%node_id, ?action, received = reply.is_ok(), "firewall request");
        }
        if state.sessions.get(&sid).is_none() {
            return json_error(StatusCode::UNAUTHORIZED, "invalid or expired session");
        }
        if !state.nodes.supports_firewall_on(&node_id, &conn_id) {
            return json_error(StatusCode::CONFLICT, "stale_connection");
        }
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => return request_error(error),
        };
        match reply.error.as_str() {
            "" => {}
            code @ "invalid_request" => return json_error(StatusCode::BAD_REQUEST, code),
            code @ ("stale" | "expired" | "conflict") => {
                return json_error(StatusCode::CONFLICT, code);
            }
            _ => return request_error(QueryError::Failed),
        }
        match serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(
            &reply.reply_json,
        ) {
            Ok(body) => Json(body).into_response(),
            Err(_) => request_error(QueryError::InvalidResponse),
        }
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_is_bound_to_session_and_connection() {
        let actor = bound_actor("session-a", "conn-a");
        assert_eq!(actor.len(), 43);
        assert_eq!(actor, bound_actor("session-a", "conn-a"));
        assert_ne!(actor, bound_actor("session-b", "conn-a"));
        assert_ne!(actor, bound_actor("session-a", "conn-b"));
    }

    #[test]
    fn operation_rejects_duplicate_and_unknown_actions() {
        for input in [
            br#"{"action":"preview","action":"apply"}"#.as_slice(),
            br#"{"action":"snapshot"}"#,
            br#"{"action":"exec"}"#,
            br#"["preview"]"#,
        ] {
            assert!(parse_command(input).is_none());
        }
        assert!(matches!(
            parse_command(br#"{"action":"preview","plan":{}}"#),
            Some(Operation::Preview)
        ));
    }
}
