//! Reads the local dae control API without exposing its credential or write operations.

mod details;
mod discovery;
mod overview;

use std::fs::OpenOptions;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{ACCEPT, AUTHORIZATION, CONNECTION, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use pilotd_proto::dae::{SectionError, Snapshot, MAX_TEXT};
use serde::{de::DeserializeOwned, Deserialize};
use tokio::net::TcpStream;
use tokio::runtime::{Builder, Runtime};
use tokio::time::{timeout_at, Instant};

use crate::config::DaeConfig;

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOKEN_BYTES: u64 = 4 * 1024;
const ROUND_TIMEOUT: Duration = Duration::from_millis(1500);
const OVERVIEW_REUSE: Duration = Duration::from_millis(500);

// A detail query must coexist with periodic summary collection, but neither
// path can start a second read while its previous blocking job is still active.
static OVERVIEW_SLOT: Mutex<Option<CachedOverview>> = Mutex::new(None);
static DETAIL_SLOT: Mutex<[Option<Instant>; 3]> = Mutex::new([None; 3]);

struct CachedOverview {
    config: DaeConfig,
    completed: Instant,
    result: Result<Snapshot, &'static str>,
}

pub(crate) fn read(config: &DaeConfig, view: &str) -> Result<Snapshot, &'static str> {
    if config.enabled == Some(false) {
        return Err("disabled");
    }
    if !config.has_local_address() {
        return Err("denied");
    }

    if view == "overview" {
        return read_overview(config);
    }
    let mut snapshot = Snapshot {
        view: view.into(),
        collected_at_ms: now_ms(),
        ..Snapshot::default()
    };
    match view {
        "connections" | "dns" | "diagnostics" if config.allow_details => {
            let (index, interval) = match view {
                "connections" => (0, Duration::from_secs(1)),
                "dns" => (1, Duration::from_secs(1)),
                _ => (2, Duration::from_secs(15)),
            };
            let mut permits = try_slot(&DETAIL_SLOT)?;
            if permits[index].is_some_and(|last| last.elapsed() < interval) {
                return Err("busy");
            }
            permits[index] = Some(Instant::now());
            details::read(&Client::new(config)?, view, &mut snapshot)?;
        }
        "connections" | "dns" | "diagnostics" => return Err("denied"),
        _ => return Err("unsupported"),
    }
    if !snapshot.validate(view) {
        return Err("invalid_response");
    }
    Ok(snapshot)
}

fn read_overview(config: &DaeConfig) -> Result<Snapshot, &'static str> {
    // Each caller queues at most one job on its existing worker. If the
    // periodic collector and live view overlap, both use the same read.
    let mut cached = OVERVIEW_SLOT
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(entry) = cached.as_ref() {
        if &entry.config == config && entry.completed.elapsed() < OVERVIEW_REUSE {
            return entry.result.clone();
        }
    }
    let result = (|| {
        let mut snapshot = Snapshot {
            view: "overview".into(),
            collected_at_ms: now_ms(),
            ..Snapshot::default()
        };
        let result = Client::new(config).and_then(|client| overview::read(&client, &mut snapshot));
        if let Err(code) = result {
            let process = discovery::process_overview(config, code).ok_or(code)?;
            snapshot.overview = Some(process);
            snapshot.errors.clear();
            snapshot.truncated = false;
        }
        if !snapshot.validate("overview") {
            return Err("invalid_response");
        }
        Ok(snapshot)
    })();
    *cached = Some(CachedOverview {
        config: config.clone(),
        completed: Instant::now(),
        result: result.clone(),
    });
    result
}

fn try_slot<T>(slot: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, &'static str> {
    match slot.try_lock() {
        Ok(guard) => Ok(guard),
        Err(TryLockError::WouldBlock) => Err("busy"),
        Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
    }
}

pub(super) struct Client {
    runtime: Runtime,
    address: SocketAddr,
    token: Option<hyper::header::HeaderValue>,
    deadline: Instant,
}

