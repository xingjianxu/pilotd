use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::time::Duration;

use axum::extract::{Extension, Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pilotd_proto::v1::{
    JournalEntry, SystemLogFilter, SystemdOperation, SystemdResponse, SystemdService,
};
use pilotd_proto::validate::valid_systemd_service_name;
use serde::Deserialize;
use tokio::sync::OwnedSemaphorePermit;
use tracing::info;

use crate::api::dto::{
    JournalEntryDto, SystemdActionDto, SystemdActionRequestDto, SystemdLogsResponseDto,
    SystemdServiceDto, SystemdServicesResponseDto, WsServerMessage,
};
use crate::systemd::{valid_journal_cursor, SystemdError, SystemdPeer};

use super::{json_error, peer_ip, require_session, require_session_and_csrf, PeerAddr, WebState};

const FOLLOW_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SystemdLogsQuery {
    unit: String,
    #[serde(default)]
    cursor: String,
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn request_error(error: SystemdError) -> Response {
    let status = match error {
        SystemdError::Invalid => StatusCode::BAD_REQUEST,
        SystemdError::UnknownNode | SystemdError::NotFound => StatusCode::NOT_FOUND,
        SystemdError::Unsupported => StatusCode::NOT_IMPLEMENTED,
        SystemdError::Unavailable | SystemdError::Offline => StatusCode::SERVICE_UNAVAILABLE,
        SystemdError::Busy => StatusCode::TOO_MANY_REQUESTS,
        SystemdError::Denied | SystemdError::PermissionDenied => StatusCode::FORBIDDEN,
        SystemdError::CursorExpired => StatusCode::GONE,
        SystemdError::Failed => StatusCode::BAD_GATEWAY,
        SystemdError::Timeout | SystemdError::ResultUnknown => StatusCode::GATEWAY_TIMEOUT,
    };
    no_store(json_error(status, error.code()))
}

fn services_response(services: Vec<SystemdService>) -> Response {
    no_store(
        Json(SystemdServicesResponseDto {
            services: services
                .into_iter()
                .map(|service| SystemdServiceDto {
                    name: service.name,
                    description: service.description,
                    active_state: service.active_state,
                    sub_state: service.sub_state,
                    unit_file_state: service.unit_file_state,
                    can_control: service.can_control,
                    can_log: service.can_log,
                })
                .collect(),
        })
        .into_response(),
    )
}

pub(super) async fn list_services(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Response {
    let session_id = match require_session(&state, &headers) {
        Ok((session_id, _)) => session_id,
        Err(response) => return no_store(response),
    };
    let peer = match state.nodes.systemd_peer(&node_id, false) {
        Ok(peer) => peer,
        Err(error) => return request_error(error),
    };
    let result = peer
        .request(SystemdOperation::List, String::new(), String::new())
        .await;
    if state.sessions.get(&session_id).is_none() {
        return no_store(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid or expired session",
        ));
    }
    match result {
        Ok(response) => services_response(response.services),
        Err(error) => request_error(error),
    }
}

struct ActionAudit<'a> {
    node_id: &'a str,
    unit: &'a str,
    action: &'static str,
    source: IpAddr,
    result: &'static str,
}

impl Drop for ActionAudit<'_> {
    fn drop(&mut self) {
        info!(
            source = %self.source,
            node_id = ?self.node_id,
            unit = %self.unit,
            action = self.action,
            result = self.result,
            "systemd action"
        );
    }
}

pub(super) async fn service_action(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    source: Option<Extension<PeerAddr>>,
    request: Result<Json<SystemdActionRequestDto>, axum::extract::rejection::JsonRejection>,
) -> Response {
    if let Err(response) = require_session_and_csrf(&state, &headers) {
        return no_store(response);
    }
    let Ok(Json(request)) = request else {
        return request_error(SystemdError::Invalid);
    };
    if !valid_systemd_service_name(&request.unit, false) {
        return request_error(SystemdError::Invalid);
    }
    let (operation, action) = match request.action {
        SystemdActionDto::Start => (SystemdOperation::Start, "start"),
        SystemdActionDto::Stop => (SystemdOperation::Stop, "stop"),
    };
    let mut audit = ActionAudit {
        node_id: &node_id,
        unit: &request.unit,
        action,
        source: peer_ip(source),
        result: SystemdError::ResultUnknown.code(),
    };
    let result = match state.nodes.systemd_peer(&node_id, false) {
        Ok(peer) => {
            peer.request(operation, request.unit.clone(), String::new())
                .await
        }
        Err(error) => Err(error),
    };
    audit.result = result.as_ref().map_or_else(|e| e.code(), |_| "ok");
    match result {
        Ok(response) => services_response(response.services),
        Err(error) => request_error(error),
    }
}

