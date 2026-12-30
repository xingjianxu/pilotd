use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::header::{COOKIE, HOST, ORIGIN, RETRY_AFTER, SET_COOKIE};
use http::{Request, StatusCode, Version};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::{TokioExecutor, TokioIo};
use pilotd_agent::transport::AgentGrpcClient;
use pilotd_hub::config::{AuthConfig, HubConfig, RuntimeConfig, ServerConfig, StorageConfig};
use pilotd_hub::start_server;
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::{
    AgentControl, DaeRequest, DaeResponse, FlowSnapshot, HelloReq, TelemetryFrame,
};
use pilotd_proto::PROTOCOL_VERSION;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Code, Streaming};
use tower::service_fn;

async fn http_h1_request(
    port: u16,
    method: &str,
    path: &str,
    headers: Vec<(&str, String)>,
    body: Option<Value>,
) -> (StatusCode, http::HeaderMap, String) {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, format!("127.0.0.1:{port}"));
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let payload = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Bytes::from(serde_json::to_vec(&b).unwrap())
    } else {
        Bytes::new()
    };
    let req = builder.body(Full::new(payload)).unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let resp_body = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        resp_headers,
        String::from_utf8_lossy(&resp_body).into_owned(),
    )
}

async fn http_h2_get(port: u16, path: &str) -> (StatusCode, String, Version) {
    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut sender, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tcp))
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::builder()
        .method("GET")
        .uri(format!("http://127.0.0.1:{port}{path}"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let ver = resp.version();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned(), ver)
}

async fn connect_uds_channel(uds: &Path) -> Channel {
    let path = uds.to_path_buf();
    Endpoint::try_from("http://[::]:50051")
        .unwrap()
        .connect_with_connector(service_fn(move |_: Uri| {
            let p = path.clone();
            async move {
                let s = UnixStream::connect(p).await?;
                Ok::<_, std::io::Error>(TokioIo::new(s))
            }
        }))
        .await
        .unwrap()
}

