use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::time::Duration;

use axum::extract::{Extension, Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pilotd_proto::v1::{JournalEntry, SystemdOperation, SystemdResponse, SystemdService};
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
    let peer = match state.nodes.systemd_peer(&node_id) {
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
    let result = match state.nodes.systemd_peer(&node_id) {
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
        })
        .collect()
}

pub(super) async fn query_logs(
    State(state): State<WebState>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
    query: Result<Query<SystemdLogsQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let session_id = match require_session(&state, &headers) {
        Ok((session_id, _)) => session_id,
        Err(response) => return no_store(response),
    };
    let Ok(Query(query)) = query else {
        return request_error(SystemdError::Invalid);
    };
    if !valid_systemd_service_name(&query.unit, false) || !valid_journal_cursor(&query.cursor) {
        return request_error(SystemdError::Invalid);
    }
    let peer = match state.nodes.systemd_peer(&node_id) {
        Ok(peer) => peer,
        Err(error) => return request_error(error),
    };
    let result = peer
        .request(SystemdOperation::Logs, query.unit, query.cursor)
        .await;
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
            })
            .into_response(),
        ),
        Err(error) => request_error(error),
    }
}

type JournalRequest = Pin<Box<dyn Future<Output = Result<SystemdResponse, SystemdError>> + Send>>;

pub(super) struct JournalFollow {
    node_id: String,
    unit: String,
    cursor: String,
    peer: SystemdPeer,
    pending: JournalRequest,
    _slot: OwnedSemaphorePermit,
}

impl JournalFollow {
    pub(super) fn start(
        state: &WebState,
        node_id: &str,
        unit: &str,
        cursor: String,
    ) -> Result<Self, SystemdError> {
        if node_id.is_empty()
            || node_id.len() > 255
            || !valid_systemd_service_name(unit, false)
            || !valid_journal_cursor(&cursor)
        {
            return Err(SystemdError::Invalid);
        }
        let peer = state.nodes.systemd_peer(node_id)?;
        let slot = state.nodes.systemd.follow_slot()?;
        Ok(Self {
            node_id: node_id.to_owned(),
            pending: follow_request(
                peer.clone(),
                unit.to_owned(),
                cursor.clone(),
                Duration::ZERO,
            ),
            unit: unit.to_owned(),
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
        // JSON escaping expands some journal messages. Keep the frame within the websocket
        // budget. Entries beyond the sent cursor are fetched on the next request.
        while !entries.is_empty() {
            let mut message = WsServerMessage::Journal {
                node_id: self.node_id.clone(),
                unit: self.unit.clone(),
                entries,
                error: String::new(),
            };
            let json = serde_json::to_string(&message).map_err(|_| SystemdError::Failed)?;
            let WsServerMessage::Journal { entries: batch, .. } = &mut message else {
                unreachable!();
            };
            if json.len() <= max_frame_bytes {
                self.cursor
                    .clone_from(&batch.last().expect("nonempty journal batch").cursor);
                frame = Some(json);
                break;
            }
            entries = std::mem::take(batch);
            if entries.len() == 1 {
                return Err(SystemdError::Busy);
            }
            entries.truncate(entries.len() / 2);
        }
        self.pending = follow_request(
            self.peer.clone(),
            self.unit.clone(),
            self.cursor.clone(),
            FOLLOW_INTERVAL,
        );
        Ok(frame)
    }

    pub(super) fn error_frame(&self, error: SystemdError) -> String {
        journal_error(&self.node_id, &self.unit, error)
    }
}

fn follow_request(
    peer: SystemdPeer,
    unit: String,
    cursor: String,
    delay: Duration,
) -> JournalRequest {
    Box::pin(async move {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        peer.request(SystemdOperation::Follow, unit, cursor).await
    })
}

pub(super) fn journal_error(node_id: &str, unit: &str, error: SystemdError) -> String {
    serde_json::to_string(&WsServerMessage::Journal {
        node_id: node_id.chars().take(255).collect(),
        unit: unit.chars().take(255).collect(),
        entries: Vec::new(),
        error: error.code().into(),
    })
    .expect("journal error frame is serializable")
}