fn journal_entries(entries: Vec<JournalEntry>) -> Vec<JournalEntryDto> {
    entries
        .into_iter()
        .map(|entry| JournalEntryDto {
            cursor: entry.cursor,
            timestamp_ms: entry.timestamp_ms,
            priority: entry.priority,
            message: entry.message,
            source: entry.source,
            category: entry.category,
        })
        .collect()
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct SystemLogsQuery {
    category: String,
    max_priority: Option<u32>,
    cursor: String,
}

#[derive(Clone)]
pub(super) enum JournalTarget {
    Unit(String),
    System {
        subscription_id: u32,
        filter: SystemLogFilter,
    },
}

impl JournalTarget {
    fn valid(&self) -> bool {
        match self {
            Self::Unit(unit) => valid_systemd_service_name(unit, false),
            Self::System { filter, .. } => filter.valid(),
        }
    }

    fn is_system(&self) -> bool {
        matches!(self, Self::System { .. })
    }

    async fn request(
        &self,
        peer: &SystemdPeer,
        cursor: String,
        follow: bool,
    ) -> Result<SystemdResponse, SystemdError> {
        match self {
            Self::Unit(unit) => {
                peer.request(
                    if follow {
                        SystemdOperation::Follow
                    } else {
                        SystemdOperation::Logs
                    },
                    unit.clone(),
                    cursor,
                )
                .await
            }
            Self::System { filter, .. } => {
                let result = peer
                    .request_filtered(
                        if follow {
                            SystemdOperation::SystemFollow
                        } else {
                            SystemdOperation::SystemLogs
                        },
                        String::new(),
                        cursor,
                        Some(filter.clone()),
                    )
                    .await?;
                if result
                    .entries
                    .iter()
                    .any(|e| !filter.accepts(&e.category, e.priority))
                {
                    return Err(SystemdError::Failed);
                }
                Ok(result)
            }
        }
    }

    fn frame(
        &self,
        node_id: &str,
        entries: Vec<JournalEntryDto>,
        error: String,
    ) -> WsServerMessage {
        let node_id = node_id.chars().take(255).collect();
        match self {
            Self::Unit(unit) => WsServerMessage::Journal {
                node_id,
                unit: unit.chars().take(255).collect(),
                entries,
                error,
            },
            Self::System {
                subscription_id, ..
            } => WsServerMessage::SystemJournal {
                node_id,
                subscription_id: *subscription_id,
                entries,
                error,
            },
        }
    }
}

pub(super) async fn query_logs(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    query: Result<Query<SystemdLogsQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    read_logs(
        state,
        headers,
        node_id,
        query
            .ok()
            .map(|Query(q)| (JournalTarget::Unit(q.unit), q.cursor)),
    )
    .await
}

pub(super) async fn query_system_logs(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    query: Result<Query<SystemLogsQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    read_logs(
        state,
        headers,
        node_id,
        query.ok().map(|Query(q)| {
            (
                JournalTarget::System {
                    subscription_id: 0,
                    filter: SystemLogFilter {
                        category: q.category,
                        max_priority: q.max_priority,
                    },
                },
                q.cursor,
            )
        }),
    )
    .await
}

async fn read_logs(
    state: WebState,
    headers: HeaderMap,
    node_id: String,
    query: Option<(JournalTarget, String)>,
) -> Response {
    let session_id = match require_session(&state, &headers) {
        Ok((id, _)) => id,
        Err(response) => return no_store(response),
    };
    let Some((target, cursor)) = query else {
        return request_error(SystemdError::Invalid);
    };
    if !target.valid() || !valid_journal_cursor(&cursor) {
        return request_error(SystemdError::Invalid);
    }
    let peer = match state.nodes.systemd_peer(&node_id, target.is_system()) {
        Ok(peer) => peer,
        Err(error) => return request_error(error),
    };
    let result = target.request(&peer, cursor, false).await;
    if state.sessions.get(&session_id).is_none() {
        return no_store(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid or expired session",
        ));
    }
    match result {
        Ok(response) => no_store(
            Json(SystemdLogsResponseDto {
                entries: journal_entries(response.entries),
                has_more: response.has_more,
                scan_cursor: response.scan_cursor,
                newest_cursor: response.newest_cursor,
            })
            .into_response(),
        ),
        Err(error) => request_error(error),
    }
}

type JournalRequest = Pin<Box<dyn Future<Output = Result<SystemdResponse, SystemdError>> + Send>>;

pub(super) struct JournalFollow {
    node_id: String,
    target: JournalTarget,
    cursor: String,
    peer: SystemdPeer,
    pending: JournalRequest,
    _slot: OwnedSemaphorePermit,
}

