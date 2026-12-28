pub mod assets;
mod diagnostics;
pub mod dto;
mod monitor;
mod names;
pub mod overview;
mod packages;
mod peers;
mod process;
mod snapshot;
mod systemd;
mod terminal;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    BufferStatsDto, DomainHourlyBucketDto, DomainObsCoverageDto, DomainRankDto, HistoryPointDto,
    HistoryQueryResponseDto, HistorySeriesDto, IssueTokenRequestDto, IssuedTokenResponseDto,
    LanClientHourlyBucketDto, LanClientHourlyRankDto, LanClientPolicyRankDto, LoginRequestDto,
    ModuleCapabilityDto, ModuleConfigDto, ModuleHealthDto, NodeConfigDetailDto,
    NodeConfigsListResponseDto, NodeDomainsHistoryResponseDto, NodeIngestStatsDto,
    NodeLanClientsHistoryResponseDto, RevokeTokenResponseDto, RotateTokenRequestDto,
    RotateTokenResponseDto, SequenceGapDto, SessionResponseDto, TokenListResponseDto,
    TokenMetadataDto, UpdateNodeConfigRequestDto, WsClientMessage, WsServerMessage,
};
use crate::api::overview::{
    active_lease_dtos, build_conntrack_summary_dto, build_node_detail_series,
    build_node_domains_dto, build_node_lan_clients_dto, build_node_probes_dto,
    build_node_traffic_summary_dto, build_node_view, build_overview_snapshot,
    build_storage_summary, empty_topology_dto, flow_snapshot_to_dto, topology_to_dto,
};
use crate::api::systemd::{journal_error, JournalFollow};
use crate::auth::{
    verify_web_password, LoginRateLimiter, SessionInfo, SessionStore, TokenError, TokenStore,
    SESSION_COOKIE_NAME,
};
use crate::ingest::{IngestHealthSnapshot, IngestService};
use crate::node::NodeRegistry;
use crate::realtime::{LeaseDemand, LeaseManager, RealtimeEvent, RealtimeStore};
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
    pub leases: LeaseManager,
    pub nodes: NodeRegistry,
    pub public_https: bool,
    pub trusted_origins: Vec<String>,
    pub ws_max_pending_bytes: usize,
    pub ws_slow_timeout: Duration,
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

#[derive(Deserialize)]
struct NodeHistoryQuery {
    metric_ids: String,
    labels_json: Option<String>,
    start_ms: i64,
    end_ms: i64,
    max_points: Option<usize>,
}

#[derive(Deserialize)]
struct NodeDetailSeriesQuery {
    #[serde(default)]
    memory: bool,
    cpu: Option<String>,
    iface: Option<String>,
}

