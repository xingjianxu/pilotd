use std::net::{IpAddr, SocketAddr};

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::header::{COOKIE, HOST, ORIGIN, RETRY_AFTER, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Version};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::auth::{
    verify_web_password, LoginRateLimiter, SessionInfo, SessionStore, TokenError, TokenMetadata,
    TokenStore, SESSION_COOKIE_NAME,
};
use crate::ingest::{IngestHealthSnapshot, IngestService};
use crate::version::BuildInfo;

#[derive(Debug, Clone, Copy)]
pub struct PeerAddr(pub SocketAddr);

#[derive(Clone)]
pub struct WebState {
    pub build: BuildInfo,
    pub sessions: SessionStore,
    pub rate_limiter: LoginRateLimiter,
    pub tokens: TokenStore,
    pub ingest: IngestService,
    pub trusted_origins: Vec<String>,
}

const CSRF_HEADER: &str = "x-csrf-token";

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head><meta charset="utf-8"><title>pilotd</title></head>
<body><main id="app"><h1>pilotd</h1></main></body>
</html>
"#;

#[derive(Serialize)]
struct HealthResponse<'a> {
    status: &'static str,
    service: &'static str,
    version: &'static str,
    git_sha: &'static str,
    dirty: bool,
    build_time: &'static str,
    protocol_version: u32,
    proto: &'a str,
    ingest: IngestHealthSnapshot,
}

#[derive(Deserialize)]
struct LoginRequest {
    password: String,
}

#[derive(Serialize)]
struct SessionResponse {
    authenticated: bool,
    csrf_token: String,
    expires_at_ms: i64,
}

#[derive(Deserialize)]
struct ListTokensQuery {
    node_id: Option<String>,
}

#[derive(Deserialize)]
struct IssueTokenRequest {
    node_id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

#[derive(Deserialize)]
struct RotateTokenRequest {
    #[serde(default = "default_grace_ttl")]
    grace_ttl_secs: u64,
    #[serde(default)]
    label: Option<String>,
}

fn default_grace_ttl() -> u64 {
    300
}

#[derive(Serialize)]
struct RotateTokenResponse {
    token: String,
    #[serde(flatten)]
    metadata: TokenMetadata,
    rotated_from: String,
    old_expires_at_ms: i64,
}

pub fn build_router(state: WebState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/session", get(get_session))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/tokens", get(list_tokens).post(issue_token))
        .route("/api/v1/tokens/{token_id}/rotate", post(rotate_token))
        .route("/api/v1/tokens/{token_id}/revoke", post(revoke_token))
        .route(
            "/api/v1/tokens/{token_id}",
            axum::routing::delete(revoke_token),
        )
        .route("/api/v1/ws", get(ws_upgrade))
        .with_state(state)
}

async fn index() -> impl IntoResponse {
    Html(INDEX_HTML)
}

async fn healthz(State(state): State<WebState>, version: Version) -> impl IntoResponse {
    let proto = match version {
        Version::HTTP_11 => "HTTP/1.1",
        Version::HTTP_2 => "HTTP/2",
        _ => "other",
    };
    let ingest = state.ingest.health();
    Json(HealthResponse {
        status: if ingest.storage_ok { "ok" } else { "degraded" },
        service: state.build.service,
        version: state.build.version,
        git_sha: state.build.git_sha,
        dirty: state.build.dirty,
        build_time: state.build.build_time,
        protocol_version: state.build.protocol_version,
        proto,
        ingest,
    })
}

fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn require_session(
    state: &WebState,
    headers: &HeaderMap,
) -> Result<(String, SessionInfo), Response> {
    let Some(sid) = extract_session_cookie(headers) else {
        return Err(json_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    };
    let Some(info) = state.sessions.get(&sid) else {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "invalid or expired session",
        ));
    };
    Ok((sid, info))
}

