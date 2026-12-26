use axum::body::Body;
use axum::http::header::{ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, VARY};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "$PILOTD_EMBED_WEB_DIR"]
struct EmbeddedWebAssets;

fn content_type_for(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("");
    match ext {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn accepts_encoding(headers: &HeaderMap, encoding: &str) -> bool {
    headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|raw| {
            raw.split(',').any(|part| {
                let mut iter = part.trim().split(';');
                let enc = iter.next().unwrap_or("").trim();
                if !enc.eq_ignore_ascii_case(encoding) {
                    return false;
                }
                for param in iter {
                    if let Some(q) = param.trim().strip_prefix("q=") {
                        if q.trim() == "0" || q.trim() == "0.0" || q.trim() == "0.00" {
                            return false;
                        }
                    }
                }
                true
            })
        })
}

fn build_asset_response(asset_path: &str, headers: &HeaderMap) -> Option<Response> {
    let (data, encoding): (Vec<u8>, Option<&'static str>) = if accepts_encoding(headers, "br") {
        if let Some(f) = EmbeddedWebAssets::get(&format!("{asset_path}.br")) {
            (f.data.into_owned(), Some("br"))
        } else if accepts_encoding(headers, "gzip") {
            if let Some(f) = EmbeddedWebAssets::get(&format!("{asset_path}.gz")) {
                (f.data.into_owned(), Some("gzip"))
            } else {
                (EmbeddedWebAssets::get(asset_path)?.data.into_owned(), None)
            }
        } else {
            (EmbeddedWebAssets::get(asset_path)?.data.into_owned(), None)
        }
    } else if accepts_encoding(headers, "gzip") {
        if let Some(f) = EmbeddedWebAssets::get(&format!("{asset_path}.gz")) {
            (f.data.into_owned(), Some("gzip"))
        } else {
            (EmbeddedWebAssets::get(asset_path)?.data.into_owned(), None)
        }
    } else {
        (EmbeddedWebAssets::get(asset_path)?.data.into_owned(), None)
    };

    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type_for(asset_path))
        .header(VARY, HeaderValue::from_static("Accept-Encoding"))
        .body(Body::from(data))
        .ok()?;

    if let Some(enc) = encoding {
        resp.headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static(enc));
    }
    let cache = if asset_path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    Some(resp)
}

pub fn serve_embedded_path(raw_path: &str, headers: &HeaderMap) -> Response {
    let trimmed = raw_path.trim_start_matches('/');
    if trimmed.starts_with("api/") || trimmed == "api" || trimmed == "healthz" {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Reject direct access to precompressed sibling names
    if trimmed.ends_with(".br") || trimmed.ends_with(".gz") {
        return StatusCode::NOT_FOUND.into_response();
    }

    let candidate = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };

    if let Some(resp) = build_asset_response(candidate, headers) {
        return resp;
    }

    // A node ID can contain dots. Only the final segment names the page.
    let page = candidate
        .strip_prefix("nodes/")
        .and_then(|path| path.split_once('/'))
        .map_or(candidate, |(_, section)| section);
    if !page.contains('.') {
        if let Some(resp) = build_asset_response("index.html", headers) {
            return resp;
        }
    }

    StatusCode::NOT_FOUND.into_response()
}