#[derive(Deserialize)]
struct NodeLanClientsHistoryQuery {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    scope: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct NodeDomainsQuery {
    obs: Option<String>,
    direction: Option<String>,
}

#[derive(Deserialize)]
struct NodeDomainsHistoryQuery {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    obs: Option<String>,
    direction: Option<String>,
    limit: Option<usize>,
}

const MAX_HISTORY_SPAN_MS: i64 = 366 * 24 * 60 * 60 * 1_000;
const MAX_HISTORY_METRICS: usize = 16;
const DEFAULT_HISTORY_MAX_POINTS: usize = 300;
const MAX_HISTORY_POINTS_CAP: usize = 2_000;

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
        .nest("/api/v1/nodes/{node_id}/packages", packages::routes())
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/session", get(get_session))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/overview", get(get_overview))
        .route("/api/v1/network/names", get(names::names))
        .route("/api/v1/nodes/{node_id}/terminal", get(terminal::info))
        .route(
            "/api/v1/nodes/{node_id}/terminal/ws",
            get(terminal::upgrade::<false>),
        )
        .route("/api/v1/nodes/{node_id}/shell", get(terminal::shell_info))
        .route(
            "/api/v1/nodes/{node_id}/shell/ws",
            get(terminal::upgrade::<true>),
        )
        .route("/api/v1/nodes/configs", get(list_node_configs))
        .route(
            "/api/v1/nodes/{node_id}/config",
            get(get_node_config).put(update_node_config),
        )
        .route("/api/v1/nodes/{node_id}/metrics", get(get_node_metrics))
        .route("/api/v1/nodes/{node_id}/history", get(get_node_history))
        .route("/api/v1/nodes/{node_id}/topology", get(get_node_topology))
        .route("/api/v1/nodes/{node_id}/probes", get(get_node_probes))
        .route("/api/v1/nodes/{node_id}/conntrack", get(get_node_conntrack))
        .route(
            "/api/v1/nodes/{node_id}/traffic_summary",
            get(get_node_traffic_summary),
        )
        .route(
            "/api/v1/nodes/{node_id}/lan_clients",
            get(get_node_lan_clients),
        )
        .route(
            "/api/v1/nodes/{node_id}/lan_clients/history",
            get(get_node_lan_clients_history),
        )
        .route(
            "/api/v1/nodes/{node_id}/lan_clients/peers",
            get(peers::live),
        )
        .route(
            "/api/v1/nodes/{node_id}/lan_clients/peers/history",
            get(peers::history),
        )
        .route(
            "/api/v1/nodes/{node_id}/processes",
            post(process::query).layer(axum::extract::DefaultBodyLimit::max(2048)),
        )
        .route("/api/v1/nodes/{node_id}/dhcp", get(snapshot::query_leases))
        .route(
            "/api/v1/nodes/{node_id}/users/{view}",
            get(snapshot::query_users),
        )
        .route(
            "/api/v1/nodes/{node_id}/monitors/{monitor}",
            get(monitor::query),
        )
        .route(
            "/api/v1/nodes/{node_id}/monitors/{monitor}/catalog",
            get(monitor::catalog),
        )
        .route(
            "/api/v1/nodes/{node_id}/hardware-assets",
            get(snapshot::query_hardware_assets),
        )
        .route("/api/v1/nodes/{node_id}/ports", get(snapshot::query_ports))
        .route("/api/v1/nodes/{node_id}/disks", get(snapshot::query_disks))
        .route("/api/v1/nodes/{node_id}/domains", get(get_node_domains))
        .route(
            "/api/v1/nodes/{node_id}/domains/history",
            get(get_node_domains_history),
        )
        .route(
            "/api/v1/nodes/{node_id}/series",
            get(get_node_detail_series),
        )
        .route("/api/v1/tokens", get(list_tokens).post(issue_token))
        .route("/api/v1/tokens/{token_id}/rotate", post(rotate_token))
        .route("/api/v1/tokens/{token_id}/revoke", post(revoke_token))
        .route(
            "/api/v1/tokens/{token_id}",
            axum::routing::delete(revoke_token),
        )
        .route(
            "/api/v1/nodes/{node_id}/systemd/services",
            get(systemd::list_services),
        )
        .route(
            "/api/v1/nodes/{node_id}/systemd/actions",
            post(systemd::service_action),
        )
        .route(
            "/api/v1/nodes/{node_id}/systemd/logs",
            get(systemd::query_logs),
        )
        .route(
            "/api/v1/nodes/{node_id}/systemd/system-logs",
            get(systemd::query_system_logs),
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

fn session_cookie_header(value: &str, max_age_secs: u64, public_https: bool) -> HeaderValue {
    let secure = if public_https { "; Secure" } else { "" };
    let raw = format!(
        "{SESSION_COOKIE_NAME}={value}; Path=/; HttpOnly{secure}; SameSite=Strict; Max-Age={max_age_secs}"
    );
    HeaderValue::from_str(&raw).expect("valid cookie header")
}

fn is_origin_allowed(headers: &HeaderMap, uri: &axum::http::Uri, state: &WebState) -> bool {
    let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let origin = origin.trim();
    if origin.is_empty() {
        return false;
    }
    if state
        .trusted_origins
        .iter()
        .any(|allowed| allowed == origin)
    {
        return true;
    }
    if let Some(host) = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()))
    {
        let scheme = if state.public_https { "https" } else { "http" };
        if origin == format!("{scheme}://{host}") {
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
        session_cookie_header(&created.session_id, created.ttl_secs, state.public_https),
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
    resp.headers_mut()
        .insert(SET_COOKIE, session_cookie_header("", 0, state.public_https));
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
            realtime_interval_ms: m.realtime_interval_ms,
            interval_ms: m.interval_ms,
            topology_every_n: m.topology_every_n,
            details_allowed: m.details_allowed,
            probe_targets: m.probe_targets,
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
                coverage: match pilotd_proto::v1::CoverageState::try_from(m.coverage)
                    .unwrap_or(pilotd_proto::v1::CoverageState::Unspecified)
                {
                    pilotd_proto::v1::CoverageState::Full => "full",
                    pilotd_proto::v1::CoverageState::Partial => "partial",
                    pilotd_proto::v1::CoverageState::Unknown => "unknown",
                    pilotd_proto::v1::CoverageState::Unavailable => "unavailable",
                    pilotd_proto::v1::CoverageState::Unspecified => "unspecified",
                }
                .to_string(),
                active_interval_ms: m.active_interval_ms,
                samples_emitted: m.samples_emitted,
                errors: m.errors,
                drops: m.drops,
                kernel_ring_drops: m.kernel_ring_drops,
                map_entries_used: m.map_entries_used,
                map_entries_max: m.map_entries_max,
                map_evictions: m.map_evictions,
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
    let storage = build_storage_summary(&state.ingest, &state.realtime);
    let capacity = state.ingest.storage_capacity();
    (
        StatusCode::OK,
        Json(NodeConfigsListResponseDto {
            nodes,
            storage,
            capacity,
        }),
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
            realtime_interval_ms: m.realtime_interval_ms,
            interval_ms: m.interval_ms,
            topology_every_n: if m.topology_every_n == 0 {
                10
            } else {
                m.topology_every_n
            },
            details_allowed: m.details_allowed,
            probe_targets: m.probe_targets.clone(),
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
                    realtime_interval_ms: m.realtime_interval_ms,
                    interval_ms: m.interval_ms,
                    topology_every_n: m.topology_every_n,
                    details_allowed: m.details_allowed,
                    probe_targets: m.probe_targets.clone(),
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
    let snap = build_overview_snapshot(
        &state.nodes,
        &state.realtime,
        &state.leases,
        &state.ingest,
        &[],
    );
    (StatusCode::OK, Json(snap)).into_response()
}

async fn get_node_history(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Query(query): Query<NodeHistoryQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let metric_ids: Vec<String> = query
        .metric_ids
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if metric_ids.is_empty() || metric_ids.len() > MAX_HISTORY_METRICS {
        return json_error(
            StatusCode::BAD_REQUEST,
            "metric_ids must contain 1..=16 entries",
        );
    }
    if query.end_ms <= query.start_ms {
        return json_error(StatusCode::BAD_REQUEST, "end_ms must be > start_ms");
    }
    let span_ms = query.end_ms.saturating_sub(query.start_ms);
    if span_ms > MAX_HISTORY_SPAN_MS {
        return json_error(
            StatusCode::BAD_REQUEST,
            "history time range cannot exceed 366 days",
        );
    }
    let max_points = query.max_points.unwrap_or(DEFAULT_HISTORY_MAX_POINTS);
    if max_points == 0 || max_points > MAX_HISTORY_POINTS_CAP {
        return json_error(
            StatusCode::BAD_REQUEST,
            "max_points must be between 1 and 2000",
        );
    }

    use crate::ingest::aggregate::BucketDelta;
    use crate::storage::rollup::{
        has_pending_dirty_in_range, query_metric_history, row_to_delta, MetricHistoryQuery,
        BUCKET_1H_MS, BUCKET_5M_MS,
    };

    let now = now_ms();
    let retention = state.ingest.history_retention();
    let (source_tier, base_ms, retained_ms) =
        if span_ms <= 6 * BUCKET_1H_MS && query.start_ms >= now.saturating_sub(retention.raw_ms) {
            (
                "30s",
                crate::ingest::aggregate::BUCKET_30S_MS,
                retention.raw_ms,
            )
        } else if span_ms <= retention.five_min_ms
            && query.start_ms >= now.saturating_sub(retention.five_min_ms)
            && (span_ms / BUCKET_5M_MS) <= (max_points as i64 * 4)
        {
            ("5m", BUCKET_5M_MS, retention.five_min_ms)
        } else {
            ("1h", BUCKET_1H_MS, retention.hourly_ms)
        };
    let retained_start = query.start_ms.max(now.saturating_sub(retained_ms));

    let raw_buckets = (span_ms + base_ms - 1) / base_ms;
    let factor = ((raw_buckets + max_points as i64 - 1) / max_points as i64).max(1);
    let granularity_ms = base_ms.saturating_mul(factor);

    let mut series = Vec::new();
    for mid in &metric_ids {
        let rows = match query_metric_history(
            &state.db,
            source_tier,
            MetricHistoryQuery {
                node_id: &node_id,
                metric_id: mid,
                labels_json: query.labels_json.as_deref(),
                start_ms: retained_start,
                end_ms: query.end_ms,
            },
            now,
        ) {
            Ok(r) => r,
            Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };

        let mut grouped: std::collections::BTreeMap<(String, i64), BucketDelta> =
            std::collections::BTreeMap::new();
        for row in &rows {
            if crate::storage::is_legacy_cpu_series(mid, &row.labels_json) {
                continue;
            }
            let super_ts = row.bucket_start_ms.div_euclid(granularity_ms) * granularity_ms;
            let delta = row_to_delta(row);
            grouped
                .entry((row.labels_json.clone(), super_ts))
                .and_modify(|acc| acc.merge_from(&delta))
                .or_insert(delta);
        }

        let mut by_label: std::collections::BTreeMap<String, Vec<HistoryPointDto>> =
            std::collections::BTreeMap::new();
        for ((labels_json, bucket_start_ms), d) in grouped {
            let cov = d.covered_duration_ms as i64;
            let sc = d.sample_count as i64;
            let weighted_mean = if cov > 0 && sc > 0 {
                Some(d.weighted_sum / (cov as f64))
            } else {
                None
            };
            let effective_rate_per_sec = if cov > 0 && sc > 0 {
                Some((d.delta_sum as f64) / ((cov as f64) / 1000.0))
            } else {
                None
            };
            let loss_ppm = if d.ratio_den > 0 {
                let ppm = ((d.ratio_num as u128) * 1_000_000 + (d.ratio_den as u128) / 2)
                    / (d.ratio_den as u128);
                Some(ppm.min(1_000_000) as u32)
            } else {
                None
            };
            let state_durations_json = if d.state_durations.is_empty() {
                None
            } else {
                serde_json::to_string(&d.state_durations).ok()
            };
            let coverage_ratio = ((cov as f64) / (granularity_ms as f64)).clamp(0.0, 1.0);
            by_label
                .entry(labels_json)
                .or_default()
                .push(HistoryPointDto {
                    bucket_start_ms,
                    sample_count: sc,
                    covered_duration_ms: cov,
                    coverage_ratio,
                    min_val: d.min_val,
                    max_val: d.max_val,
                    weighted_mean,
                    delta_sum: d.delta_sum as i64,
                    effective_rate_per_sec,
                    peak_rate: d.peak_rate,
                    ratio_num: d.ratio_num as i64,
                    ratio_den: d.ratio_den as i64,
                    loss_ppm,
                    quality_flags: d.quality_flags as i64,
                    last_state: d.last_state,
                    state_durations_json,
                });
        }

        if by_label.is_empty() {
            series.push(HistorySeriesDto {
                metric_id: mid.clone(),
                labels_json: query.labels_json.clone().unwrap_or_else(|| "{}".into()),
                points: Vec::new(),
            });
        } else {
            for (labels_json, points) in by_label {
                series.push(HistorySeriesDto {
                    metric_id: mid.clone(),
                    labels_json,
                    points,
                });
            }
        }
    }

    let pending_recompute = has_pending_dirty_in_range(
        &state.db,
        &node_id,
        &metric_ids,
        retained_start,
        query.end_ms,
        now,
    );
    let gaps = state
        .db
        .query_sequence_gaps(Some(&node_id))
        .unwrap_or_default()
        .into_iter()
        .filter(|g| g.recorded_at_ms >= query.start_ms && g.recorded_at_ms <= query.end_ms)
        .map(|g| SequenceGapDto {
            first_seq: g.first_seq,
            last_seq: g.last_seq,
            reason: g.reason,
            recorded_at_ms: g.recorded_at_ms,
        })
        .collect();

    (
        StatusCode::OK,
        Json(HistoryQueryResponseDto {
            node_id,
            source_tier: source_tier.to_string(),
            granularity_ms,
            start_ms: query.start_ms,
            end_ms: query.end_ms,
            pending_recompute,
            gaps,
            series,
        }),
    )
        .into_response()
}

async fn get_node_topology(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let dto = match state.realtime.latest_topology(&node_id) {
        Some(snap) => topology_to_dto(&node_id, &snap),
        None => empty_topology_dto(&node_id),
    };
    (StatusCode::OK, Json(dto)).into_response()
}

async fn get_node_probes(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let dto = build_node_probes_dto(&node_id, &state.realtime);
    (StatusCode::OK, Json(dto)).into_response()
}

async fn get_node_conntrack(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let dto = build_conntrack_summary_dto(&node_id, &state.nodes, &state.realtime);
    (StatusCode::OK, Json(dto)).into_response()
}

async fn get_node_traffic_summary(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let dto = build_node_traffic_summary_dto(&node_id, &state.realtime);
    (StatusCode::OK, Json(dto)).into_response()
}

async fn get_node_lan_clients(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let dto = build_node_lan_clients_dto(&node_id, &state.nodes, &state.realtime);
    (StatusCode::OK, Json(dto)).into_response()
}

async fn get_node_lan_clients_history(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Query(query): Query<NodeLanClientsHistoryQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let now = now_ms();
    let end_ms = query.end_ms.unwrap_or(now);
    let start_ms = query.start_ms.unwrap_or_else(|| {
        end_ms.saturating_sub(crate::storage::lan_client_hourly::RETENTION_30D_MS)
    });
    if end_ms < start_ms {
        return json_error(StatusCode::BAD_REQUEST, "end_ms must be >= start_ms");
    }
    let limit = query
        .limit
        .unwrap_or(crate::storage::lan_client_hourly::DEFAULT_RANKING_LIMIT);
    match crate::storage::lan_client_hourly::query_lan_client_ranking(
        &state.db,
        &node_id,
        start_ms,
        end_ms,
        query.scope.as_deref(),
        limit,
    ) {
        Ok(res) => {
            let dto = NodeLanClientsHistoryResponseDto {
                node_id: res.node_id,
                window_start_ms: res.window_start_ms,
                window_end_ms: res.window_end_ms,
                retention_days: res.retention_days,
                truncated: res.truncated,
                merged_rows: res.merged_rows,
                merged_bytes: res.merged_bytes,
                total_clients: res.total_clients,
                returned_clients: res.returned_clients,
                source_note: "按小时汇总内网接口流量，设备地址变更前的流量保留在原记录中。"
                    .to_string(),
                clients: res
                    .clients
                    .into_iter()
                    .map(|c| LanClientHourlyRankDto {
                        scope: c.scope,
                        observation_point: c.observation_point,
                        source: c.source,
                        ip: c.ip,
                        mac: c.mac,
                        hostname: c.hostname,
                        evidence: c.evidence,
                        policy: c.policy,
                        upload_bytes: c.upload_bytes,
                        download_bytes: c.download_bytes,
                        total_bytes: c.total_bytes,
                        covered_duration_ms: c.covered_duration_ms,
                        sample_count: c.sample_count,
                        quality_flags: c.quality_flags,
                        is_overflow: c.is_overflow,
                    })
                    .collect(),
                policies: res
                    .policies
                    .into_iter()
                    .map(|p| LanClientPolicyRankDto {
                        scope: p.scope,
                        observation_point: p.observation_point,
                        source: p.source,
                        policy: p.policy,
                        upload_bytes: p.upload_bytes,
                        download_bytes: p.download_bytes,
                        total_bytes: p.total_bytes,
                        client_count: p.client_count,
                        quality_flags: p.quality_flags,
                    })
                    .collect(),
                hourly: res
                    .hourly
                    .into_iter()
                    .map(|h| LanClientHourlyBucketDto {
                        bucket_start_ms: h.bucket_start_ms,
                        upload_bytes: h.upload_bytes,
                        download_bytes: h.download_bytes,
                        total_bytes: h.total_bytes,
                        covered_duration_ms: h.covered_duration_ms,
                        quality_flags: h.quality_flags,
                        merged_rows: h.merged_rows,
                        merged_bytes: h.merged_bytes,
                    })
                    .collect(),
            };
            (StatusCode::OK, Json(dto)).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn get_node_domains(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Query(query): Query<NodeDomainsQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let dto = build_node_domains_dto(
        &node_id,
        &state.nodes,
        &state.realtime,
        query.obs.as_deref(),
        query.direction.as_deref(),
    );
    (StatusCode::OK, Json(dto)).into_response()
}

async fn get_node_domains_history(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Query(query): Query<NodeDomainsHistoryQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let now = now_ms();
    let end_ms = query.end_ms.unwrap_or(now);
    let start_ms = query
        .start_ms
        .unwrap_or_else(|| end_ms.saturating_sub(crate::storage::domain_hourly::RETENTION_30D_MS));
    if end_ms < start_ms {
        return json_error(StatusCode::BAD_REQUEST, "end_ms must be >= start_ms");
    }
    let limit = query
        .limit
        .unwrap_or(crate::storage::domain_hourly::DEFAULT_DOMAIN_LIMIT);
    match crate::storage::domain_hourly::query_domain_history(
        &state.db,
        &node_id,
        start_ms,
        end_ms,
        query.obs.as_deref(),
        query.direction.as_deref(),
        limit,
    ) {
        Ok(res) => {
            let dto = NodeDomainsHistoryResponseDto {
                node_id: res.node_id,
                window_start_ms: res.window_start_ms,
                window_end_ms: res.window_end_ms,
                retention_days: res.retention_days,
                truncated: res.truncated,
                estimated: res.estimated,
                merged_rows: res.merged_rows,
                merged_bytes: res.merged_bytes,
                total_domains: res.total_domains,
                returned_domains: res.returned_domains,
                source_note: "归属覆盖率为同一观测点、同一时段内已归属流量占观测流量的比例，已归属流量包含「其他域名」。".to_string(),
                domains: res
                    .domains
                    .into_iter()
                    .map(|d| DomainRankDto {
                        scope: d.scope,
                        observation_point: d.observation_point,
                        direction: d.direction,
                        source: d.source,
                        domain: d.domain,
                        evidence: d.evidence,
                        metering_coverage: d.metering_coverage,
                        bytes: d.bytes,
                        sample_count: d.sample_count,
                        covered_duration_ms: d.covered_duration_ms,
                        quality_flags: d.quality_flags,
                        is_estimated: d.is_estimated,
                    })
                    .collect(),
                coverage_by_obs: res
                    .coverage_by_obs
                    .into_iter()
                    .map(|c| DomainObsCoverageDto {
                        scope: c.scope,
                        observation_point: c.observation_point,
                        source: c.source,
                        observed_bytes: c.observed_bytes,
                        attributed_bytes: c.attributed_bytes,
                        other_bytes: c.other_bytes,
                        unknown_bytes: c.unknown_bytes,
                        attribution_coverage_ratio: c.attribution_coverage_ratio,
                        metering_coverage: c.metering_coverage,
                        quality_flags: c.quality_flags,
                        estimated: c.estimated,
                    })
                    .collect(),
                hourly: res
                    .hourly
                    .into_iter()
                    .map(|h| DomainHourlyBucketDto {
                        bucket_start_ms: h.bucket_start_ms,
                        scope: h.scope,
                        observation_point: h.observation_point,
                        observed_bytes: h.observed_bytes,
                        attributed_bytes: h.attributed_bytes,
                        other_bytes: h.other_bytes,
                        unknown_bytes: h.unknown_bytes,
                        attribution_coverage_ratio: h.attribution_coverage_ratio,
                        metering_coverage: h.metering_coverage,
                        quality_flags: h.quality_flags,
                        estimated: h.estimated,
                        merged_rows: h.merged_rows,
                        merged_bytes: h.merged_bytes,
                    })
                    .collect(),
            };
            (StatusCode::OK, Json(dto)).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn get_node_detail_series(
    State(state): State<WebState>,
    headers: HeaderMap,
    AxumPath(node_id): AxumPath<String>,
    Query(query): Query<NodeDetailSeriesQuery>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let mut dto = build_node_detail_series(&node_id, query.iface.as_deref(), &state.realtime);
    if query.memory {
        dto.memory = Some(overview::memory_series(&node_id, &state.realtime));
    }
    let cpu_req = query.cpu.as_deref().map(str::trim);
    let requested = cpu_req
        .and_then(|cpu| cpu.strip_prefix("cpu"))
        .and_then(|index| index.parse::<u32>().ok());
    if cpu_req == Some("cores") || requested.is_some() {
        let detail = state
            .leases
            .cpu_detail_series(&node_id, requested, now_ms());
        overview::apply_cpu_detail_series(&mut dto, detail);
    }
    (StatusCode::OK, Json(dto)).into_response()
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
    let end = query
        .end_ms
        .unwrap_or(now + crate::ingest::aggregate::BUCKET_30S_MS);
    let start = query
        .start_ms
        .unwrap_or(now.saturating_sub(3_600_000))
        .max(now.saturating_sub(state.ingest.history_retention().raw_ms));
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
                .filter(|row| {
                    !crate::storage::is_legacy_cpu_series(&query.metric_id, &row.labels_json)
                })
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
    if !is_origin_allowed(&headers, &uri, &state) {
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

const MAX_SUBSCRIBE_NODE_IDS: usize = 256;
const MAX_SUBSCRIBE_REQUESTS: usize = 32;

struct WsClientBuffer {
    max_bytes: usize,
    slow_timeout: Duration,
    p1_control: VecDeque<String>,
    p2_deltas: HashMap<String, String>,
    p2_order: VecDeque<String>,
    p3_flows: HashMap<String, String>,
    p3_order: VecDeque<String>,
    p3_topologies: HashMap<String, String>,
    p3_topo_order: VecDeque<String>,
    pending_bytes: usize,
    over_limit_since: Option<tokio::time::Instant>,
}

impl WsClientBuffer {
    fn new(max_bytes: usize, slow_timeout: Duration) -> Self {
        Self {
            max_bytes: max_bytes.max(1024),
            slow_timeout,
            p1_control: VecDeque::new(),
            p2_deltas: HashMap::new(),
            p2_order: VecDeque::new(),
            p3_flows: HashMap::new(),
            p3_order: VecDeque::new(),
            p3_topologies: HashMap::new(),
            p3_topo_order: VecDeque::new(),
            pending_bytes: 0,
            over_limit_since: None,
        }
    }

    fn enforce_budget(&mut self, realtime: &RealtimeStore) -> bool {
        while self.pending_bytes > self.max_bytes {
            if let Some(nid) = self.p3_order.pop_front() {
                if let Some(old) = self.p3_flows.remove(&nid) {
                    self.pending_bytes = self.pending_bytes.saturating_sub(old.len());
                    realtime.record_flow_snapshot_replacement();
                    continue;
                }
            }
            if let Some(nid) = self.p3_topo_order.pop_front() {
                if let Some(old) = self.p3_topologies.remove(&nid) {
                    self.pending_bytes = self.pending_bytes.saturating_sub(old.len());
                    continue;
                }
            }
            if let Some(nid) = self.p2_order.pop_front() {
                if let Some(old) = self.p2_deltas.remove(&nid) {
                    self.pending_bytes = self.pending_bytes.saturating_sub(old.len());
                    continue;
                }
            }
            break;
        }
        if self.pending_bytes > self.max_bytes {
            let now = tokio::time::Instant::now();
            let since = *self.over_limit_since.get_or_insert(now);
            if now.duration_since(since) >= self.slow_timeout {
                return false;
            }
        } else {
            self.over_limit_since = None;
        }
        true
    }

    fn enqueue_p1(&mut self, payload: String, realtime: &RealtimeStore) -> bool {
        self.pending_bytes = self.pending_bytes.saturating_add(payload.len());
        self.p1_control.push_back(payload);
        self.enforce_budget(realtime)
    }

    fn enqueue_delta(
        &mut self,
        node_id: String,
        payload: String,
        realtime: &RealtimeStore,
    ) -> bool {
        if let Some(old) = self.p2_deltas.insert(node_id.clone(), payload) {
            self.pending_bytes = self.pending_bytes.saturating_sub(old.len());
        } else {
            self.p2_order.push_back(node_id.clone());
        }
        let added = self.p2_deltas.get(&node_id).map(|s| s.len()).unwrap_or(0);
        self.pending_bytes = self.pending_bytes.saturating_add(added);
        self.enforce_budget(realtime)
    }

    fn enqueue_flow(&mut self, node_id: String, payload: String, realtime: &RealtimeStore) -> bool {
        if let Some(old) = self.p3_flows.insert(node_id.clone(), payload) {
            self.pending_bytes = self.pending_bytes.saturating_sub(old.len());
            realtime.record_flow_snapshot_replacement();
        } else {
            self.p3_order.push_back(node_id.clone());
        }
        let added = self.p3_flows.get(&node_id).map(|s| s.len()).unwrap_or(0);
        self.pending_bytes = self.pending_bytes.saturating_add(added);
        self.enforce_budget(realtime)
    }

    fn enqueue_topology(
        &mut self,
        node_id: String,
        payload: String,
        realtime: &RealtimeStore,
    ) -> bool {
        if let Some(old) = self.p3_topologies.insert(node_id.clone(), payload) {
            self.pending_bytes = self.pending_bytes.saturating_sub(old.len());
        } else {
            self.p3_topo_order.push_back(node_id.clone());
        }
        let added = self
            .p3_topologies
            .get(&node_id)
            .map(|s| s.len())
            .unwrap_or(0);
        self.pending_bytes = self.pending_bytes.saturating_add(added);
        self.enforce_budget(realtime)
    }

    fn pop_next(&mut self) -> Option<String> {
        if let Some(p1) = self.p1_control.pop_front() {
            self.pending_bytes = self.pending_bytes.saturating_sub(p1.len());
            if self.pending_bytes <= self.max_bytes {
                self.over_limit_since = None;
            }
            return Some(p1);
        }
        while let Some(nid) = self.p2_order.pop_front() {
            if let Some(p2) = self.p2_deltas.remove(&nid) {
                self.pending_bytes = self.pending_bytes.saturating_sub(p2.len());
                if self.pending_bytes <= self.max_bytes {
                    self.over_limit_since = None;
                }
                return Some(p2);
            }
        }
        while let Some(nid) = self.p3_order.pop_front() {
            if let Some(p3) = self.p3_flows.remove(&nid) {
                self.pending_bytes = self.pending_bytes.saturating_sub(p3.len());
                if self.pending_bytes <= self.max_bytes {
                    self.over_limit_since = None;
                }
                return Some(p3);
            }
        }
        while let Some(nid) = self.p3_topo_order.pop_front() {
            if let Some(p3) = self.p3_topologies.remove(&nid) {
                self.pending_bytes = self.pending_bytes.saturating_sub(p3.len());
                if self.pending_bytes <= self.max_bytes {
                    self.over_limit_since = None;
                }
                return Some(p3);
            }
        }
        None
    }
}

struct WsCleanupGuard {
    sessions: SessionStore,
    leases: LeaseManager,
    sub_id: u64,
    session_id: String,
    cancel: CancellationToken,
}

impl Drop for WsCleanupGuard {
    fn drop(&mut self) {
        self.leases.remove_subscriber(self.sub_id);
        self.sessions.release_ws(&self.session_id, &self.cancel);
    }
}

fn queue_realtime_event(
    ev: RealtimeEvent,
    state: &WebState,
    filter_nodes: &[String],
    detail_nodes: &HashSet<String>,
    buf: &mut WsClientBuffer,
) -> bool {
    match ev {
        RealtimeEvent::SamplesUpdated { node_id, .. }
        | RealtimeEvent::NodeStatusChanged { node_id, .. } => {
            if !filter_nodes.is_empty() && !filter_nodes.contains(&node_id) {
                return true;
            }
            if let Some(rec) = state.nodes.get(&node_id) {
                let now = now_ms();
                let (node, points) = build_node_view(&rec, &state.realtime, &state.leases, now);
                let storage = build_storage_summary(&state.ingest, &state.realtime);
                let msg = WsServerMessage::Delta {
                    server_time_ms: now,
                    node: Box::new(node),
                    points,
                    storage,
                };
                if let Ok(json) = serde_json::to_string(&msg) {
                    return buf.enqueue_delta(node_id, json, &state.realtime);
                }
            }
            true
        }
        RealtimeEvent::FlowUpdated { node_id } => {
            if !detail_nodes.contains(&node_id) {
                return true;
            }
            if let Some(snap) = state.realtime.latest_flow_snapshot(&node_id) {
                let msg = WsServerMessage::FlowSnapshot {
                    snapshot: flow_snapshot_to_dto(&node_id, &snap),
                };
                if let Ok(json) = serde_json::to_string(&msg) {
                    return buf.enqueue_flow(node_id, json, &state.realtime);
                }
            }
            true
        }
        RealtimeEvent::FlowCleared { node_id } => {
            if !filter_nodes.is_empty() && !filter_nodes.contains(&node_id) {
                return true;
            }
            let msg = WsServerMessage::FlowCleared { node_id };
            if let Ok(json) = serde_json::to_string(&msg) {
                return buf.enqueue_p1(json, &state.realtime);
            }
            true
        }
        RealtimeEvent::TopologyUpdated { node_id } => {
            if !filter_nodes.contains(&node_id) && !detail_nodes.contains(&node_id) {
                return true;
            }
            if let Some(snap) = state.realtime.latest_topology(&node_id) {
                let msg = WsServerMessage::Topology {
                    topology: topology_to_dto(&node_id, &snap),
                };
                if let Ok(json) = serde_json::to_string(&msg) {
                    return buf.enqueue_topology(node_id, json, &state.realtime);
                }
            }
            true
        }
        RealtimeEvent::LeaseChanged { node_id } => {
            if !filter_nodes.is_empty() && !filter_nodes.contains(&node_id) {
                return true;
            }
            let msg = WsServerMessage::LeaseStatus {
                leases: active_lease_dtos(&state.leases, &node_id),
                node_id,
            };
            if let Ok(json) = serde_json::to_string(&msg) {
                return buf.enqueue_p1(json, &state.realtime);
            }
            true
        }
        RealtimeEvent::CommitFailed { reason, .. } => {
            let msg = WsServerMessage::Error {
                message: format!("storage commit failed: {reason}"),
            };
            if let Ok(json) = serde_json::to_string(&msg) {
                return buf.enqueue_p1(json, &state.realtime);
            }
            true
        }
    }
}

async fn handle_ws(
    mut socket: WebSocket,
    state: WebState,
    session_id: String,
    cancel: CancellationToken,
) {
    let sub_id = state.leases.next_subscriber_id();
    let _guard = WsCleanupGuard {
        sessions: state.sessions.clone(),
        leases: state.leases.clone(),
        sub_id,
        session_id,
        cancel: cancel.clone(),
    };

    let mut rx_events = state.realtime.subscribe();
    let mut subscribed = false;
    let mut filter_nodes: Vec<String> = Vec::new();
    let mut detail_nodes: HashSet<String> = HashSet::new();
    let mut journal: Option<JournalFollow> = None;
    let mut buf = WsClientBuffer::new(state.ws_max_pending_bytes, state.ws_slow_timeout);

    loop {
        if subscribed {
            loop {
                match rx_events.try_recv() {
                    Ok(ev) => {
                        if !queue_realtime_event(ev, &state, &filter_nodes, &detail_nodes, &mut buf)
                        {
                            state.realtime.record_slow_client_disconnect();
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                        let snapshot = build_overview_snapshot(
                            &state.nodes,
                            &state.realtime,
                            &state.leases,
                            &state.ingest,
                            &filter_nodes,
                        );
                        if let Ok(json) =
                            serde_json::to_string(&WsServerMessage::Snapshot { snapshot })
                        {
                            if !buf.enqueue_p1(json, &state.realtime) {
                                state.realtime.record_slow_client_disconnect();
                                return;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                    Err(tokio::sync::broadcast::error::TryRecvError::Closed) => return,
                }
            }
        }

        if let Some(frame) = buf.pop_next() {
            match tokio::time::timeout(
                state.ws_slow_timeout,
                socket.send(WsMessage::Text(frame.into())),
            )
            .await
            {
                Ok(Ok(())) => continue,
                Err(_) => {
                    warn!(sub_id, "slow websocket client send timeout; disconnecting");
                    state.realtime.record_slow_client_disconnect();
                    return;
                }
                Ok(Err(_)) => return,
            }
        }

        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = tokio::time::timeout(
                    Duration::from_millis(500),
                    socket.send(WsMessage::Close(None)),
                ).await;
                break;
            }
            ev = rx_events.recv(), if subscribed => {
                match ev {
                    Ok(ev) => {
                        if !queue_realtime_event(ev, &state, &filter_nodes, &detail_nodes, &mut buf) {
                            state.realtime.record_slow_client_disconnect();
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let snapshot = build_overview_snapshot(
                            &state.nodes,
                            &state.realtime,
                            &state.leases,
                            &state.ingest,
                            &filter_nodes,
                        );
                        if let Ok(json) = serde_json::to_string(&WsServerMessage::Snapshot { snapshot }) {
                            if !buf.enqueue_p1(json, &state.realtime) {
                                state.realtime.record_slow_client_disconnect();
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
                            if !buf.enqueue_p1(format!("pong:{rest}"), &state.realtime) {
                                state.realtime.record_slow_client_disconnect();
                                break;
                            }
                            continue;
                        }
                        match serde_json::from_str::<WsClientMessage>(&text) {
                            Ok(WsClientMessage::Subscribe {
                                node_ids,
                                requests,
                                view,
                                ..
                            }) => {
                                if node_ids.len() > MAX_SUBSCRIBE_NODE_IDS
                                    || requests.len() > MAX_SUBSCRIBE_REQUESTS
                                {
                                    let err_msg = WsServerMessage::Error {
                                        message: format!(
                                            "subscription limit exceeded (node_ids <= {MAX_SUBSCRIBE_NODE_IDS}, requests <= {MAX_SUBSCRIBE_REQUESTS})"
                                        ),
                                    };
                                    if let Ok(json) = serde_json::to_string(&err_msg) {
                                        let _ = buf.enqueue_p1(json, &state.realtime);
                                    }
                                    continue;
                                }
                                subscribed = true;
                                filter_nodes = node_ids;
                                let demands: Vec<LeaseDemand> = if view.as_deref() == Some("history") {
                                    Vec::new()
                                } else {
                                    requests
                                        .into_iter()
                                        .map(|r| LeaseDemand {
                                            node_id: r.node_id,
                                            module_id: r.module_id,
                                            interval_ms: r.interval_ms,
                                            include_details: r.include_details,
                                        })
                                        .collect()
                                };
                                detail_nodes = demands
                                    .iter()
                                    .filter(|d| d.module_id == "conntrack" && d.include_details)
                                    .map(|d| d.node_id.clone())
                                    .collect();
                                let affected = state.leases.set_subscription(sub_id, demands);
                                let snapshot = build_overview_snapshot(
                                    &state.nodes,
                                    &state.realtime,
                                    &state.leases,
                                    &state.ingest,
                                    &filter_nodes,
                                );
                                let out = WsServerMessage::Snapshot { snapshot };
                                if let Ok(json) = serde_json::to_string(&out) {
                                    if !buf.enqueue_p1(json, &state.realtime) {
                                        state.realtime.record_slow_client_disconnect();
                                        break;
                                    }
                                }
                                for nid in affected {
                                    let ls = WsServerMessage::LeaseStatus {
                                        leases: active_lease_dtos(&state.leases, &nid),
                                        node_id: nid,
                                    };
                                    if let Ok(json) = serde_json::to_string(&ls) {
                                        let _ = buf.enqueue_p1(json, &state.realtime);
                                    }
                                }
                                for nid in &detail_nodes {
                                    if let Some(snap) = state.realtime.latest_flow_snapshot(nid) {
                                        let msg = WsServerMessage::FlowSnapshot {
                                            snapshot: flow_snapshot_to_dto(nid, &snap),
                                        };
                                        if let Ok(json) = serde_json::to_string(&msg) {
                                            let _ = buf.enqueue_flow(nid.clone(), json, &state.realtime);
                                        }
                                    }
                                }
                                if view.as_deref() != Some("history") {
                                    for nid in &filter_nodes {
                                        if let Some(snap) = state.realtime.latest_topology(nid) {
                                            let msg = WsServerMessage::Topology {
                                                topology: topology_to_dto(nid, &snap),
                                            };
                                            if let Ok(json) = serde_json::to_string(&msg) {
                                                let _ = buf.enqueue_topology(nid.clone(), json, &state.realtime);
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(request @ (WsClientMessage::SystemJournalFollow { .. } | WsClientMessage::JournalFollow { .. })) => {
                                let (node_id, target, cursor) = match request {
                                    WsClientMessage::SystemJournalFollow { node_id, subscription_id, cursor, category, max_priority } => {
                                        let filter = pilotd_proto::v1::SystemLogFilter { category, max_priority };
                                        (node_id, systemd::JournalTarget::System { subscription_id, filter }, cursor)
                                    }
                                    WsClientMessage::JournalFollow { node_id, unit, cursor } => {
                                        (node_id, systemd::JournalTarget::Unit(unit), cursor)
                                    }
                                    _ => unreachable!(),
                                };
                                journal = None;
                                match JournalFollow::start(&state, &node_id, &target, cursor) {
                                    Ok(follow) => journal = Some(follow),
                                    Err(error) => {
                                        let frame = journal_error(&node_id, &target, error);
                                        if !buf.enqueue_p1(frame, &state.realtime) {
                                            state.realtime.record_slow_client_disconnect();
                                            break;
                                        }
                                    }
                                }
                            }
                            Ok(WsClientMessage::JournalCancel) => journal = None,
                            Ok(WsClientMessage::Ping { id }) => {
                                let out = WsServerMessage::Pong {
                                    id,
                                    server_time_ms: now_ms(),
                                };
                                if let Ok(json) = serde_json::to_string(&out) {
                                    if !buf.enqueue_p1(json, &state.realtime) {
                                        state.realtime.record_slow_client_disconnect();
                                        break;
                                    }
                                }
                            }
                            Err(_) => {
                                if !buf.enqueue_p1(format!("echo:{text}"), &state.realtime) {
                                    state.realtime.record_slow_client_disconnect();
                                    break;
                                }
                            }
                        }
                    }
                    WsMessage::Ping(data) => {
                        if tokio::time::timeout(
                            state.ws_slow_timeout,
                            socket.send(WsMessage::Pong(data)),
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    WsMessage::Close(_) => break,
                    _ => {}
                }
            }
            reply = async { journal.as_mut().expect("active journal follow").next().await }, if journal.is_some() => {
                let follow = journal.as_mut().expect("active journal follow");
                let frame = match reply.and_then(|response| follow.advance(response, buf.max_bytes)) {
                    Ok(frame) => frame,
                    Err(error) => {
                        let frame = follow.error_frame(error);
                        journal = None;
                        Some(frame)
                    }
                };
                if let Some(frame) = frame {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break,
                        result = tokio::time::timeout(
                            state.ws_slow_timeout,
                            socket.send(WsMessage::Text(frame.into())),
                        ) => match result {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => break,
                            Err(_) => {
                                state.realtime.record_slow_client_disconnect();
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
}