fn require_session_and_csrf(
    state: &WebState,
    headers: &HeaderMap,
) -> Result<(String, SessionInfo), Response> {
    let (sid, _) = require_session(state, headers)?;
    let Some(csrf) = headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) else {
        return Err(json_error(StatusCode::FORBIDDEN, "missing X-CSRF-Token"));
    };
    let Some(info) = state.sessions.verify_csrf(&sid, csrf) else {
        return Err(json_error(StatusCode::FORBIDDEN, "invalid X-CSRF-Token"));
    };
    Ok((sid, info))
}

fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn session_cookie_header(value: &str, max_age_secs: u64) -> HeaderValue {
    let raw = format!(
        "{SESSION_COOKIE_NAME}={value}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={max_age_secs}"
    );
    HeaderValue::from_str(&raw).expect("valid cookie header")
}

fn clear_cookie_header() -> HeaderValue {
    HeaderValue::from_static(
        "pilotd_session=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0",
    )
}

fn is_origin_allowed(
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    trusted_origins: &[String],
) -> bool {
    let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let origin = origin.trim();
    if origin.is_empty() {
        return false;
    }
    if trusted_origins.iter().any(|allowed| allowed == origin) {
        return true;
    }
    if let Some(host) = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()))
    {
        if origin == format!("https://{host}") {
            return true;
        }
    }
    false
}

fn peer_ip(peer: Option<Extension<PeerAddr>>) -> IpAddr {
    peer.map(|Extension(p)| p.0.ip())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

async fn login(
    State(state): State<WebState>,
    peer: Option<Extension<PeerAddr>>,
    Json(req): Json<LoginRequest>,
) -> Response {
    let ip = peer_ip(peer);
    if let Err(retry_after) = state.rate_limiter.check_allowed(ip) {
        warn!(peer_ip = %ip, retry_after, "login rate limited");
        let mut resp = json_error(StatusCode::TOO_MANY_REQUESTS, "too many login attempts");
        if let Ok(hv) = HeaderValue::from_str(&retry_after.to_string()) {
            resp.headers_mut().insert(RETRY_AFTER, hv);
        }
        return resp;
    }

    if !verify_web_password(&req.password) {
        state.rate_limiter.record_failure(ip);
        warn!(peer_ip = %ip, "login rejected: invalid credentials");
        return json_error(StatusCode::UNAUTHORIZED, "invalid credentials");
    }

    state.rate_limiter.clear(ip);
    let created = match state.sessions.create() {
        Ok(s) => s,
        Err(_) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "session error"),
    };
    info!(peer_ip = %ip, "web session created");
    let mut resp = (
        StatusCode::OK,
        Json(SessionResponse {
            authenticated: true,
            csrf_token: created.csrf_token,
            expires_at_ms: created.expires_at_ms,
        }),
    )
        .into_response();
    resp.headers_mut().insert(
        SET_COOKIE,
        session_cookie_header(&created.session_id, created.ttl_secs),
    );
    resp
}

async fn get_session(State(state): State<WebState>, headers: HeaderMap) -> Response {
    match require_session(&state, &headers) {
        Ok((_, info)) => (
            StatusCode::OK,
            Json(SessionResponse {
                authenticated: true,
                csrf_token: info.csrf_token,
                expires_at_ms: info.expires_at_ms,
            }),
        )
            .into_response(),
        Err(resp) => resp,
    }
}

async fn logout(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let (sid, _) = match require_session_and_csrf(&state, &headers) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    state.sessions.logout(&sid);
    info!("web session logged out");
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    resp.headers_mut().insert(SET_COOKIE, clear_cookie_header());
    resp
}

async fn list_tokens(
    State(state): State<WebState>,
    headers: HeaderMap,
    Query(query): Query<ListTokensQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    match state.tokens.list(query.node_id.as_deref()) {
        Ok(items) => (StatusCode::OK, Json(json!({ "tokens": items }))).into_response(),
        Err(e) => map_token_err(e),
    }
}

async fn issue_token(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(req): Json<IssueTokenRequest>,
) -> Response {
    if let Err(resp) = require_session_and_csrf(&state, &headers) {
        return resp;
    }
    match state.tokens.issue(&req.node_id, &req.label, req.ttl_secs) {
        Ok(issued) => {
            info!(
                node_id = %issued.metadata.node_id,
                token_id = %issued.metadata.token_id,
                "node token issued"
            );
            (StatusCode::CREATED, Json(issued)).into_response()
        }
        Err(e) => map_token_err(e),
    }
}

