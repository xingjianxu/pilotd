pub mod assets;
pub mod dto;
pub mod overview;

use std::net::{IpAddr, SocketAddr};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::header::{COOKIE, HOST, ORIGIN, RETRY_AFTER, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, Version};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::{ConfigPush, HubControl, ModuleConfig, ModuleState};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::api::assets::serve_embedded_path;
use crate::api::dto::{
    BufferStatsDto, IssueTokenRequestDto, IssuedTokenResponseDto, LoginRequestDto,
    ModuleCapabilityDto, ModuleConfigDto, ModuleHealthDto, NodeConfigDetailDto,
    NodeConfigsListResponseDto, NodeIngestStatsDto, RevokeTokenResponseDto, RotateTokenRequestDto,
    RotateTokenResponseDto, SequenceGapDto, SessionResponseDto, TokenListResponseDto,
    TokenMetadataDto, UpdateNodeConfigRequestDto, WsClientMessage, WsServerMessage,
};
use crate::api::overview::{build_node_view, build_overview_snapshot, build_storage_summary};
use crate::auth::{
    verify_web_password, LoginRateLimiter, SessionInfo, SessionStore, TokenError, TokenStore,
    SESSION_COOKIE_NAME,
};
use crate::ingest::{IngestHealthSnapshot, IngestService};
use crate::node::NodeRegistry;
use crate::realtime::{RealtimeEvent, RealtimeStore};
use crate::storage::HubDb;
use crate::version::BuildInfo;

#[derive(Debug, Clone, Copy)]
pub struct PeerAddr(pub SocketAddr);

#[derive(Clone)]
pub struct WebState {
    pub build: BuildInfo,
    pub db: HubDb,
    pub sessions: SessionStore,
    pub rate_limiter: LoginRateLimiter,
    pub tokens: TokenStore,
    pub ingest: IngestService,
    pub realtime: RealtimeStore,
    pub nodes: NodeRegistry,
    pub trusted_origins: Vec<String>,
}

const CSRF_HEADER: &str = "x-csrf-token";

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
struct ListTokensQuery {
    node_id: Option<String>,
}

#[derive(Deserialize)]
struct NodeMetricsQuery {
    metric_id: String,
    labels_json: Option<String>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
}

#[derive(Serialize)]
struct MetricBucketDto {
    bucket_start_ms: i64,
    sample_count: i64,
    covered_duration_ms: i64,
    min_val: Option<f64>,
    max_val: Option<f64>,
    weighted_mean: Option<f64>,
    delta_sum: i64,
    effective_rate_per_sec: Option<f64>,
    peak_rate: Option<f64>,
    quality_flags: i64,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn build_router(state: WebState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/session", get(get_session))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/overview", get(get_overview))
        .route("/api/v1/nodes/configs", get(list_node_configs))
        .route(
            "/api/v1/nodes/{node_id}/config",
            get(get_node_config).put(update_node_config),
        )
        .route("/api/v1/nodes/{node_id}/metrics", get(get_node_metrics))
        .route("/api/v1/tokens", get(list_tokens).post(issue_token))
        .route("/api/v1/tokens/{token_id}/rotate", post(rotate_token))
        .route("/api/v1/tokens/{token_id}/revoke", post(revoke_token))
        .route(
            "/api/v1/tokens/{token_id}",
            axum::routing::delete(revoke_token),
        )
        .route("/api/v1/ws", get(ws_upgrade))
        .route("/", get(serve_index))
        .fallback(serve_static)
        .with_state(state)
}

async fn serve_index(headers: HeaderMap) -> Response {
    serve_embedded_path("/", &headers)
}

