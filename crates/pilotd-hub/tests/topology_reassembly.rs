use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use pilotd_hub::config::{AuthConfig, HubConfig, ServerConfig, StorageConfig, WsConfig};
use pilotd_hub::start_server;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    CoverageState, InterfaceInfo, MetricBatch, MetricBatchFrame, NeighborEntry, RouteEntry,
    TelemetryFrame, TopologySnapshot, WireGuardPeer,
};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMsg;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pilotd-i20-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn http_req(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> (u16, Option<String>, String) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let mut b = hyper::Request::builder()
        .method(method)
        .uri(path)
        .header("host", format!("127.0.0.1:{}", addr.port()))
        .header("content-type", "application/json");
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    let resp = sender
        .send_request(
            b.body(Full::new(Bytes::from(body.unwrap_or("").to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let set_cookie = resp
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").to_string());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        set_cookie,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn topology_chunk_reassembly_rest_ws_and_no_secret_fields() {
    let dir = temp_dir("reassembly");

    let cfg = HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: Some(dir.join("hub.sock")),
            uds_mode: "0660".into(),
            http2_keepalive_secs: 30,
            http2_keepalive_timeout_secs: 10,
        },
        storage: StorageConfig {
            data_dir: dir.join("data"),
            db_path: Some(dir.join("data/pilotd.db")),
            sqlite_synchronous: "NORMAL".into(),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig::default(),
        ws: WsConfig::default(),
        runtime: Default::default(),
    };
    let (srv, srv_task) = start_server(cfg).await.unwrap();
    let addr = srv.listen_addr;

    // Login & WS subscribe to node detail view.
    let (login_status, cookie, _) = http_req(
        addr,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(r#"{"password":"1"}"#),
    )
    .await;
    assert_eq!(login_status, 200);
    let cookie = cookie.unwrap();

    // Before any topology arrives, endpoint returns 200 no_data (no console 404).
    let (st0, _, body0) = http_req(
        addr,
        "GET",
        "/api/v1/nodes/node-topo/topology",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(st0, 200);
    let empty_json: serde_json::Value = serde_json::from_str(&body0).unwrap();
    assert_eq!(empty_json["coverage"], "no_data");

    let tcp = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("ws://127.0.0.1:{}/api/v1/ws", addr.port())
        .into_client_request()
        .unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    req.headers_mut().insert(
        "origin",
        format!("http://127.0.0.1:{}", addr.port()).parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::client_async(req, tcp).await.unwrap();
    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "subscribe",
            "node_ids": ["node-topo"],
            "modules": ["net_if"],
            "requests": [],
            "view": "detail"
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let sess = vec![0x77u8; 16];
    let mk_frame = |seq: u64, topo: TopologySnapshot| TelemetryFrame {
        session_id: sess.clone(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: 1_700_000_000_000,
                samples: vec![],
                topologies: vec![topo],
            }),
        })),
    };

    let routes_a: Vec<RouteEntry> = (0..220u32)
        .map(|i| RouteEntry {
            dst_ip: vec![10, 1, 0, i as u8],
            prefix_len: 32,
            gateway_ip: vec![10, 0, 0, 1],
            out_iface: "eth0.100".into(),
            metric: 100 + i,
            table_id: 254,
        })
        .collect();
    let routes_b: Vec<RouteEntry> = (0..200u32)
        .map(|i| RouteEntry {
            dst_ip: vec![10, 2, 0, i as u8],
            prefix_len: 32,
            gateway_ip: vec![10, 0, 0, 1],
            out_iface: "wg0".into(),
            metric: 200 + i,
            table_id: 254,
        })
        .collect();
    let pubkey = vec![0xABu8; 32];

    // Send out-of-order: chunk 2, then chunk 0, then chunk 1.
    let c2 = TopologySnapshot {
        collected_at_ms: 1_700_000_002_000,
        snapshot_seq: 9,
        chunk_index: 2,
        chunk_total: 3,
        coverage: CoverageState::Partial as i32,
        degraded_reason: "wireguard: partial".into(),
        neighbors: vec![NeighborEntry {
            ip: vec![10, 100, 0, 2],
            mac: vec![0x02, 0x11, 0x22, 0x33, 0x44, 0x55],
            iface: "eth0.100".into(),
            state: 0x80,
        }],
        wg_peers: vec![WireGuardPeer {
            iface: "wg0".into(),
            public_key: pubkey.clone(),
            endpoint_ip: vec![198, 51, 100, 7],
            endpoint_port: 51820,
            latest_handshake_sec: 1_700_000_000,
            rx_bytes: 1234,
            tx_bytes: 5678,
        }],
        ..Default::default()
    };
    let c0 = TopologySnapshot {
        collected_at_ms: 1_700_000_000_000,
        snapshot_seq: 9,
        chunk_index: 0,
        chunk_total: 3,
        coverage: CoverageState::Full as i32,
        interfaces: vec![InterfaceInfo {
            name: "eth0.100".into(),
            ifindex: 5,
            operstate: "up".into(),
            mtu: 1500,
            kind: "vlan".into(),
            parent_iface: "eth0".into(),
            vlan_id: 100,
            mac: vec![0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee],
            pppoe_uptime_secs: None,
        }],
        routes: routes_a,
        ..Default::default()
    };
    let c1 = TopologySnapshot {
        collected_at_ms: 1_700_000_001_000,
        snapshot_seq: 9,
        chunk_index: 1,
        chunk_total: 3,
        coverage: CoverageState::Full as i32,
        routes: routes_b,
        ..Default::default()
    };

    for (seq, chunk) in [(1, c2), (2, c0)] {
        let out = srv
            .ingest
            .enqueue_frame("node-topo", mk_frame(seq, chunk))
            .unwrap();
        match out {
            pilotd_hub::ingest::EnqueueOutcome::PendingCommit(rx) => {
                rx.await.unwrap().unwrap();
            }
            pilotd_hub::ingest::EnqueueOutcome::Realtime => panic!("unexpected realtime frame"),
            pilotd_hub::ingest::EnqueueOutcome::AlreadyAcked(_) => {}
        }
        assert!(
            srv.realtime.latest_topology("node-topo").is_none(),
            "incomplete topology must not be exposed before final chunk"
        );
    }

    let out = srv
        .ingest
        .enqueue_frame("node-topo", mk_frame(3, c1))
        .unwrap();
    match out {
        pilotd_hub::ingest::EnqueueOutcome::PendingCommit(rx) => {
            rx.await.unwrap().unwrap();
        }
        pilotd_hub::ingest::EnqueueOutcome::Realtime => panic!("unexpected realtime frame"),
        pilotd_hub::ingest::EnqueueOutcome::AlreadyAcked(_) => {}
    }

    // Verify REST returns reassembled snapshot with zero private/preshared key substrings.
    let (st1, _, body1) = http_req(
        addr,
        "GET",
        "/api/v1/nodes/node-topo/topology",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(st1, 200);
    let lower = body1.to_ascii_lowercase();
    assert!(!lower.contains("private"), "must not expose private key");
    assert!(
        !lower.contains("preshared"),
        "must not expose preshared key"
    );
    let dto: serde_json::Value = serde_json::from_str(&body1).unwrap();
    assert_eq!(dto["snapshot_seq"], 9);
    assert_eq!(dto["coverage"], "partial");
    assert_eq!(dto["routes"].as_array().unwrap().len(), 420);
    assert_eq!(dto["interfaces"][0]["vlan_id"], 100);
    assert_eq!(dto["interfaces"][0]["parent_iface"], "eth0");
    assert_eq!(dto["neighbors"][0]["mac"], "02:11:22:33:44:55");
    assert_eq!(
        dto["wg_peers"][0]["public_key_b64"],
        "q6urq6urq6urq6urq6urq6urq6urq6urq6urq6urq6s="
    );

    // Verify WS pushes topology message.
    let mut got_ws_topo = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    if v["type"] == "topology" {
                        assert_eq!(v["topology"]["routes"].as_array().unwrap().len(), 420);
                        got_ws_topo = true;
                        break;
                    }
                }
            }
            Ok(None) => break,
            _ => {}
        }
    }
    assert!(
        got_ws_topo,
        "expected WS topology message after chunk reassembly"
    );

    // Ensure topology chunks were never persisted as extra SQLite tables.
    let tables: Vec<String> = srv
        .db
        .with_read_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                .unwrap();
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            Ok(rows)
        })
        .unwrap();
    assert!(
        !tables.iter().any(|t| t.contains("topo")),
        "topology must stay in memory, found tables: {tables:?}"
    );

    let _ = ws.close(None).await;
    let _ = srv.shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), srv_task).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn topology_reassembles_only_within_the_current_agent_session() {
    let dir = temp_dir("topology-restart");
    let (hub, task) = start_server(HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            ..ServerConfig::default()
        },
        storage: StorageConfig {
            data_dir: dir.join("data"),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig::default(),
        ws: WsConfig::default(),
        runtime: Default::default(),
    })
    .await
    .unwrap();

    use pilotd_hub::ingest::{EnqueueOutcome, IngestError};

    let frame =
        |session_id: u8, seq, snapshot_seq, chunk_index, chunk_total, route_octet| TelemetryFrame {
            session_id: vec![session_id; 16],
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq,
                batch: Some(MetricBatch {
                    topologies: vec![TopologySnapshot {
                        snapshot_seq,
                        chunk_index,
                        chunk_total,
                        routes: vec![RouteEntry {
                            dst_ip: vec![192, 0, 2, route_octet],
                            prefix_len: 32,
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
            })),
        };

    // A fresh process may restart the snapshot number or reuse the previous
    // process's number. Neither can reuse acknowledged chunks from that process.
    for (node, snapshot_seq) in [("low-sequence", 1), ("same-sequence", 9)] {
        hub.ingest
            .takeover_node(node, "old", &[1; 16])
            .await
            .unwrap();
        let ingest = &hub.ingest;
        let send = |conn: &'static str, frame| async move {
            let EnqueueOutcome::PendingCommit(waiter) =
                ingest.enqueue_frame_for_conn(node, conn, frame).unwrap()
            else {
                panic!("expected pending commit");
            };
            waiter.await.unwrap().unwrap()
        };
        assert_eq!(send("old", frame(1, 1, 9, 0, 2, 10)).await, 1);
        assert!(hub.realtime.latest_topology(node).is_none());

        hub.ingest
            .takeover_node(node, "new", &[2; 16])
            .await
            .unwrap();
        assert!(matches!(
            ingest.enqueue_frame_for_conn(node, "old", frame(1, 2, 9, 1, 2, 11)),
            Err(IngestError::SessionSuperseded)
        ));
        send("new", frame(2, 1, snapshot_seq, 1, 2, 21)).await;
        assert!(hub.realtime.latest_topology(node).is_none());

        // A reconnect of the same process can still complete the partial snapshot.
        assert_eq!(
            hub.ingest
                .takeover_node(node, "retry", &[2; 16])
                .await
                .unwrap(),
            1
        );
        send("retry", frame(2, 2, snapshot_seq, 0, 2, 20)).await;
        let topology = hub.realtime.latest_topology(node).unwrap();
        assert_eq!(topology.snapshot_seq, snapshot_seq);
        assert_eq!(
            topology
                .routes
                .iter()
                .map(|route| route.dst_ip[3])
                .collect::<Vec<_>>(),
            [20, 21]
        );

        // A newer complete snapshot supersedes the older pending one.
        send("retry", frame(2, 3, snapshot_seq + 1, 0, 2, 30)).await;
        send("retry", frame(2, 4, snapshot_seq + 2, 0, 1, 40)).await;
        send("retry", frame(2, 5, snapshot_seq + 1, 1, 2, 31)).await;
        let topology = hub.realtime.latest_topology(node).unwrap();
        assert_eq!(topology.snapshot_seq, snapshot_seq + 2);
        assert_eq!(
            topology
                .routes
                .iter()
                .map(|route| route.dst_ip[3])
                .collect::<Vec<_>>(),
            [40]
        );
    }

    hub.shutdown_tx.send(true).unwrap();
    task.await.unwrap().unwrap();
    drop(hub);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn incomplete_topologies_share_the_budget_and_duplicate_chunks_are_counted_once() {
    let store = pilotd_hub::realtime::RealtimeStore::with_budget(10, 20, 1024);
    let chunk = TopologySnapshot {
        snapshot_seq: 1,
        chunk_total: 2,
        degraded_reason: "x".repeat(600),
        ..Default::default()
    };
    assert!(!store.ingest_topology_chunk("first", chunk.clone()));
    let bytes = store.estimated_memory_bytes();
    assert!(bytes >= 600);
    for node in ["first", "second"] {
        assert!(!store.ingest_topology_chunk(node, chunk.clone()));
        assert_eq!(store.estimated_memory_bytes(), bytes);
    }
    let finish = TopologySnapshot {
        chunk_index: 1,
        degraded_reason: String::new(),
        ..chunk
    };
    assert!(!store.ingest_topology_chunk("second", finish.clone()));
    assert!(store.ingest_topology_chunk("first", finish));
    assert!(store.peak_memory_bytes() <= 1024);
}

#[test]
fn large_chunked_topology_can_replace_its_own_snapshot_under_pressure() {
    let store = pilotd_hub::realtime::RealtimeStore::with_budget(10, 20, 1024);
    let whole = TopologySnapshot {
        snapshot_seq: 1,
        chunk_total: 1,
        degraded_reason: "x".repeat(800),
        ..Default::default()
    };
    assert!(store.ingest_topology_chunk("node", whole));
    for index in 0..2 {
        let chunk = TopologySnapshot {
            snapshot_seq: 2,
            chunk_index: index,
            chunk_total: 2,
            degraded_reason: index.to_string().repeat(400),
            ..Default::default()
        };
        assert_eq!(store.ingest_topology_chunk("node", chunk), index == 1);
    }
    let current = store.latest_topology("node").unwrap();
    assert_eq!(current.snapshot_seq, 2);
    assert_eq!(current.degraded_reason.len(), 802);
    assert!(store.peak_memory_bytes() <= 1024);
}