async fn rotate_token(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(token_id): AxumPath<String>,
    body: Option<Json<RotateTokenRequest>>,
) -> Response {
    if let Err(resp) = require_session_and_csrf(&state, &headers) {
        return resp;
    }
    let req = body.map(|b| b.0).unwrap_or(RotateTokenRequest {
        grace_ttl_secs: default_grace_ttl(),
        label: None,
    });
    match state
        .tokens
        .rotate(&token_id, req.grace_ttl_secs, req.label.as_deref())
    {
        Ok((issued, old_expires_at_ms)) => {
            info!(
                node_id = %issued.metadata.node_id,
                token_id = %issued.metadata.token_id,
                rotated_from = %token_id,
                "node token rotated"
            );
            (
                StatusCode::CREATED,
                Json(RotateTokenResponse {
                    token: issued.token,
                    metadata: issued.metadata,
                    rotated_from: token_id,
                    old_expires_at_ms,
                }),
            )
                .into_response()
        }
        Err(e) => map_token_err(e),
    }
}

async fn revoke_token(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(token_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session_and_csrf(&state, &headers) {
        return resp;
    }
    match state.tokens.revoke(&token_id) {
        Ok(res) => {
            info!(
                token_id = %res.token_id,
                closed_streams = res.closed_streams,
                "node token revoked"
            );
            (StatusCode::OK, Json(res)).into_response()
        }
        Err(e) => map_token_err(e),
    }
}

fn map_token_err(err: TokenError) -> Response {
    match err {
        TokenError::Invalid(msg) => json_error(StatusCode::BAD_REQUEST, &msg),
        TokenError::NotFound => json_error(StatusCode::NOT_FOUND, "token not found"),
        other => json_error(StatusCode::INTERNAL_SERVER_ERROR, &other.to_string()),
    }
}

async fn ws_upgrade(
    State(state): State<WebState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let (sid, _) = match require_session(&state, &headers) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    if !is_origin_allowed(&headers, &uri, &state.trusted_origins) {
        warn!("websocket upgrade rejected: untrusted or missing Origin");
        return json_error(StatusCode::FORBIDDEN, "untrusted origin");
    }
    let ws = match ws {
        Ok(u) => u,
        Err(rej) => return rej.into_response(),
    };
    let Some(cancel) = state.sessions.register_ws(&sid) else {
        return json_error(StatusCode::UNAUTHORIZED, "session expired");
    };
    let sessions = state.sessions.clone();
    ws.on_upgrade(move |socket| handle_ws(socket, sessions, sid, cancel))
        .into_response()
}

struct WsCleanupGuard {
    sessions: SessionStore,
    session_id: String,
    cancel: CancellationToken,
}

impl Drop for WsCleanupGuard {
    fn drop(&mut self) {
        self.sessions.release_ws(&self.session_id, &self.cancel);
    }
}

async fn handle_ws(
    mut socket: WebSocket,
    sessions: SessionStore,
    session_id: String,
    cancel: CancellationToken,
) {
    let _guard = WsCleanupGuard {
        sessions,
        session_id,
        cancel: cancel.clone(),
    };
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = socket.send(WsMessage::Close(None)).await;
                break;
            }
            maybe = socket.recv() => {
                let Some(Ok(msg)) = maybe else {
                    break;
                };
                match msg {
                    WsMessage::Text(text) => {
                        let reply = if let Some(rest) = text.strip_prefix("ping:") {
                            format!("pong:{rest}")
                        } else {
                            format!("echo:{text}")
                        };
                        if socket.send(WsMessage::Text(reply.into())).await.is_err() {
                            break;
                        }
                    }
                    WsMessage::Ping(data) => {
                        if socket.send(WsMessage::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    WsMessage::Close(_) => break,
                    _ => {}
                }
            }
        }
    }
}