async fn serve_static(uri: Uri, headers: HeaderMap) -> Response {
    serve_embedded_path(uri.path(), &headers)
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
    Json(req): Json<LoginRequestDto>,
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
        Json(SessionResponseDto {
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
            Json(SessionResponseDto {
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

fn map_module_state(code: i32) -> String {
    match ModuleState::try_from(code).unwrap_or(ModuleState::Unspecified) {
        ModuleState::Ok => "ok",
        ModuleState::Disabled => "disabled",
        ModuleState::Unauthorized => "unauthorized",
        ModuleState::Unsupported => "unsupported",
        ModuleState::PermissionDenied => "permission_denied",
        ModuleState::Degraded => "degraded",
        ModuleState::Error => "error",
        ModuleState::Unspecified => "unspecified",
    }
    .to_string()
}

fn to_module_config_dtos(mods: Vec<crate::storage::StoredModuleConfig>) -> Vec<ModuleConfigDto> {
    mods.into_iter()
        .map(|m| ModuleConfigDto {
            module_id: m.module_id,
            enabled: m.enabled,
            interval_ms: m.interval_ms,
            topology_every_n: m.topology_every_n,
            details_allowed: m.details_allowed,
        })
        .collect()
}

fn build_node_config_detail(state: &WebState, node_id: &str) -> NodeConfigDetailDto {
    let rec = state.nodes.get(node_id);
    let stored = state.db.get_node_config(node_id).ok().flatten();
    let ingest_sum = state
        .db
        .query_node_ingest_summary(node_id)
        .unwrap_or_default();
    let gaps = state
        .db
        .query_sequence_gaps(Some(node_id))
        .unwrap_or_default()
        .into_iter()
        .rev()
        .take(50)
        .map(|g| SequenceGapDto {
            first_seq: g.first_seq,
            last_seq: g.last_seq,
            reason: g.reason,
            recorded_at_ms: g.recorded_at_ms,
        })
        .collect();

    let (online, capabilities, modules, buffer) = if let Some(r) = rec {
        let caps = r
            .capabilities
            .into_iter()
            .map(|c| ModuleCapabilityDto {
                module_id: c.module_id,
                state: map_module_state(c.state),
                min_interval_ms: c.min_interval_ms,
                supports_details: c.supports_details,
                reason: c.reason,
            })
            .collect();
        let mods = r
            .modules
            .into_iter()
            .map(|m| ModuleHealthDto {
                module_id: m.module_id,
                state: map_module_state(m.state),
                active_interval_ms: m.active_interval_ms,
                samples_emitted: m.samples_emitted,
                errors: m.errors,
                drops: m.drops,
                reason: m.reason,
            })
            .collect();
        let buf = r.buffer.map(|b| BufferStatsDto {
            buffered_batches: b.buffered_batches,
            buffered_bytes: b.buffered_bytes,
            in_flight_batches: b.in_flight_batches,
            oldest_batch_age_ms: b.oldest_batch_age_ms,
            evicted_batches: b.evicted_batches,
            dropped_oversize_samples: b.dropped_oversize_samples,
        });
        (r.online, caps, mods, buf)
    } else {
        (false, Vec::new(), Vec::new(), None)
    };

    let (
        desired_version,
        desired_modules,
        effective_version,
        effective_modules,
        last_ack_status,
        last_ack_reason,
        updated_at_ms,
    ) = match stored {
        Some(s) => (
            s.desired_version,
            to_module_config_dtos(s.desired_modules),
            s.effective_version,
            to_module_config_dtos(s.effective_modules),
            s.last_ack_status,
            s.last_ack_reason,
            s.updated_at_ms,
        ),
        None => (
            0,
            Vec::new(),
            0,
            Vec::new(),
            "default".to_string(),
            String::new(),
            0,
        ),
    };

    NodeConfigDetailDto {
        node_id: node_id.to_string(),
        online,
        desired_version,
        desired_modules,
        effective_version,
        effective_modules,
        last_ack_status,
        last_ack_reason,
        updated_at_ms,
        capabilities,
        modules,
        buffer,
        ingest_stats: NodeIngestStatsDto {
            dropped_expired_samples: ingest_sum.dropped_expired_samples,
            dropped_anomaly_samples: ingest_sum.dropped_anomaly_samples,
            gap_count: ingest_sum.gap_count,
        },
        gaps,
    }
}

async fn list_node_configs(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let mut ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for r in state.nodes.list() {
        ids.insert(r.node_id);
    }
    if let Ok(cfgs) = state.db.list_node_configs() {
        for c in cfgs {
            ids.insert(c.node_id);
        }
    }
    let nodes: Vec<NodeConfigDetailDto> = ids
        .into_iter()
        .map(|id| build_node_config_detail(&state, &id))
        .collect();
    let storage = build_storage_summary(&state.db, &state.ingest);
    (
        StatusCode::OK,
        Json(NodeConfigsListResponseDto { nodes, storage }),
    )
        .into_response()
}

async fn get_node_config(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    (
        StatusCode::OK,
        Json(build_node_config_detail(&state, &node_id)),
    )
        .into_response()
}

async fn update_node_config(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Json(req): Json<UpdateNodeConfigRequestDto>,
) -> Response {
    if let Err(resp) = require_session_and_csrf(&state, &headers) {
        return resp;
    }
    let nid = node_id.trim();
    if nid.is_empty() || nid.len() > 128 {
        return json_error(StatusCode::BAD_REQUEST, "invalid node_id");
    }
    if req.modules.is_empty() || req.modules.len() > 32 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "modules must contain 1..=32 entries",
        );
    }
    let mut stored_mods = Vec::with_capacity(req.modules.len());
    for m in &req.modules {
        let mid = m.module_id.trim();
        if mid.is_empty() || mid.len() > 64 {
            return json_error(StatusCode::BAD_REQUEST, "invalid module_id");
        }
        if m.interval_ms < 100 {
            return json_error(StatusCode::BAD_REQUEST, "interval_ms must be >= 100");
        }
        stored_mods.push(crate::storage::StoredModuleConfig {
            module_id: mid.to_string(),
            enabled: m.enabled,
            interval_ms: m.interval_ms,
            topology_every_n: if m.topology_every_n == 0 {
                10
            } else {
                m.topology_every_n
            },
            details_allowed: m.details_allowed,
        });
    }

    let saved = match state
        .db
        .save_desired_node_config(nid, &stored_mods, now_ms())
    {
        Ok(s) => s,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };

    let wait_rx = state.nodes.wait_config_ack(nid, saved.desired_version);
    let push = HubControl {
        body: Some(HubCtrlBody::ConfigPush(ConfigPush {
            version: saved.desired_version,
            modules: saved
                .desired_modules
                .iter()
                .map(|m| ModuleConfig {
                    module_id: m.module_id.clone(),
                    enabled: m.enabled,
                    interval_ms: m.interval_ms,
                    topology_every_n: m.topology_every_n,
                    details_allowed: m.details_allowed,
                })
                .collect(),
        })),
    };
    if state.nodes.send_control(nid, push) {
        let _ = tokio::time::timeout(std::time::Duration::from_millis(1500), wait_rx).await;
    }
    let detail = build_node_config_detail(&state, nid);
    (StatusCode::OK, Json(detail)).into_response()
}

async fn get_overview(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let snap =
        build_overview_snapshot(&state.nodes, &state.realtime, &state.db, &state.ingest, &[]);
    (StatusCode::OK, Json(snap)).into_response()
}

async fn get_node_metrics(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Query(query): Query<NodeMetricsQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let now = now_ms();
    let end = query.end_ms.unwrap_or(now + 10_000);
    let start = query.start_ms.unwrap_or(now.saturating_sub(3_600_000));
    match state.db.query_metrics_10s(
        &node_id,
        &query.metric_id,
        query.labels_json.as_deref(),
        start,
        end,
    ) {
        Ok(rows) => {
            let buckets: Vec<MetricBucketDto> = rows
                .into_iter()
                .map(|r| {
                    let wm = r.weighted_mean();
                    let er = r.effective_rate_per_sec();
                    MetricBucketDto {
                        bucket_start_ms: r.bucket_start_ms,
                        sample_count: r.sample_count,
                        covered_duration_ms: r.covered_duration_ms,
                        min_val: r.min_val,
                        max_val: r.max_val,
                        weighted_mean: wm,
                        delta_sum: r.delta_sum,
                        effective_rate_per_sec: er,
                        peak_rate: r.peak_rate,
                        quality_flags: r.quality_flags,
                    }
                })
                .collect();
            (
                StatusCode::OK,
                Json(
                    json!({ "node_id": node_id, "metric_id": query.metric_id, "buckets": buckets }),
                ),
            )
                .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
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
        Ok(items) => {
            let dto = TokenListResponseDto {
                tokens: items.into_iter().map(TokenMetadataDto::from).collect(),
            };
            (StatusCode::OK, Json(dto)).into_response()
        }
        Err(e) => map_token_err(e),
    }
}

async fn issue_token(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(req): Json<IssueTokenRequestDto>,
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
            let resp = IssuedTokenResponseDto {
                token: issued.token,
                token_id: issued.metadata.token_id,
                node_id: issued.metadata.node_id,
                label: issued.metadata.label,
                fingerprint_prefix: issued.metadata.fingerprint_prefix,
                created_at_ms: issued.metadata.created_at_ms,
                expires_at_ms: issued.metadata.expires_at_ms,
                revoked_at_ms: issued.metadata.revoked_at_ms,
                status: issued.metadata.status.to_string(),
            };
            (StatusCode::CREATED, Json(resp)).into_response()
        }
        Err(e) => map_token_err(e),
    }
}

async fn rotate_token(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(token_id): AxumPath<String>,
    body: Option<Json<RotateTokenRequestDto>>,
) -> Response {
    if let Err(resp) = require_session_and_csrf(&state, &headers) {
        return resp;
    }
    let req = body.map(|b| b.0).unwrap_or(RotateTokenRequestDto {
        grace_ttl_secs: 300,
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
            let resp = RotateTokenResponseDto {
                token: issued.token,
                token_id: issued.metadata.token_id,
                node_id: issued.metadata.node_id,
                label: issued.metadata.label,
                fingerprint_prefix: issued.metadata.fingerprint_prefix,
                created_at_ms: issued.metadata.created_at_ms,
                expires_at_ms: issued.metadata.expires_at_ms,
                revoked_at_ms: issued.metadata.revoked_at_ms,
                status: issued.metadata.status.to_string(),
                rotated_from: token_id,
                old_expires_at_ms,
            };
            (StatusCode::CREATED, Json(resp)).into_response()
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
            let dto = RevokeTokenResponseDto {
                token_id: res.token_id,
                revoked_at_ms: res.revoked_at_ms,
                closed_streams: res.closed_streams,
            };
            (StatusCode::OK, Json(dto)).into_response()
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
    ws.on_upgrade(move |socket| handle_ws(socket, state, sid, cancel))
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
    state: WebState,
    session_id: String,
    cancel: CancellationToken,
) {
    let _guard = WsCleanupGuard {
        sessions: state.sessions.clone(),
        session_id,
        cancel: cancel.clone(),
    };

    let mut rx_events = state.realtime.subscribe();
    let mut subscribed = false;
    let mut filter_nodes: Vec<String> = Vec::new();

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = socket.send(WsMessage::Close(None)).await;
                break;
            }
            ev = rx_events.recv(), if subscribed => {
                match ev {
                    Ok(RealtimeEvent::SamplesUpdated { node_id, .. })
                    | Ok(RealtimeEvent::NodeStatusChanged { node_id, .. }) => {
                        if !filter_nodes.is_empty() && !filter_nodes.contains(&node_id) {
                            continue;
                        }
                        if let Some(rec) = state.nodes.get(&node_id) {
                            let now = now_ms();
                            let (node, points) = build_node_view(&rec, &state.realtime, now);
                            let storage = build_storage_summary(&state.db, &state.ingest);
                            let msg = WsServerMessage::Delta {
                                server_time_ms: now,
                                node: Box::new(node),
                                points,
                                storage,
                            };
                            if let Ok(json) = serde_json::to_string(&msg) {
                                if socket.send(WsMessage::Text(json.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    Ok(RealtimeEvent::CommitFailed { reason, .. }) => {
                        let msg = WsServerMessage::Error {
                            message: format!("storage commit failed: {reason}"),
                        };
                        if let Ok(json) = serde_json::to_string(&msg) {
                            if socket.send(WsMessage::Text(json.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Resend full snapshot so lagged client resyncs cleanly.
                        let snapshot = build_overview_snapshot(
                            &state.nodes,
                            &state.realtime,
                            &state.db,
                            &state.ingest,
                            &filter_nodes,
                        );
                        if let Ok(json) = serde_json::to_string(&WsServerMessage::Snapshot { snapshot }) {
                            if socket.send(WsMessage::Text(json.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            maybe = socket.recv() => {
                let Some(Ok(msg)) = maybe else {
                    break;
                };
                match msg {
                    WsMessage::Text(text) => {
                        if let Some(rest) = text.strip_prefix("ping:") {
                            if socket.send(WsMessage::Text(format!("pong:{rest}").into())).await.is_err() {
                                break;
                            }
                            continue;
                        }
                        match serde_json::from_str::<WsClientMessage>(&text) {
                            Ok(WsClientMessage::Subscribe { node_ids, .. }) => {
                                subscribed = true;
                                filter_nodes = node_ids;
                                let snapshot = build_overview_snapshot(
                                    &state.nodes,
                                    &state.realtime,
                                    &state.db,
                                    &state.ingest,
                                    &filter_nodes,
                                );
                                let out = WsServerMessage::Snapshot { snapshot };
                                if let Ok(json) = serde_json::to_string(&out) {
                                    if socket.send(WsMessage::Text(json.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Ok(WsClientMessage::Ping { id }) => {
                                let out = WsServerMessage::Pong {
                                    id,
                                    server_time_ms: now_ms(),
                                };
                                if let Ok(json) = serde_json::to_string(&out) {
                                    if socket.send(WsMessage::Text(json.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(_) => {
                                if socket.send(WsMessage::Text(format!("echo:{text}").into())).await.is_err() {
                                    break;
                                }
                            }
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