impl JournalFollow {
    pub(super) fn start(
        state: &WebState,
        node_id: &str,
        target: &JournalTarget,
        cursor: String,
    ) -> Result<Self, SystemdError> {
        if node_id.is_empty()
            || node_id.len() > 255
            || !target.valid()
            || !valid_journal_cursor(&cursor)
        {
            return Err(SystemdError::Invalid);
        }
        let peer = state.nodes.systemd_peer(node_id, target.is_system())?;
        let slot = state.nodes.systemd.follow_slot()?;
        Ok(Self {
            node_id: node_id.to_owned(),
            pending: follow_request(peer.clone(), target.clone(), cursor.clone(), Duration::ZERO),
            target: target.clone(),
            cursor,
            peer,
            _slot: slot,
        })
    }

    pub(super) async fn next(&mut self) -> Result<SystemdResponse, SystemdError> {
        self.pending.as_mut().await
    }

    pub(super) fn advance(
        &mut self,
        response: SystemdResponse,
        max_frame_bytes: usize,
    ) -> Result<Option<String>, SystemdError> {
        let mut entries = journal_entries(response.entries);
        let mut frame = None;
        // A first follow without a boundary reads the tail backwards.
        // Otherwise advance over rejected candidates even on an empty page.
        let mut boundary = if self.cursor.is_empty() {
            response.newest_cursor
        } else {
            response.scan_cursor
        };
        // JSON escaping expands some journal messages. Keep the frame within the websocket
        // budget. Entries beyond the sent cursor are fetched on the next request.
        while !entries.is_empty() {
            let message = self.target.frame(&self.node_id, entries, String::new());
            let json = serde_json::to_string(&message).map_err(|_| SystemdError::Failed)?;
            entries = match message {
                WsServerMessage::Journal { entries, .. }
                | WsServerMessage::SystemJournal { entries, .. } => entries,
                _ => unreachable!(),
            };
            if json.len() <= max_frame_bytes {
                if boundary.is_empty() {
                    boundary.clone_from(&entries.last().expect("nonempty batch").cursor);
                }
                frame = Some(json);
                break;
            }
            boundary.clear();
            if entries.len() == 1 {
                return Err(SystemdError::Busy);
            }
            entries.truncate(entries.len() / 2);
        }
        if !boundary.is_empty() {
            self.cursor = boundary;
        }
        self.pending = follow_request(
            self.peer.clone(),
            self.target.clone(),
            self.cursor.clone(),
            FOLLOW_INTERVAL,
        );
        Ok(frame)
    }

    pub(super) fn error_frame(&self, error: SystemdError) -> String {
        journal_error(&self.node_id, &self.target, error)
    }
}

fn follow_request(
    peer: SystemdPeer,
    target: JournalTarget,
    cursor: String,
    delay: Duration,
) -> JournalRequest {
    Box::pin(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        target.request(&peer, cursor, true).await
    })
}

pub(super) fn journal_error(node_id: &str, target: &JournalTarget, error: SystemdError) -> String {
    serde_json::to_string(&target.frame(node_id, Vec::new(), error.code().into()))
        .expect("journal error frame is serializable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::StreamCancel, systemd::SystemdBroker};

    #[tokio::test]
    async fn follow_advances_over_filtered_rows_but_never_past_unsent_entries() {
        let broker = SystemdBroker::default();
        let (_conn, _stream) = broker.attach("conn".into(), StreamCancel::new()).unwrap();
        let mut follow = JournalFollow {
            node_id: "node".into(),
            target: JournalTarget::System {
                subscription_id: 7,
                filter: Default::default(),
            },
            cursor: "first".into(),
            peer: broker.peer("conn").unwrap(),
            pending: Box::pin(std::future::pending()),
            _slot: broker.follow_slot().unwrap(),
        };
        let empty = SystemdResponse {
            scan_cursor: "filtered".into(),
            ..Default::default()
        };
        assert!(follow.advance(empty, 1024).unwrap().is_none());
        assert_eq!(follow.cursor, "filtered");
        let response = SystemdResponse {
            entries: ["a", "b"]
                .into_iter()
                .map(|cursor| JournalEntry {
                    cursor: cursor.into(),
                    message: "x".repeat(600),
                    ..Default::default()
                })
                .collect(),
            scan_cursor: "after".into(),
            ..Default::default()
        };
        let frame = follow.advance(response, 1024).unwrap().unwrap();
        let json: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(json["type"], "system_journal");
        assert_eq!(json["subscription_id"], 7);
        assert_eq!(json["entries"].as_array().unwrap().len(), 1);
        assert_eq!(follow.cursor, "a");
    }
}
