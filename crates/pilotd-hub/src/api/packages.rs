use super::{
    json_error, peer_ip, require_session, require_session_and_csrf, snapshot::request_error,
    PeerAddr, WebState,
};
use axum::{
    extract::{DefaultBodyLimit, Extension, MatchedPath, Path, Query, State},
    http::{header::CACHE_CONTROL, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use pilotd_packages::{Filter, PackageReply, Request};
use pilotd_proto::v1::PackagesRequest;
use serde::Deserialize;

pub(super) fn routes() -> Router<WebState> {
    Router::new()
        .route("/", get(handle))
        .route("/search", get(handle))
        .route("/detail", get(handle))
        .route("/updates", post(handle))
        .route("/prepare", post(handle))
        .route("/build", post(handle))
        .route("/commit", post(handle))
        .route("/tasks", get(handle))
        .route("/tasks/{id}", get(handle))
        .route("/tasks/{id}/cancel", post(handle))
        .layer(DefaultBodyLimit::max(2048))
}

#[derive(Deserialize)]
struct Target {
    node_id: String,
    id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    name: String,
    source: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    id: String,
    ticket: String,
}

fn parse(path: &str, query: &axum::http::Uri, id: Option<String>, body: &[u8]) -> Option<Request> {
    let filter = || Query::<Filter>::try_from_uri(query).ok().map(|q| q.0);
    Some(match path.trim_end_matches('/').rsplit('/').next()? {
        "packages" => Request::List { filter: filter()? },
        "search" => Request::Search { filter: filter()? },
        "detail" => {
            let Query(Detail { name, source }) = Query::try_from_uri(query).ok()?;
            Request::Detail { name, source }
        }
        "tasks" => Request::Tasks,
        "{id}" => Request::Task { id: id? },
        "updates" => Request::Updates,
        "cancel" => Request::Cancel { id: id? },
        "prepare" => Request::Prepare {
            plan: serde_json::from_slice(body).ok()?,
        },
        action @ ("build" | "commit") => {
            let Approval { id, ticket } = serde_json::from_slice(body).ok()?;
            if action == "build" {
                Request::Build { id, ticket }
            } else {
                Request::Commit { id, ticket }
            }
        }
        _ => return None,
    })
}

async fn handle(
    State(state): State<WebState>,
    Path(target): Path<Target>,
    path: MatchedPath,
    source: Option<Extension<PeerAddr>>,
    request: axum::extract::Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let headers: &HeaderMap = &parts.headers;
    let node = target.node_id;
    let mut response = async {
        let write = parts.method == Method::POST;
        let session = if write {
            require_session_and_csrf(&state, headers)
        } else {
            require_session(&state, headers)
        };
        let (sid, auth) = match session {
            Ok(auth) => auth,
            Err(e) => return e,
        };
        let Ok(body) = axum::body::to_bytes(body, 2048).await else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        };
        let Some(op) = parse(path.as_str(), &parts.uri, target.id, &body).filter(Request::valid)
        else {
            return json_error(StatusCode::BAD_REQUEST, "invalid_request");
        };
        let (connection, peer) = match state.nodes.packages_peer(&node) {
            Ok(p) => p,
            Err(e) => return request_error(e),
        };
        let query = PackagesRequest {
            request_id: 0,
            actor: auth.process_actor,
            query_json: serde_json::to_vec(&op).expect("package request"),
        };
        let current = || {
            state.sessions.get(&sid).is_some()
                && state.nodes.supports_packages_on(&node, &connection)
        };
        let result = peer.package(query, current).await;
        if write {
            tracing::info!(%node, ip = %peer_ip(source), action = path.as_str(),
                received = result.is_ok(), "package request");
        }
        if !current() {
            return json_error(StatusCode::CONFLICT, "stale_connection");
        }
        let response = match result {
            Ok(r) => r,
            Err(e) => return request_error(e),
        };
        let Ok(reply) = serde_json::from_slice::<PackageReply>(&response.reply_json) else {
            return json_error(StatusCode::BAD_GATEWAY, "failed");
        };
        if reply.error.is_empty() {
            return Json(reply).into_response();
        }
        let status = match reply.error.as_str() {
            "denied" => StatusCode::FORBIDDEN,
            "busy" => StatusCode::TOO_MANY_REQUESTS,
            "not_found" => StatusCode::NOT_FOUND,
            "invalid_request" => StatusCode::BAD_REQUEST,
            "expired" | "stale" | "committing" => StatusCode::CONFLICT,
            _ => StatusCode::BAD_GATEWAY,
        };
        json_error(status, &reply.error)
    }
    .await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