impl Client {
    fn new(config: &DaeConfig) -> Result<Self, &'static str> {
        let mut client = Self {
            runtime: Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "unavailable")?,
            address: config.address,
            token: None,
            deadline: Instant::now() + ROUND_TIMEOUT,
        };
        let use_token = if config.enabled.is_none() {
            discovery::requires_token(&client)?
        } else {
            config.token_file.is_some()
        };
        if use_token {
            let path = config.token_file.as_deref().ok_or("permission_denied")?;
            client.token = Some(read_token(path)?);
        }
        Ok(client)
    }

    pub(super) fn get<T: DeserializeOwned>(&self, path: &'static str) -> Result<T, &'static str> {
        self.get_until(path, self.deadline)
    }

    pub(super) fn overview_section<T: DeserializeOwned>(
        &self,
        path: &'static str,
    ) -> Result<T, &'static str> {
        // One slow optional resource must leave time to verify the same runtime generation.
        let deadline = (Instant::now() + Duration::from_millis(450))
            .min(self.deadline - Duration::from_millis(300));
        self.get_until(path, deadline)
    }

    fn get_until<T: DeserializeOwned>(
        &self,
        path: &'static str,
        deadline: Instant,
    ) -> Result<T, &'static str> {
        if Instant::now() >= deadline {
            return Err("timeout");
        }
        let body = self
            .runtime
            .block_on(async { timeout_at(deadline, self.get_body(path)).await })
            .map_err(|_| "timeout")??;
        serde_json::from_slice(&body).map_err(|_| "invalid_response")
    }

    async fn get_body(&self, path: &'static str) -> Result<Vec<u8>, &'static str> {
        let stream = TcpStream::connect(self.address).await.map_err(io_error)?;
        let (mut sender, connection) = http1::Builder::new()
            .max_buf_size(16 * 1024)
            .max_headers(48)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|_| "unavailable")?;
        let socket = tokio::spawn(connection);
        let _close = AbortOnDrop(socket.abort_handle());

        let mut request = Request::get(path)
            .header(HOST, self.address.to_string())
            .header(ACCEPT, "application/json")
            .header(CONNECTION, "close");
        if let Some(token) = &self.token {
            request = request.header(AUTHORIZATION, token.clone());
        }
        let mut response = sender
            .send_request(
                request
                    .body(Empty::<Bytes>::new())
                    .map_err(|_| "unsupported")?,
            )
            .await
            .map_err(|error| {
                if error.is_parse() {
                    "invalid_response"
                } else {
                    "unavailable"
                }
            })?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err("denied"),
            StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::NOT_IMPLEMENTED => return Err("unsupported"),
            StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => return Err("timeout"),
            StatusCode::TOO_MANY_REQUESTS => return Err("busy"),
            StatusCode::PAYLOAD_TOO_LARGE => return Err("too_large"),
            status if status.is_server_error() => return Err("unavailable"),
            _ => return Err("invalid_response"),
        }
        let limit = if path == "/api" {
            16 * 1024
        } else {
            MAX_BODY_BYTES
        };
        if let Some(length) = response
            .headers()
            .get(hyper::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        {
            if length > limit as u64 {
                return Err("too_large");
            }
        }

        let mut body = Vec::new();
        while let Some(frame) = response.body_mut().frame().await {
            let frame = frame.map_err(|_| "invalid_response")?;
            if let Ok(bytes) = frame.into_data() {
                if bytes.len() > limit - body.len() {
                    return Err("too_large");
                }
                body.extend_from_slice(&bytes);
            }
        }
        Ok(body)
    }
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn read_token(path: &Path) -> Result<hyper::header::HeaderValue, &'static str> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "denied")?;
    if !file.metadata().map_err(|_| "denied")?.is_file() {
        return Err("denied");
    }
    let mut token = Vec::new();
    file.take(MAX_TOKEN_BYTES + 1)
        .read_to_end(&mut token)
        .map_err(|_| "denied")?;
    if token.len() as u64 > MAX_TOKEN_BYTES {
        return Err("denied");
    }
    while matches!(token.last(), Some(b'\r' | b'\n')) {
        token.pop();
    }
    if token.is_empty() || !token.iter().all(|b| b.is_ascii_graphic() && *b != b',') {
        return Err("denied");
    }
    let mut value = b"Bearer ".to_vec();
    value.extend_from_slice(&token);
    let mut header = hyper::header::HeaderValue::from_bytes(&value).map_err(|_| "denied")?;
    header.set_sensitive(true);
    Ok(header)
}