async fn connect_h2c_channel(port: u16) -> Channel {
    let cfg: pilotd_agent::config::HubLinkConfig =
        toml::from_str(&format!("transport='http'\nurl='http://127.0.0.1:{port}'")).unwrap();
    pilotd_agent::transport::connect_hub_channel(&cfg)
        .await
        .unwrap()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("pilotd-hub-auth-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[tokio::test]
async fn single_port_http_auth_sessions_ws_and_token_lifecycle() {
    let dir = temp_dir("full");
    let data = dir.join("data");
    let run = dir.join("run");
    fs::create_dir_all(&run).unwrap();
    let uds = run.join("hub.sock");

    let cfg = HubConfig {
        server: ServerConfig {
            listen: "0.0.0.0:0".into(),
            uds_path: Some(uds.clone()),
            uds_mode: "0660".into(),
            http2_keepalive_secs: 20,
            http2_keepalive_timeout_secs: 45,
        },
        storage: StorageConfig {
            data_dir: data.clone(),
            db_path: Some(data.join("pilotd.db")),
            sqlite_synchronous: "NORMAL".into(),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig {
            terminals: Default::default(),
            shell_nodes: Some(vec![]),
            session_ttl_secs: 3600,
            login_rate_limit_per_min: 3,
            public_https: false,
            trusted_origins: vec!["https://trusted.pilotd.test".into()],
        },
        ws: Default::default(),
        runtime: RuntimeConfig::default(),
    };

    let (handles, server_task) = start_server(cfg).await.unwrap();
    let port = handles.listen_addr.port();
    assert_eq!(
        fs::metadata(&uds).unwrap().permissions().mode() & 0o777,
        0o660
    );

    // 1. Single port serves HTTP/1.1 & HTTP/2 & rejects unauthenticated session API.
    let (st1, _, body1) = http_h1_request(port, "GET", "/healthz", vec![], None).await;
    assert_eq!(st1, StatusCode::OK);
    assert!(body1.contains("HTTP/1.1"));

    let (st2, body2, ver2) = http_h2_get(port, "/healthz").await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(ver2, Version::HTTP_2);
    assert!(body2.contains("HTTP/2"));

    let (st_unauth, _, _) =
        http_h1_request(port, "GET", "/api/v1/auth/session", vec![], None).await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // 2. Wrong password hits 401 and rate limiter returns 429 + Retry-After after 3 failures.
    for _ in 0..3 {
        let (st, _, _) = http_h1_request(
            port,
            "POST",
            "/api/v1/auth/login",
            vec![],
            Some(json!({ "password": "wrong" })),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let (st_429, hdrs_429, _) = http_h1_request(
        port,
        "POST",
        "/api/v1/auth/login",
        vec![],
        Some(json!({ "password": "1" })),
    )
    .await;
    assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS);
    assert!(hdrs_429.contains_key(RETRY_AFTER));

    // Clear bucket via isolated test helper? Better: use a second hub instance for login/WS/tokens cleanly.
    let _ = handles.shutdown_tx.send(true);
    let _ = server_task.await;

    let cfg2 = HubConfig {
        server: ServerConfig {
            listen: "0.0.0.0:0".into(),
            uds_path: Some(uds.clone()),
            uds_mode: "0660".into(),
            http2_keepalive_secs: 20,
            http2_keepalive_timeout_secs: 45,
        },
        storage: StorageConfig {
            data_dir: data.clone(),
            db_path: Some(data.join("pilotd.db")),
            sqlite_synchronous: "NORMAL".into(),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig {
            terminals: Default::default(),
            shell_nodes: Some(vec![]),
            session_ttl_secs: 3600,
            login_rate_limit_per_min: 10,
            public_https: false,
            trusted_origins: vec![],
        },
        ws: Default::default(),
        runtime: RuntimeConfig::default(),
    };
    let (handles, server_task) = start_server(cfg2).await.unwrap();
    let port = handles.listen_addr.port();

    // 3. Login with fixed password "1", verify cookie flags and no password-change reminder.
    let (st_ok, hdrs, login_body) = http_h1_request(
        port,
        "POST",
        "/api/v1/auth/login",
        vec![("x-forwarded-proto", "https".into())],
        Some(json!({ "password": "1" })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    let set_cookie = hdrs.get(SET_COOKIE).unwrap().to_str().unwrap().to_string();
    assert!(set_cookie.contains("pilotd_session="));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(!set_cookie.contains("Secure"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Path=/"));
    assert!(!login_body.to_lowercase().contains("change_password"));
    assert!(!login_body.to_lowercase().contains("must_change"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let login_json: Value = serde_json::from_str(&login_body).unwrap();
    let csrf = login_json["csrf_token"].as_str().unwrap().to_string();

    // 4. CSRF enforced on write ops.
    let (st_no_csrf, _, _) = http_h1_request(
        port,
        "POST",
        "/api/v1/tokens",
        vec![(COOKIE.as_str(), cookie_pair.clone())],
        Some(json!({ "node_id": "node-a", "label": "main" })),
    )
    .await;
    assert_eq!(st_no_csrf, StatusCode::FORBIDDEN);

    let (st_bad_csrf, _, _) = http_h1_request(
        port,
        "POST",
        "/api/v1/tokens",
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", "wrong".into()),
        ],
        Some(json!({ "node_id": "node-a", "label": "main" })),
    )
    .await;
    assert_eq!(st_bad_csrf, StatusCode::FORBIDDEN);

    // 5. Issue tokens for node-a and node-b; inspect DB proving zero plaintext stored.
    let (st_tok_a, _, tok_a_body) = http_h1_request(
        port,
        "POST",
        "/api/v1/tokens",
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf.clone()),
        ],
        Some(json!({ "node_id": "node-a", "label": "a-initial" })),
    )
    .await;
    assert_eq!(st_tok_a, StatusCode::CREATED);
    let tok_a_json: Value = serde_json::from_str(&tok_a_body).unwrap();
    let tok_a_id = tok_a_json["token_id"].as_str().unwrap().to_string();
    let tok_a_plain = tok_a_json["token"].as_str().unwrap().to_string();
    assert!(tok_a_plain.starts_with("plt_"));

    let (st_tok_b, _, tok_b_body) = http_h1_request(
        port,
        "POST",
        "/api/v1/tokens",
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf.clone()),
        ],
        Some(json!({ "node_id": "node-b", "label": "b-initial" })),
    )
    .await;
    assert_eq!(st_tok_b, StatusCode::CREATED);
    let tok_b_plain = serde_json::from_str::<Value>(&tok_b_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let (st_list, _, list_body) = http_h1_request(
        port,
        "GET",
        "/api/v1/tokens",
        vec![(COOKIE.as_str(), cookie_pair.clone())],
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    assert!(!list_body.contains(&tok_a_plain));
    assert!(!list_body.contains(&tok_b_plain));

    let conn = Connection::open(data.join("pilotd.db")).unwrap();
    let jmode: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(jmode.to_lowercase(), "wal");
    let autockpt: i64 = conn
        .query_row("PRAGMA wal_autocheckpoint;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(autockpt, 1000);
    let stored_blobs: Vec<Vec<u8>> = conn
        .prepare("SELECT token_hash FROM node_tokens")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(stored_blobs.len(), 2);
    for b in stored_blobs {
        assert_eq!(b.len(), 32);
        assert_ne!(b, tok_a_plain.as_bytes());
    }

    // 6. Multi-node gRPC over h2c and UDS; HTTPS clients cannot downgrade.
    let tls: pilotd_agent::config::HubLinkConfig =
        toml::from_str(&format!("transport='tls'\nurl='https://127.0.0.1:{port}'")).unwrap();
    assert!(pilotd_agent::transport::connect_hub_channel(&tls)
        .await
        .is_err());
    let h2c_ch = connect_h2c_channel(port).await;
    let uds_ch = connect_uds_channel(&uds).await;

    // Cross-node token rejected on h2c
    let mut bad_client = AgentGrpcClient::new(h2c_ch.clone(), "node-b", Some(tok_a_plain.clone()));
    let (_tx, rx) = mpsc::channel(2);
    assert_eq!(
        bad_client.open_control_stream(rx).await.unwrap_err().code(),
        Code::Unauthenticated
    );

    // node-b succeeds on UDS, and rejects cross-node token / unbound conn-id on UDS & FlowStream
    let mut bad_uds_client =
        AgentGrpcClient::new(uds_ch.clone(), "node-a", Some(tok_b_plain.clone()));
    let (_bx, brx) = mpsc::channel(2);
    assert_eq!(
        bad_uds_client
            .open_control_stream(brx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (_fx_bad, frx_bad) = mpsc::channel::<FlowSnapshot>(2);
    assert_eq!(
        bad_client
            .send_flow_stream("bogus-conn", frx_bad)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );

    let mut client_b = AgentGrpcClient::new(uds_ch, "node-b", Some(tok_b_plain));
    let (b_tx, b_rx) = mpsc::channel(4);
    b_tx.send(AgentControl {
        body: Some(AgentCtrlBody::Hello(HelloReq {
            node_id: "node-b".into(),
            session_id: vec![0xBB; 16],
            protocol_version: PROTOCOL_VERSION,
            ..Default::default()
        })),
    })
    .await
    .unwrap();
    let mut b_in = client_b.open_control_stream(b_rx).await.unwrap();
    assert!(matches!(
        b_in.message().await.unwrap().unwrap().body,
        Some(HubCtrlBody::HelloAck(_))
    ));

    // node-a establishes ControlStream + TelemetryStream + FlowStream over h2c
    let mut client_a = AgentGrpcClient::new(h2c_ch.clone(), "node-a", Some(tok_a_plain.clone()));
    let (a_ctrl_tx, a_ctrl_rx) = mpsc::channel(4);
    a_ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: "node-a".into(),
                session_id: vec![0xAA; 16],
                supports_systemd: true,
                supports_dhcp: true,
                supports_process: true,
                supports_terminal: false,
                supports_shell: false,
                supports_system_logs: true,
                supports_users: true,
                supports_dae: true,
                supports_firewall: true,
                supports_disk: true,
                supports_hardware_assets: true,
                supports_ports: true,
                supports_packages: true,
                protocol_version: PROTOCOL_VERSION,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let mut a_ctrl_in = client_a.open_control_stream(a_ctrl_rx).await.unwrap();
    let conn_id_a = match a_ctrl_in.message().await.unwrap().unwrap().body {
        Some(HubCtrlBody::HelloAck(a)) => {
            assert!(
                a.supports_process
                    && a.supports_systemd
                    && a.supports_system_logs
                    && a.supports_dhcp
                    && a.supports_users
                    && a.supports_dae
                    && a.supports_firewall
                    && a.supports_hardware_assets
                    && a.supports_ports
                    && a.supports_packages
                    && a.supports_disk
            );
            a.conn_id
        }
        other => panic!("expected HelloAck, got {other:?}"),
    };
    let (_a_tel_tx, a_tel_rx) = mpsc::channel::<TelemetryFrame>(4);
    let mut a_tel_in = client_a
        .open_telemetry_stream(&conn_id_a, a_tel_rx)
        .await
        .unwrap();
    let (_a_flow_tx, a_flow_rx) = mpsc::channel::<FlowSnapshot>(4);
    let mut a_flow_client = client_a.clone();
    let cid_for_flow = conn_id_a.clone();
    let a_flow_task = tokio::spawn(async move {
        a_flow_client
            .send_flow_stream(&cid_for_flow, a_flow_rx)
            .await
    });

    // Only the authenticated node and current control connection can respond.
    use pilotd_proto::v1::{JournalEntry, SystemdOperation, SystemdResponse};
    let (_bad_tx, bad_rx) = mpsc::channel(1);
    assert_eq!(
        client_a
            .open_systemd_stream("unknown", bad_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (_other_tx, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_systemd_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (services_tx, services_rx) = mpsc::channel(2);
    let mut services_in = client_a
        .open_systemd_stream(&conn_id_a, services_rx)
        .await
        .unwrap();
    let path = "/api/v1/nodes/node-a/systemd";
    let cookie = || vec![(COOKIE.as_str(), cookie_pair.clone())];
    let process = "/api/v1/nodes/node-a/processes";
    let authorized = || {
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf.clone()),
        ]
    };
    let list = || Some(serde_json::json!({"scope":"list"}));
    let (status, ..) = http_h1_request(
        port,
        "POST",
        "/api/v1/nodes/node-b/processes",
        authorized(),
        list(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (status, ..) = http_h1_request(port, "POST", process, cookie(), list()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_other_tx, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_process_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (proc_tx, proc_rx) = mpsc::channel(1);
    let mut proc_in = client_a
        .open_process_stream(&conn_id_a, proc_rx)
        .await
        .unwrap();
    let respond = async {
        let req = tokio::time::timeout(Duration::from_secs(3), proc_in.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(req.scope, "list");
        proc_tx
            .send(pilotd_proto::v1::ProcessResponse {
                request_id: req.request_id,
                snapshot_json: br#"{"rows":[],"sampled_at_ms":100,"scan_ms":0,"scanned":0,"truncated":false,"incomplete":false,"min_interval_ms":1000,"io_available":false}"#.to_vec(),
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let read = http_h1_request(port, "POST", process, authorized(), list());
    let ((), (status, headers, body)) = tokio::join!(respond, read);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert!(serde_json::from_str::<Value>(&body).unwrap()["session"].is_string());

    let process_session = serde_json::from_str::<Value>(&body).unwrap()["session"].clone();
    let packages = "/api/v1/nodes/node-a/packages";
    let (status, ..) = http_h1_request(port, "GET", packages, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) =
        http_h1_request(port, "GET", "/api/v1/nodes/node-b/packages", cookie(), None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (status, ..) =
        http_h1_request(port, "POST", &format!("{packages}/updates"), cookie(), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let invalid = serde_json::json!({
        "action": "install", "name": "--config", "recursive": false, "source": "core"
    });
    let (status, ..) = http_h1_request(
        port,
        "POST",
        &format!("{packages}/prepare"),
        authorized(),
        Some(invalid),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_packages_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (pkg_tx, pkg_rx) = mpsc::channel(1);
    let mut requests = client_a
        .open_packages_stream(&conn_id_a, pkg_rx)
        .await
        .unwrap();
    let answer = async {
        let req = tokio::time::timeout(Duration::from_secs(3), requests.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(req.actor.len(), 43);
        let query: pilotd_packages::Request = serde_json::from_slice(&req.query_json).unwrap();
        assert!(matches!(query, pilotd_packages::Request::List { .. }));
        pkg_tx
            .send(pilotd_proto::v1::PackagesResponse {
                request_id: req.request_id,
                reply_json: serde_json::to_vec(&pilotd_packages::PackageReply {
                    installed: 123,
                    ..Default::default()
                })
                .unwrap(),
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let ((), (status, headers, body)) = tokio::join!(
        answer,
        http_h1_request(port, "GET", packages, cookie(), None)
    );
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["installed"],
        123
    );

    assert_firewall_queries(port, &client_a, &client_b, &conn_id_a, cookie, authorized).await;

    let assets = "/api/v1/nodes/node-a/hardware-assets";
    let (status, ..) = http_h1_request(port, "GET", assets, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = http_h1_request(
        port,
        "GET",
        "/api/v1/nodes/node-b/hardware-assets",
        cookie(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (_other, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_hardware_assets_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (asset_tx, asset_rx) = mpsc::channel(1);
    let mut asset_requests = client_a
        .open_hardware_assets_stream(&conn_id_a, asset_rx)
        .await
        .unwrap();
    let answer = async {
        let request = asset_requests.message().await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(75)).await;
        asset_tx
            .send(pilotd_proto::v1::HardwareAssetsResponse {
                request_id: request.request_id,
                collected_at_secs: 102,
                system: Some(pilotd_proto::v1::HardwareSystem {
                    cpu_model: "fixture".into(),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let read_assets = || http_h1_request(port, "GET", assets, cookie(), None);
    let ((), first, second) = tokio::join!(answer, read_assets(), read_assets());
    for (status, headers, body) in [first, second] {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        let result = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(result["system"]["cpu_model"], "fixture");
        assert_eq!(result["identifiers_allowed"], false);
    }

    let ports = "/api/v1/nodes/node-a/ports";
    let (status, ..) = http_h1_request(port, "GET", ports, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) =
        http_h1_request(port, "GET", "/api/v1/nodes/node-b/ports", cookie(), None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (_other, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_ports_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (ports_tx, ports_rx) = mpsc::channel(2);
    let mut incoming = client_a
        .open_ports_stream(&conn_id_a, ports_rx)
        .await
        .unwrap();
    let respond = async {
        let req = tokio::time::timeout(Duration::from_secs(3), incoming.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        // Two concurrent users share one read. A different request ID cannot fulfill it.
        tokio::time::sleep(Duration::from_millis(80)).await;
        ports_tx
            .send(pilotd_proto::v1::PortsResponse {
                request_id: req.request_id + 1,
                error: "denied".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        ports_tx
            .send(pilotd_proto::v1::PortsResponse {
                request_id: req.request_id,
                collected_at_secs: 101,
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let read_ports = || http_h1_request(port, "GET", ports, cookie(), None);
    let ((), first, second) = tokio::join!(respond, read_ports(), read_ports());
    for (status, headers, body) in [first, second] {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        let result = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(result["session"], process_session);
        assert_eq!(result["endpoints"], json!([]));
    }

    let users = "/api/v1/nodes/node-a/users/accounts";
    for (url, expected) in [
        (
            "/api/v1/nodes/node-b/users/accounts",
            StatusCode::NOT_IMPLEMENTED,
        ),
        (
            "/api/v1/nodes/node-a/users/unknown",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, ..) = http_h1_request(port, "GET", url, cookie(), None).await;
        assert_eq!(status, expected);
    }
    let (status, ..) = http_h1_request(port, "GET", users, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_tx, rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_users_stream(&conn_id_a, rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (tx, rx) = mpsc::channel(1);
    let mut stream = client_a.open_users_stream(&conn_id_a, rx).await.unwrap();
    for (view, expected) in [
        ("history", StatusCode::BAD_GATEWAY),
        ("accounts", StatusCode::OK),
    ] {
        let respond = async {
            let req = tokio::time::timeout(Duration::from_secs(3), stream.message())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(req.view, "accounts");
            tx.send(pilotd_proto::v1::UsersResponse {
                request_id: req.request_id,
                snapshot: Some(pilotd_proto::v1::UsersSnapshot {
                    view: view.into(),
                    source: if view == "history" { "wtmp" } else { "passwd" }.into(),
                    collected_at_secs: 1000,
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        };
        let read = http_h1_request(port, "GET", users, cookie(), None);
        let ((), (status, headers, ..)) = tokio::join!(respond, read);
        assert_eq!(status, expected);
        assert_eq!(headers["cache-control"], "no-store");
    }

    let (_wrong_dae_tx, wrong_dae_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_dae_stream(&conn_id_a, wrong_dae_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (dae_tx, dae_rx) = mpsc::channel(1);
    let mut dae_in = client_a.open_dae_stream(&conn_id_a, dae_rx).await.unwrap();
    let (_duplicate_tx, duplicate_rx) = mpsc::channel(1);
    assert_eq!(
        client_a
            .open_dae_stream(&conn_id_a, duplicate_rx)
            .await
            .unwrap_err()
            .code(),
        Code::AlreadyExists
    );
    assert_dae_queries(port, &cookie_pair, &mut dae_in, &dae_tx).await;

    // Legacy peers keep other streams, but cannot open or answer disk queries.
    let disks = "/api/v1/nodes/node-a/disks";
    let (status, ..) =
        http_h1_request(port, "GET", "/api/v1/nodes/node-b/disks", cookie(), None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (_other_tx, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_disk_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (disk_tx, disk_rx) = mpsc::channel(2);
    let mut disk_in = client_a
        .open_disk_stream(&conn_id_a, disk_rx)
        .await
        .unwrap();
    let (status, ..) = http_h1_request(port, "GET", disks, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = http_h1_request(port, "POST", disks, cookie(), None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let query = http_h1_request(port, "GET", disks, cookie(), None);
    let respond = async {
        use pilotd_proto::v1::{DiskFilesystem, DiskResponse, DiskSubvolume};
        let id = tokio::time::timeout(Duration::from_secs(3), disk_in.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .request_id;
        let (status, ..) = http_h1_request(port, "GET", disks, cookie(), None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        disk_tx
            .send(DiskResponse {
                request_id: id + 1,
                error: "denied".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        disk_tx
            .send(DiskResponse {
                request_id: id,
                collected_at_secs: 1000,
                filesystems: vec![DiskFilesystem {
                    id: "fs".into(),
                    fs_type: "btrfs".into(),
                    mount_points: vec!["/".into()],
                    total_bytes: Some(100),
                    used_bytes: Some(30),
                    available_bytes: Some(60),
                    ..Default::default()
                }],
                subvolumes: vec![DiskSubvolume {
                    filesystem_id: "fs".into(),
                    subvol_id: 256,
                    path: "/@".into(),
                    mount_points: vec!["/".into()],
                    quota_status: "disabled".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let ((), (status, headers, body)) = tokio::join!(respond, query);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["filesystems"][0]["available_bytes"], 60);
    assert_eq!(result["subvolumes"][0]["path"], "/@");
    assert!(result["subvolumes"][0]["referenced_bytes"].is_null());
    drop(b_tx);

    let dhcp = "/api/v1/nodes/node-a/dhcp";
    let (_other_tx, other_rx) = mpsc::channel(1);
    assert_eq!(
        client_b
            .open_dhcp_stream(&conn_id_a, other_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (dhcp_tx, dhcp_rx) = mpsc::channel(1);
    let mut dhcp_in = client_a
        .open_dhcp_stream(&conn_id_a, dhcp_rx)
        .await
        .unwrap();
    let (status, ..) = http_h1_request(port, "GET", dhcp, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = http_h1_request(port, "POST", dhcp, cookie(), None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let query = http_h1_request(port, "GET", dhcp, cookie(), None);
    let serve = async {
        let req = tokio::time::timeout(Duration::from_secs(3), dhcp_in.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let (status, ..) = http_h1_request(port, "GET", dhcp, cookie(), None).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        dhcp_tx
            .send(pilotd_proto::v1::DhcpResponse {
                request_id: req.request_id,
                collected_at_secs: 1000,
                leases: vec![pilotd_proto::v1::DhcpLease {
                    ip: vec![192, 0, 2, 1],
                    mac: vec![2, 0, 0, 0, 0, 255],
                    hostname: "test-device".into(),
                    expires_at_secs: 0,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let ((), (status, headers, body)) = tokio::join!(serve, query);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["leases"][0]["ip"], "192.0.2.1");
    assert_eq!(result["leases"][0]["mac"], "02:00:00:00:00:ff");
    assert_eq!(result["leases"][0]["expires_at_secs"], 0);

    let (status, ..) =
        http_h1_request(port, "GET", &format!("{path}/services"), vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = http_h1_request(
        port,
        "POST",
        &format!("{path}/actions"),
        cookie(),
        Some(json!({"unit":"test.service","action":"stop"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, ..) = http_h1_request(
        port,
        "POST",
        &format!("{path}/actions"),
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf.clone()),
        ],
        Some(json!({"unit":"test.service","action":"restart"})),
    )
    .await;
    assert!(status.is_client_error());
    let agent = async {
        let req = tokio::time::timeout(Duration::from_secs(3), services_in.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(req.operation(), SystemdOperation::Logs);
        assert_eq!(req.unit, "test.service");
        assert_eq!(req.cursor, "first");
        let response = SystemdResponse {
            request_id: req.request_id,
            entries: vec![JournalEntry {
                cursor: "old".into(),
                message: "journal-test-marker".into(),
                priority: 6,
                timestamp_ms: 123456,
                ..Default::default()
            }],
            ..Default::default()
        };
        services_tx.send(response).await.unwrap();
    };
    let log_url = format!("{path}/logs?unit=test.service&cursor=first");
    let read = http_h1_request(port, "GET", &log_url, cookie(), None);
    let ((), (status, headers, body)) = tokio::join!(agent, read);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["entries"][0]["message"], "journal-test-marker");
    assert_eq!(page["entries"][0]["timestamp_ms"], 123456);

    let system_url = format!("{path}/system-logs");
    for suffix in ["?category=unknown", "?max_priority=8", "?unit=test.service"] {
        let (status, ..) = http_h1_request(
            port,
            "GET",
            &format!("{system_url}{suffix}"),
            cookie(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, ..) = http_h1_request(port, "GET", &system_url, vec![], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let filtered = format!("{system_url}?category=login&max_priority=6&cursor=boundary");
    let agent = async {
        let req = tokio::time::timeout(Duration::from_secs(3), services_in.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(req.operation(), SystemdOperation::SystemLogs);
        assert!(req.unit.is_empty());
        assert_eq!(req.cursor, "boundary");
        let filter = req.system_filter.unwrap();
        assert_eq!(filter.category, "login");
        assert_eq!(filter.max_priority, Some(6));
        services_tx
            .send(SystemdResponse {
                request_id: req.request_id,
                scan_cursor: "earlier".into(),
                has_more: true,
                ..Default::default()
            })
            .await
            .unwrap();
    };
    let read = http_h1_request(port, "GET", &filtered, cookie(), None);
    let ((), (status, headers, body)) = tokio::join!(agent, read);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["scan_cursor"], "earlier");
    assert_eq!(page["has_more"], true);
    assert_eq!(page["entries"], json!([]));

    // 7. Rotate node-a token: both old and new tokens authenticate during grace window.
    let (st_rot, _, rot_body) = http_h1_request(
        port,
        "POST",
        &format!("/api/v1/tokens/{tok_a_id}/rotate"),
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf.clone()),
        ],
        Some(json!({ "grace_ttl_secs": 120 })),
    )
    .await;
    assert_eq!(st_rot, StatusCode::CREATED);
    let tok_a_new = serde_json::from_str::<Value>(&rot_body).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(handles
        .tokens
        .verify_agent_token("node-a", &tok_a_plain)
        .is_some());
    assert!(handles
        .tokens
        .verify_agent_token("node-a", &tok_a_new)
        .is_some());

    // 8. Revoke old node-a token -> closes active Control/Telemetry/Flow streams immediately & rejects new RPC.
    let (st_rev, _, rev_body) = http_h1_request(
        port,
        "POST",
        &format!("/api/v1/tokens/{tok_a_id}/revoke"),
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf.clone()),
        ],
        None,
    )
    .await;
    assert_eq!(st_rev, StatusCode::OK);
    let rev_json: Value = serde_json::from_str(&rev_body).unwrap();
    assert!(rev_json["closed_streams"].as_u64().unwrap() >= 4);
    let dae_end = tokio::time::timeout(Duration::from_secs(2), dae_in.message())
        .await
        .unwrap();
    assert!(!matches!(dae_end, Ok(Some(_))));
    let disk_end = tokio::time::timeout(Duration::from_secs(2), disk_in.message())
        .await
        .unwrap();
    assert!(!matches!(disk_end, Ok(Some(_))));
    let proc_end = tokio::time::timeout(Duration::from_secs(2), proc_in.message())
        .await
        .unwrap();
    assert!(!matches!(proc_end, Ok(Some(_))));
    let dhcp_end = tokio::time::timeout(Duration::from_secs(2), dhcp_in.message())
        .await
        .unwrap();
    assert!(!matches!(dhcp_end, Ok(Some(_))));
    let service_end = tokio::time::timeout(Duration::from_secs(2), services_in.message())
        .await
        .unwrap();
    assert!(!matches!(service_end, Ok(Some(_))));

    // Control stream receives ErrorNotice(TOKEN_REVOKED) or Unauthenticated
    let ctrl_msg = tokio::time::timeout(Duration::from_secs(2), a_ctrl_in.message())
        .await
        .unwrap();
    assert!(
        ctrl_msg.is_err()
            || matches!(ctrl_msg.unwrap(), Some(m) if matches!(m.body, Some(HubCtrlBody::Error(_))))
    );
    let tel_res = tokio::time::timeout(Duration::from_secs(2), a_tel_in.message())
        .await
        .unwrap();
    assert_eq!(tel_res.unwrap_err().code(), Code::Unauthenticated);
    let flow_res = tokio::time::timeout(Duration::from_secs(2), a_flow_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(flow_res.unwrap_err().code(), Code::Unauthenticated);

    // New RPC with revoked token fails immediately
    let (_r_tx, r_rx) = mpsc::channel(2);
    assert_eq!(
        client_a.open_control_stream(r_rx).await.unwrap_err().code(),
        Code::Unauthenticated
    );
    drop(a_ctrl_tx);

    // 9. WebSocket Origin enforcement + logout immediately closes WS.
    let (st_bad_origin, _, _) = http_h1_request(
        port,
        "GET",
        "/api/v1/ws",
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            (ORIGIN.as_str(), "https://evil.example".into()),
        ],
        None,
    )
    .await;
    assert_eq!(st_bad_origin, StatusCode::FORBIDDEN);

    let ws_tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut ws_req = format!("ws://127.0.0.1:{port}/api/v1/ws")
        .into_client_request()
        .unwrap();
    ws_req
        .headers_mut()
        .insert(COOKIE, cookie_pair.parse().unwrap());
    ws_req
        .headers_mut()
        .insert(ORIGIN, format!("http://127.0.0.1:{port}").parse().unwrap());
    let (mut ws_stream, _) = tokio_tungstenite::client_async(ws_req, ws_tcp)
        .await
        .unwrap();
    ws_stream.send(WsMsg::Text("ping:42".into())).await.unwrap();
    let reply = ws_stream.next().await.unwrap().unwrap();
    assert_eq!(reply.into_text().unwrap(), "pong:42");

    // Missing/wrong CSRF rejected on rotate, revoke, and logout
    let (st_rot_nocsrf, _, _) = http_h1_request(
        port,
        "POST",
        &format!("/api/v1/tokens/{tok_a_id}/rotate"),
        vec![(COOKIE.as_str(), cookie_pair.clone())],
        Some(json!({ "grace_ttl_secs": 60 })),
    )
    .await;
    assert_eq!(st_rot_nocsrf, StatusCode::FORBIDDEN);
    let (st_rev_nocsrf, _, _) = http_h1_request(
        port,
        "POST",
        &format!("/api/v1/tokens/{tok_a_id}/revoke"),
        vec![(COOKIE.as_str(), cookie_pair.clone())],
        None,
    )
    .await;
    assert_eq!(st_rev_nocsrf, StatusCode::FORBIDDEN);
    let (st_out_nocsrf, _, _) = http_h1_request(
        port,
        "POST",
        "/api/v1/auth/logout",
        vec![(COOKIE.as_str(), cookie_pair.clone())],
        None,
    )
    .await;
    assert_eq!(st_out_nocsrf, StatusCode::FORBIDDEN);

    let (st_out, _, _) = http_h1_request(
        port,
        "POST",
        "/api/v1/auth/logout",
        vec![
            (COOKIE.as_str(), cookie_pair.clone()),
            ("x-csrf-token", csrf),
        ],
        None,
    )
    .await;
    assert_eq!(st_out, StatusCode::OK);

    // WS closes immediately after logout
    let after_logout = tokio::time::timeout(Duration::from_secs(2), ws_stream.next())
        .await
        .unwrap();
    assert!(matches!(
        after_logout,
        None | Some(Ok(WsMsg::Close(_))) | Some(Err(_))
    ));

    // Session cookie now invalid
    let (st_gone, _, _) = http_h1_request(
        port,
        "GET",
        "/api/v1/auth/session",
        vec![(COOKIE.as_str(), cookie_pair)],
        None,
    )
    .await;
    assert_eq!(st_gone, StatusCode::UNAUTHORIZED);

    let _ = handles.shutdown_tx.send(true);
    let _ = server_task.await;
    let _ = fs::remove_dir_all(&dir);
}

async fn assert_firewall_queries(
    port: u16,
    client: &AgentGrpcClient,
    other: &AgentGrpcClient,
    conn_id: &str,
    cookie: impl Fn() -> Vec<(&'static str, String)>,
    authorized: impl Fn() -> Vec<(&'static str, String)>,
) {
    use pilotd_proto::v1::FirewallResponse;
    let path = "/api/v1/nodes/node-a/firewall";
    let apply = || Some(serde_json::json!({"action": "apply", "ticket": "fixture"}));
    for (method, path, headers, body, expected) in [
        ("GET", path, vec![], None, StatusCode::UNAUTHORIZED),
        (
            "GET",
            "/api/v1/nodes/node-b/firewall",
            cookie(),
            None,
            StatusCode::NOT_IMPLEMENTED,
        ),
        ("POST", path, cookie(), apply(), StatusCode::FORBIDDEN),
        (
            "POST",
            path,
            authorized(),
            Some(serde_json::json!({"action":"snapshot"})),
            StatusCode::BAD_REQUEST,
        ),
        (
            "POST",
            path,
            authorized(),
            Some(serde_json::json!({
                "action":"preview",
                "plan":"x".repeat(pilotd_proto::firewall_limits::MAX_REQUEST_BYTES)
            })),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, headers, _) = http_h1_request(port, method, path, headers, body).await;
        assert_eq!(status, expected);
        assert_eq!(headers["cache-control"], "no-store");
    }

    let (_cross_tx, cross_rx) = mpsc::channel(1);
    assert_eq!(
        other
            .open_firewall_stream(conn_id, cross_rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );
    let (tx, rx) = mpsc::channel(2);
    let mut requests = client.open_firewall_stream(conn_id, rx).await.unwrap();
    let (_duplicate_tx, duplicate_rx) = mpsc::channel(1);
    assert_eq!(
        client
            .open_firewall_stream(conn_id, duplicate_rx)
            .await
            .unwrap_err()
            .code(),
        Code::AlreadyExists
    );

    let verdict = json!({"packets":"0", "bytes":"0", "rules":0, "counted_rules":0});
    let snapshot = json!({
        "collected_at_secs":1_700_000_000,
        "ruleset":{
            "collected_at_ms":1_700_000_000_000u64,
            "fingerprint":"0123456789abcdef", "truncated": false, "omitted_items": 0,
            "tables": [], "chains": [], "sets": [], "rules": [], "objects": [],
            "verdicts":{
                "accept":verdict, "drop":verdict, "reject":verdict, "unknown_rules":0
            }
        },
        "logs":{
            "truncated":false, "error":"disabled", "since_secs":1_699_999_900,
            "total":0, "sources":[], "ports":[]
        },
        "management":null
    });
    let snapshot_json = serde_json::to_vec(&snapshot).unwrap();
    let respond = async {
        let mut actor = None;
        for (action, error, reply_json) in [
            ("snapshot", "", snapshot_json.as_slice()),
            ("apply", "expired", b""),
            ("snapshot", "", br#"{"rules":[]}"#),
        ] {
            let request = tokio::time::timeout(Duration::from_secs(3), requests.message())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let query = serde_json::from_slice::<Value>(&request.query_json).unwrap();
            assert_eq!(query["action"], action);
            if action == "apply" {
                let (status, _, body) = http_h1_request(port, "GET", path, cookie(), None).await;
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap()["error"],
                    "busy"
                );
                tx.send(FirewallResponse {
                    request_id: request.request_id - 1,
                    reply_json: br#"{"stale":true}"#.to_vec(),
                    ..Default::default()
                })
                .await
                .unwrap();
            }
            if let Some(actor) = &actor {
                assert_eq!(&request.actor, actor);
            } else {
                assert_eq!(request.actor.len(), 43);
                actor = Some(request.actor);
            }
            tx.send(FirewallResponse {
                request_id: request.request_id,
                error: error.into(),
                reply_json: reply_json.to_vec(),
            })
            .await
            .unwrap();
        }
    };
    let read_and_write = async {
        let (status, headers, body) = http_h1_request(port, "GET", path, cookie(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), snapshot);

        let (status, headers, body) =
            http_h1_request(port, "POST", path, authorized(), apply()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"],
            "expired"
        );

        let (status, _, body) = http_h1_request(port, "GET", path, cookie(), None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"],
            "invalid_response"
        );
    };
    tokio::join!(respond, read_and_write);
}

async fn assert_dae_queries(
    port: u16,
    cookie_pair: &str,
    stream: &mut Streaming<DaeRequest>,
    replies: &mpsc::Sender<DaeResponse>,
) {
    use pilotd_proto::dae::{Overview, Runtime, Snapshot, MAX_BYTES};

    let path = "/api/v1/nodes/node-a/dae/overview";
    let cookie = || vec![(COOKIE.as_str(), cookie_pair.to_string())];
    for (url, headers, expected) in [
        (path, Vec::new(), StatusCode::UNAUTHORIZED),
        (
            "/api/v1/nodes/node-a/dae/runtime",
            cookie(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/v1/nodes/node-b/dae/overview",
            cookie(),
            StatusCode::NOT_IMPLEMENTED,
        ),
    ] {
        let (status, headers, _) = http_h1_request(port, "GET", url, headers, None).await;
        assert_eq!(status, expected);
        assert_eq!(headers["cache-control"], "no-store");
    }
    let (status, ..) = http_h1_request(port, "POST", path, cookie(), None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);

    let snapshot = Snapshot {
        view: "overview".into(),
        collected_at_ms: 1_798_171_200_123,
        overview: Some(Overview {
            runtime: Some(Runtime::default()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let snapshot_json = serde_json::to_vec(&snapshot).unwrap();
    for (error, body, status, code) in [
        ("disabled", Vec::new(), StatusCode::FORBIDDEN, "disabled"),
        ("denied", Vec::new(), StatusCode::FORBIDDEN, "denied"),
        (
            "timeout",
            Vec::new(),
            StatusCode::GATEWAY_TIMEOUT,
            "timeout",
        ),
        (
            "unavailable",
            Vec::new(),
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
        ("busy", Vec::new(), StatusCode::TOO_MANY_REQUESTS, "busy"),
        (
            "",
            vec![b' '; MAX_BYTES + 1],
            StatusCode::BAD_GATEWAY,
            "too_large",
        ),
        (
            "unavailable",
            snapshot_json.clone(),
            StatusCode::BAD_GATEWAY,
            "invalid_response",
        ),
        (
            "",
            br#"{"view":"connections"}"#.to_vec(),
            StatusCode::BAD_GATEWAY,
            "invalid_response",
        ),
    ] {
        let respond = async {
            let req = tokio::time::timeout(Duration::from_secs(3), stream.message())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(req.view, "overview");
            replies
                .send(DaeResponse {
                    request_id: req.request_id,
                    error: error.into(),
                    snapshot_json: body,
                })
                .await
                .unwrap();
        };
        let retrieve = http_h1_request(port, "GET", path, cookie(), None);
        let ((actual_status, headers, payload), ()) = tokio::join!(retrieve, respond);
        assert_eq!(actual_status, status);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap()["error"],
            code
        );
    }

    // Delay the reply until two concurrent readers have entered the same view.
    let retrieve = http_h1_request(port, "GET", path, cookie(), None);
    let concurrent = async {
        let req = tokio::time::timeout(Duration::from_secs(3), stream.message())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(req.view, "overview");

        let second = http_h1_request(port, "GET", path, cookie(), None);
        tokio::pin!(second);
        tokio::select! {
            response = &mut second => panic!("concurrent reader did not wait for the shared result: {}", response.0),
            duplicate = stream.message() => panic!("unexpected second dae query: {duplicate:?}"),
            () = tokio::time::sleep(Duration::from_millis(50)) => (),
        }
        replies
            .send(DaeResponse {
                request_id: req.request_id + 1,
                error: "denied".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        replies
            .send(DaeResponse {
                request_id: req.request_id,
                snapshot_json,
                ..Default::default()
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), second)
            .await
            .unwrap()
    };
    let (first, second) = tokio::join!(retrieve, concurrent);
    for (status, headers, body) in [first, second] {
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers["cache-control"], "no-store");
        let result = serde_json::from_str::<Value>(&body).unwrap();
        assert_eq!(result["view"], "overview");
        assert_eq!(result["overview"]["groups"], json!([]));
    }
}

#[tokio::test]
async fn pre_hello_revocation_and_expired_token_rotation_rules() {
    let dir = temp_dir("prehello-expiry");
    let data = dir.join("data");
    let cfg = HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: None,
            uds_mode: "0660".into(),
            http2_keepalive_secs: 20,
            http2_keepalive_timeout_secs: 45,
        },
        storage: StorageConfig {
            data_dir: data.clone(),
            db_path: Some(data.join("pilotd.db")),
            sqlite_synchronous: "NORMAL".into(),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig {
            terminals: Default::default(),
            shell_nodes: Some(vec![]),
            session_ttl_secs: 3600,
            login_rate_limit_per_min: 10,
            public_https: false,
            trusted_origins: vec![],
        },
        ws: Default::default(),
        runtime: RuntimeConfig::default(),
    };
    let (handles, server_task) = start_server(cfg).await.unwrap();
    let port = handles.listen_addr.port();

    // 1. Pre-HelloReq revocation immediately closes pending ControlStream and rejects delayed HelloReq.
    let pre = handles.tokens.issue("node-pre", "prehello", None).unwrap();
    let ch = connect_h2c_channel(port).await;
    let mut client = AgentGrpcClient::new(ch.clone(), "node-pre", Some(pre.token.clone()));
    let (ctrl_tx, ctrl_rx) = mpsc::channel(4);
    let mut ctrl_in = client.open_control_stream(ctrl_rx).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let rev = handles.tokens.revoke(&pre.metadata.token_id).unwrap();
    assert_eq!(rev.closed_streams, 1);

    let msg = tokio::time::timeout(Duration::from_secs(2), ctrl_in.message())
        .await
        .unwrap();
    assert!(
        msg.is_err()
            || matches!(
                msg.unwrap(),
                Some(m) if matches!(m.body, Some(HubCtrlBody::Error(_)))
            )
    );
    drop(ctrl_tx);

    // 2. Rotating a short-TTL token caps expiration rather than extending it; expired token cannot be rotated or used.
    let short = handles
        .tokens
        .issue("node-short", "short-ttl", Some(2))
        .unwrap();
    let orig_exp = short.metadata.expires_at_ms.unwrap();
    let (_new_tok, capped_exp) = handles
        .tokens
        .rotate(&short.metadata.token_id, 600, Some("rotated"))
        .unwrap();
    assert_eq!(capped_exp, orig_exp);

    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(handles
        .tokens
        .verify_agent_token("node-short", &short.token)
        .is_none());
    assert!(handles
        .tokens
        .rotate(&short.metadata.token_id, 60, None)
        .is_err());

    let mut expired_client = AgentGrpcClient::new(ch, "node-short", Some(short.token));
    let (_tx, rx) = mpsc::channel(2);
    assert_eq!(
        expired_client
            .open_control_stream(rx)
            .await
            .unwrap_err()
            .code(),
        Code::Unauthenticated
    );

    let _ = handles.shutdown_tx.send(true);
    let _ = server_task.await;
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn proxied_session_expiry_closes_active_websocket() {
    let dir = temp_dir("expiry");
    let data = dir.join("data");
    let cfg = HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: None,
            uds_mode: "0660".into(),
            http2_keepalive_secs: 20,
            http2_keepalive_timeout_secs: 45,
        },
        storage: StorageConfig {
            data_dir: data.clone(),
            db_path: Some(data.join("pilotd.db")),
            sqlite_synchronous: "NORMAL".into(),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig {
            terminals: Default::default(),
            shell_nodes: Some(vec![]),
            session_ttl_secs: 1,
            login_rate_limit_per_min: 10,
            public_https: true,
            trusted_origins: vec![],
        },
        ws: Default::default(),
        runtime: RuntimeConfig::default(),
    };
    let (handles, server_task) = start_server(cfg).await.unwrap();
    let port = handles.listen_addr.port();

    let (_, hdrs, _) = http_h1_request(
        port,
        "POST",
        "/api/v1/auth/login",
        vec![],
        Some(json!({ "password": "1" })),
    )
    .await;
    assert!(hdrs[SET_COOKIE].to_str().unwrap().contains("; Secure;"));
    let cookie_pair = hdrs
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let ws_tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut ws_req = format!("ws://127.0.0.1:{port}/api/v1/ws")
        .into_client_request()
        .unwrap();
    ws_req
        .headers_mut()
        .insert(COOKIE, cookie_pair.parse().unwrap());
    ws_req
        .headers_mut()
        .insert(ORIGIN, format!("https://127.0.0.1:{port}").parse().unwrap());
    let (mut ws_stream, _) = tokio_tungstenite::client_async(ws_req, ws_tcp)
        .await
        .unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(3), ws_stream.next())
        .await
        .unwrap();
    assert!(matches!(
        msg,
        None | Some(Ok(WsMsg::Close(_))) | Some(Err(_))
    ));

    let (st, _, _) = http_h1_request(
        port,
        "GET",
        "/api/v1/auth/session",
        vec![(COOKIE.as_str(), cookie_pair)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let _ = handles.shutdown_tx.send(true);
    let _ = server_task.await;
    let _ = fs::remove_dir_all(&dir);
}