fn io_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::TimedOut => "timeout",
        io::ErrorKind::PermissionDenied => "denied",
        _ => "unavailable",
    }
}

pub(super) fn text(mut value: String) -> String {
    value.retain(|c| !c.is_control());
    value.truncate(value.floor_char_boundary(MAX_TEXT));
    value
}

// The native API uses decimal strings for full-width integers. Also accept JSON
// safe unsigned integer encodings used by some versions for related fields.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum UInt64 {
    Integer(u64),
    Decimal(String),
}

impl UInt64 {
    pub(super) fn value(self) -> Option<u64> {
        match self {
            Self::Integer(value) => Some(value),
            Self::Decimal(value) => value.parse().ok(),
        }
    }
}

pub(super) fn section<T>(
    snapshot: &mut Snapshot,
    section: &str,
    result: Result<T, &'static str>,
) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(code) => {
            snapshot.errors.push(SectionError {
                section: section.into(),
                code: code.into(),
            });
            None
        }
    }
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};

    use super::*;

    struct Reply {
        path: &'static str,
        status: &'static str,
        body: &'static str,
    }

    fn fixture(replies: Vec<Reply>) -> (DaeConfig, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = DaeConfig {
            enabled: Some(true),
            address: listener.local_addr().unwrap(),
            ..DaeConfig::default()
        };
        let worker = thread::spawn(move || {
            for reply in replies {
                let mut connection = accept_request(&listener);
                assert_request(&mut connection, reply.path);
                write!(
                    connection,
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.body
                )
                .unwrap();
            }
        });
        (config, worker)
    }

    fn accept_request(listener: &TcpListener) -> TcpStream {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match listener.accept() {
                Ok((connection, _)) => return connection,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for the Agent request"
                    );
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("fixture accept: {error}"),
            }
        }
    }

    fn assert_request(connection: &mut TcpStream, path: &str) {
        connection
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(connection);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
    }

    fn overview_replies(generation: &'static str) -> Vec<Reply> {
        vec![
            Reply {
                path: "/api/v1/runtime",
                status: "200 OK",
                body: r#"{
                    "instance_id": "daemon-1",
                    "lifecycle": {"state": "running", "uptime_seconds": "123"},
                    "generation": {"active_id": "gen-1"},
                    "datapath": {"state": "active"},
                    "traffic": {
                        "observed_by": "userspace",
                        "bytes": {"upload": "18446744073709551615", "download": "0"}
                    }
                }"#,
            },
            Reply {
                path: "/api/v1/version",
                status: "200 OK",
                body: r#"{"api": {"major": 1}, "engine": {"name": "dae", "version": "v2.1.3"}}"#,
            },
            Reply {
                path: "/api/v1/runtime/outbounds",
                status: "404 Not Found",
                body: r#"{"error": {"message": "untrusted data"}}"#,
            },
            Reply {
                path: "/api/v1/groups",
                status: "200 OK",
                body: r#"[{
                    "id": "g_proxy",
                    "name": "proxy",
                    "policy": {"kind": "urltest", "native": "min"},
                    "member_count": 1,
                    "selection": {"tcp_member_id": "n_a", "udp_member_id": null}
                }]"#,
            },
            Reply {
                path: "/api/v1/nodes?limit=256",
                status: "200 OK",
                body: r#"{"next_cursor": "opaque", "nodes": [{
                    "id": "n_a", "name": "test-node", "group_ids": ["g_proxy"],
                    "health": [{
                        "transport": "tcp", "purpose": "data", "ip_version": "ipv4",
                        "state": "healthy", "latency_ms": 22.5, "warmth": "unknown",
                        "observed_at": "2026-12-30T01:00:00Z"
                    }]
                }]}"#,
            },
            Reply {
                path: "/api/v1/runtime",
                status: "200 OK",
                body: generation,
            },
        ]
    }

    #[test]
    fn auto_starts_with_public_discovery_and_never_grants_details() {
        let mut replies = overview_replies(
            r#"{"instance_id":"daemon-1","lifecycle":{"state":"running"},"generation":{"active_id":"gen-1"}}"#,
        );
        replies.insert(0, Reply {
            path: "/api",
            status: "200 OK",
            body: r#"{"name":"daeuniverse/native","api_major":1,"auth":{"mode":"token","anonymous_loopback":true}}"#,
        });
        let (mut config, worker) = fixture(replies);
        config.enabled = None;
        // An anonymous endpoint does not need access to a configured key.
        config.token_file = Some("/unreadable/dae.token".into());
        assert_eq!(read(&config, "dns").unwrap_err(), "denied");
        let data = read(&config, "overview").unwrap().overview.unwrap();
        assert_eq!(data.version.as_deref(), Some("v2.1.3"));
        worker.join().unwrap();
    }

    #[test]
    fn auto_detects_protected_and_incompatible_apis_before_reading_a_token() {
        for (body, expected) in [
            (
                r#"{"name":"daeuniverse/native","api_major":1,"auth":{"mode":"token"}}"#,
                "permission_denied",
            ),
            (
                r#"{"name":"daeuniverse/native","api_major":2,"auth":{"mode":"token"}}"#,
                "unsupported",
            ),
        ] {
            let (mut config, worker) = fixture(vec![Reply {
                path: "/api",
                status: "200 OK",
                body,
            }]);
            config.enabled = None;
            if expected == "unsupported" {
                config.token_file = Some("/unreadable/dae.token".into());
            }
            assert_eq!(read(&config, "overview").unwrap_err(), expected);
            worker.join().unwrap();
        }
    }

    #[test]
    fn concurrent_reload_does_not_mix_generations() {
        let (config, worker) = fixture(overview_replies(
            r#"{"instance_id":"daemon-1","lifecycle":{"state":"running"},"generation":{"active_id":"gen-2"}}"#,
        ));
        assert_eq!(read(&config, "overview").unwrap_err(), "unavailable");
        worker.join().unwrap();
    }

    #[test]
    fn optional_resources_degrade_and_recent_overview_is_shared() {
        let (config, worker) = fixture(overview_replies(
            r#"{"instance_id":"daemon-1","lifecycle":{"state":"running"},"generation":{"active_id":"gen-1"}}"#,
        ));
        let snapshot = read(&config, "overview").unwrap();
        let shared = read(&config, "overview").unwrap();
        worker.join().unwrap();

        assert_eq!(snapshot.collected_at_ms, shared.collected_at_ms);
        assert!(snapshot.truncated);
        assert_eq!(snapshot.errors.len(), 1);
        assert_eq!(snapshot.errors[0].section, "outbounds");
        assert_eq!(snapshot.errors[0].code, "unsupported");
        let overview = snapshot.overview.unwrap();
        assert_eq!(overview.runtime.unwrap().upload_bytes, Some(u64::MAX));
        assert_eq!(overview.groups[0].tcp_member_id.as_deref(), Some("n_a"));
        assert_eq!(overview.nodes[0].health[0].ip_version, "4");
        assert_eq!(overview.nodes[0].health[0].latency_ms, Some(22.5));
    }

    #[test]
    fn forbidden_details_and_redirects_do_not_expose_the_native_api() {
        let (config, worker) = fixture(vec![Reply {
            path: "/api/v1/runtime",
            status: "302 Found\r\nLocation: http://127.0.0.1:1/elsewhere",
            body: "",
        }]);
        assert_eq!(read(&config, "connections").unwrap_err(), "denied");
        assert_eq!(read(&config, "overview").unwrap_err(), "invalid_response");
        worker.join().unwrap();
    }

    #[test]
    fn native_body_size_is_checked_before_reading() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let config = DaeConfig {
            enabled: Some(true),
            address: listener.local_addr().unwrap(),
            ..DaeConfig::default()
        };
        let worker = thread::spawn(move || {
            let mut connection = accept_request(&listener);
            assert_request(&mut connection, "/api/v1/runtime");
            write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_BODY_BYTES + 1
            )
            .unwrap();
        });
        assert_eq!(read(&config, "overview").unwrap_err(), "too_large");
        worker.join().unwrap();
    }
}
