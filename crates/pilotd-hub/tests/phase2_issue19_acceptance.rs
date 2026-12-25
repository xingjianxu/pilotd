use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::SinkExt;
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use pilotd_agent::collector::mock_flow::build_mock_flow_snapshot;
use pilotd_agent::config::TransportBufferConfig;
use pilotd_agent::transport::buffer::{BatchAggregator, TelemetryRingBuffer};
use pilotd_agent::transport::{connect_hub_channel, AgentGrpcClient};
use pilotd_hub::config::{AuthConfig, HubConfig, ServerConfig, StorageConfig, WsConfig};
use pilotd_hub::ingest::aggregate::{aggregate_sample, BucketDelta, BucketKey};
use pilotd_hub::start_server;
use pilotd_hub::storage::rollup::{
    query_tier_metrics, run_rollup_once, BUCKET_1H_MS, BUCKET_5M_MS,
};
use pilotd_hub::storage::{HubDb, SessionCommitUpdate};
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, ControlPing, CoverageState, DataQuality, HelloReq, Label, MetricBatch,
    MetricBatchFrame, MetricKind, MetricSample, MetricUnit, RateValue, TelemetryFrame,
};
use pilotd_proto::PROTOCOL_VERSION;
use rcgen::generate_simple_self_signed;
use serde_json::{json, Value as JsonValue};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMsg;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn temp_dir(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("pilotd-i19-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn read_proc_kb(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|line| {
                line.strip_prefix(key)
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|v| v.parse::<u64>().ok())
            })
        })
        .unwrap_or(0)
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = (((samples.len() - 1) as f64) * p).round() as usize;
    samples[idx.min(samples.len() - 1)]
}

fn tls_client(ca_pem: &[u8]) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    for c in rustls_pemfile::certs(&mut &ca_pem[..]).map(|r| r.unwrap()) {
        roots.add(c).unwrap();
    }
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

fn sample_gauge(ts_ms: i64, val: f64) -> MetricSample {
    MetricSample {
        collected_at_ms: ts_ms,
        metric_id: "sys.cpu.utilization".into(),
        unit: MetricUnit::Percent as i32,
        kind: MetricKind::Gauge as i32,
        labels: vec![Label {
            key: "cpu".into(),
            value: "total".into(),
        }],
        covered_duration_ms: Some(1_000),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
        value: Some(Value::GaugeValue(val)),
    }
}

fn sample_counter(ts_ms: i64, delta: u64) -> MetricSample {
    MetricSample {
        collected_at_ms: ts_ms,
        metric_id: "net_if.rx_dropped".into(),
        unit: MetricUnit::Packets as i32,
        kind: MetricKind::CounterDelta as i32,
        labels: vec![Label {
            key: "iface".into(),
            value: "eth0".into(),
        }],
        covered_duration_ms: Some(1_000),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
        value: Some(Value::CounterDelta(delta)),
    }
}

async fn login_cookie(addr: std::net::SocketAddr, ca_pem: &[u8]) -> String {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(Arc::new(tls_client(ca_pem)));
    let tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = hyper::Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("host", format!("127.0.0.1:{}", addr.port()))
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(r#"{"password":"1"}"#)))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let cookie = resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let _ = resp.into_body().collect().await;
    cookie
}

async fn connect_ws(
    addr: std::net::SocketAddr,
    ca_pem: &[u8],
    cookie: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let connector = TlsConnector::from(Arc::new(tls_client(ca_pem)));
    let tls = connector
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let uri = format!("wss://127.0.0.1:{}/api/v1/ws", addr.port());
    let mut req = uri.into_client_request().unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    req.headers_mut().insert(
        "origin",
        format!("https://127.0.0.1:{}", addr.port())
            .parse()
            .unwrap(),
    );
    let (ws, _) = tokio_tungstenite::client_async(req, tls).await.unwrap();
    ws
}

async fn handshake_uds(
    uds: &Path,
    node_id: &str,
    token: &str,
    sess: Vec<u8>,
    local_first: u64,
    local_last: u64,
    last_assigned: u64,
) -> (
    AgentGrpcClient,
    mpsc::Sender<AgentControl>,
    tonic::Streaming<pilotd_proto::v1::HubControl>,
    String,
    u64,
) {
    let cfg = pilotd_agent::config::HubLinkConfig {
        transport: "uds".into(),
        uds_path: Some(uds.to_path_buf()),
        url: None,
        ca_cert: None,
        server_name: None,
        token_file: None,
        http2_keepalive_secs: 20,
        http2_keepalive_timeout_secs: 45,
    };
    let ch = connect_hub_channel(&cfg).await.unwrap();
    let mut client = AgentGrpcClient::new(ch, node_id, Some(token.to_string()));
    let (ctx, crx) = mpsc::channel(32);
    ctx.send(AgentControl {
        body: Some(AgentCtrlBody::Hello(HelloReq {
            node_id: node_id.into(),
            session_id: sess,
            protocol_version: PROTOCOL_VERSION,
            agent_version: "0.1.0".into(),
            capabilities: Vec::new(),
            config_version: 0,
            last_assigned_seq: last_assigned,
            local_first_seq: local_first,
            local_last_seq: local_last,
            max_in_flight_batches: 32,
            max_in_flight_bytes: 1024 * 1024,
            hostname: node_id.into(),
            kernel_release: "test".into(),
            arch: "x86_64".into(),
        })),
    })
    .await
    .unwrap();
    let mut cin = client.open_control_stream(crx).await.unwrap();
    let ack = match cin.message().await.unwrap().unwrap().body.unwrap() {
        HubCtrlBody::HelloAck(a) => a,
        other => panic!("expected HelloAck, got {other:?}"),
    };
    (client, ctx, cin, ack.conn_id, ack.acked_seq)
}

async fn run_matrix_a() -> JsonValue {
    let t0 = Instant::now();
    let dir = temp_dir("matrix-a");
    let cert = generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert_path = dir.join("server.pem");
    let key_path = dir.join("server.key");
    let uds = dir.join("hub.sock");
    std::fs::write(&cert_path, cert.cert.pem()).unwrap();
    std::fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();

    let (hub, hub_task) = start_server(HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: Some(uds.clone()),
            uds_mode: "0660".into(),
            tls_cert: cert_path,
            tls_key: key_path,
            ..ServerConfig::default()
        },
        storage: StorageConfig {
            data_dir: dir.join("hub"),
            commit_interval_ms: 50,
            ..StorageConfig::default()
        },
        auth: AuthConfig::default(),
        ws: WsConfig::default(),
        runtime: Default::default(),
    })
    .await
    .unwrap();

    let tok = hub.tokens.issue("node-a", "matrix-a", None).unwrap().token;
    let sess = vec![0xA1; 16];

    // 1. Local ring overflow & in-flight eviction + progress regression check.
    let buf_cfg = TransportBufferConfig {
        ring_buffer_bytes: 64 * 1024,
        max_buffered_batches: 8,
        max_batch_bytes: 4096,
        max_samples_per_batch: 4,
        ..TransportBufferConfig::default()
    };
    let mut agg = BatchAggregator::new(&buf_cfg);
    let mut ring = TelemetryRingBuffer::from_config(&buf_cfg);
    let base_ts = now_ms() - 30_000;
    let mut evicted_in_flight = false;
    for i in 0..48 {
        let ready = agg.push_collected(
            vec![sample_counter(base_ts + i * 100, 10)],
            vec![],
            tokio::time::Instant::now(),
        );
        for mb in ready {
            if ring.push_batch(mb).evicted_in_flight {
                evicted_in_flight = true;
            }
        }
        if i == 3 {
            let _ = ring.next_batch_frame(&sess, 4, 64 * 1024);
        }
    }
    if let Some(last) = agg.flush_now() {
        if ring.push_batch(last).evicted_in_flight {
            evicted_in_flight = true;
        }
    }
    let stats_overflow = ring.stats();
    assert!(stats_overflow.evicted_batches > 0);
    assert!(evicted_in_flight);
    let _ = ring.next_batch_frame(&sess, 4, 64 * 1024);
    ring.apply_ack(ring.last_assigned_seq());
    let reg = ring.reconcile_on_handshake(0);
    assert!(reg.regression_detected);

    // 2. Connect conn #1, commit seq=1 (delta=100), replay seq=1 (ACK loss), then takeover with conn #2.
    let (mut c1, _c1_tx, mut c1_in, conn1, ack0) =
        handshake_uds(&uds, "node-a", &tok, sess.clone(), 0, 0, 0).await;
    assert_eq!(ack0, 0);
    let (t1_tx, t1_rx) = mpsc::channel(16);
    let mut t1_in = c1.open_telemetry_stream(&conn1, t1_rx).await.unwrap();
    let frame1 = TelemetryFrame {
        session_id: sess.clone(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq: 1,
            batch: Some(MetricBatch {
                created_at_ms: base_ts,
                samples: vec![sample_counter(base_ts, 100)],
                topologies: vec![],
            }),
        })),
    };
    t1_tx.send(frame1.clone()).await.unwrap();
    assert_eq!(t1_in.message().await.unwrap().unwrap().acked_seq, 1);
    // Simulate ACK loss: re-send seq=1 -> must remain acked_seq=1 without double count.
    t1_tx.send(frame1).await.unwrap();
    assert_eq!(t1_in.message().await.unwrap().unwrap().acked_seq, 1);

    // Overlapping takeover: conn #2 supersedes conn #1.
    let (mut c2, _c2_tx, _c2_in, conn2, ack_takeover) =
        handshake_uds(&uds, "node-a", &tok, sess.clone(), 0, 0, 1).await;
    assert_eq!(ack_takeover, 1);
    let superseded = tokio::time::timeout(Duration::from_secs(2), c1_in.message())
        .await
        .unwrap();
    let superseded_ok = superseded.is_err()
        || matches!(
            superseded.unwrap(),
            Some(m) if matches!(m.body, Some(HubCtrlBody::Error(_)))
        );
    assert!(superseded_ok);

    // Declare gap [1, 5] (prefix 1 trimmed -> [2, 5]) and send seq=6 (delta=50).
    let (t2_tx, t2_rx) = mpsc::channel(16);
    let mut t2_in = c2.open_telemetry_stream(&conn2, t2_rx).await.unwrap();
    t2_tx
        .send(TelemetryFrame {
            session_id: sess.clone(),
            body: Some(TelBody::Gap(pilotd_proto::v1::SequenceGap {
                first_seq: 1,
                last_seq: 5,
                reason: "ring_eviction".into(),
            })),
        })
        .await
        .unwrap();
    assert_eq!(t2_in.message().await.unwrap().unwrap().acked_seq, 5);
    t2_tx
        .send(TelemetryFrame {
            session_id: sess.clone(),
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 6,
                batch: Some(MetricBatch {
                    created_at_ms: base_ts + 1_000,
                    samples: vec![sample_counter(base_ts + 1_000, 50)],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    assert_eq!(t2_in.message().await.unwrap().unwrap().acked_seq, 6);

    let rows = hub
        .db
        .query_metrics_10s(
            "node-a",
            "net_if.rx_dropped",
            None,
            base_ts - 10_000,
            base_ts + 20_000,
        )
        .unwrap();
    let total_delta: i64 = rows.iter().map(|r| r.delta_sum).sum();
    assert_eq!(total_delta, 150, "strictly once accumulation: 100 + 50");
    let gaps = hub.db.query_sequence_gaps(Some("node-a")).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!((gaps[0].first_seq, gaps[0].last_seq), (2, 5));

    let health = hub.ingest.health();
    let db_bytes = hub.db.db_size_bytes();
    drop(t2_tx);
    drop(t2_in);
    drop(c2);
    drop(_c2_tx);
    drop(_c2_in);
    drop(t1_tx);
    drop(t1_in);
    drop(c1);
    drop(_c1_tx);
    drop(c1_in);
    let _ = hub.shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), hub_task).await;
    let _ = std::fs::remove_dir_all(&dir);

    json!({
        "passed": true,
        "recovery_ms": t0.elapsed().as_millis() as u64,
        "evicted_batches": stats_overflow.evicted_batches,
        "peak_buffered_bytes": stats_overflow.buffered_bytes,
        "regression_detected": reg.regression_detected,
        "superseded_ok": superseded_ok,
        "gap_range": [gaps[0].first_seq, gaps[0].last_seq],
        "duplicate_frames_skipped": health.duplicate_frames_skipped,
        "counter_delta_sum": total_delta,
        "expected_delta_sum": 150,
        "db_size_bytes": db_bytes
    })
}

fn spawn_hub_bin(bin: &Path, cfg_path: &Path) -> Child {
    Command::new(bin)
        .args(["--config", cfg_path.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn pilotd-hub")
}

async fn run_matrix_b() -> JsonValue {
    let dir = temp_dir("matrix-b");
    let hub_bin = std::env::var("PILOTD_HUB_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let mut p = std::env::current_exe().unwrap();
            p.pop();
            p.pop();
            p.join("pilotd-hub")
        });
    assert!(
        hub_bin.is_file(),
        "missing release hub bin: {}",
        hub_bin.display()
    );

    let cert = generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert_path = dir.join("server.pem");
    let key_path = dir.join("server.key");
    let uds = dir.join("hub.sock");
    let data_dir = dir.join("hub-data");
    let db_path = data_dir.join("pilotd.db");
    let status_file = dir.join("hub-status.json");
    let cfg_path = dir.join("hub.toml");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(&cert_path, cert.cert.pem()).unwrap();
    std::fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();

    // Pick free port via ephemeral bind.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let hub_toml = format!(
        r#"[server]
listen = "127.0.0.1:{port}"
uds_path = "{}"
uds_mode = "0660"
tls_cert = "{}"
tls_key = "{}"

[storage]
data_dir = "{}"
db_path = "{}"
sqlite_synchronous = "NORMAL"
commit_interval_ms = 50

[runtime]
status_file = "{}"
"#,
        uds.display(),
        cert_path.display(),
        key_path.display(),
        data_dir.display(),
        db_path.display(),
        status_file.display()
    );
    std::fs::write(&cfg_path, hub_toml).unwrap();

    // Pre-issue token via HubDb.
    let init_db = HubDb::open(&db_path, "NORMAL").unwrap();
    let tokens = pilotd_hub::auth::TokenStore::new(init_db.clone(), Default::default());
    let tok = tokens.issue("node-b", "matrix-b", None).unwrap().token;
    drop(tokens);
    drop(init_db);

    let mut child = spawn_hub_bin(&hub_bin, &cfg_path);
    for _ in 0..100 {
        if status_file.exists() && uds.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(status_file.exists(), "hub child 1 failed to start");

    let base_ts = (now_ms() / BUCKET_1H_MS) * BUCKET_1H_MS;
    let sess = vec![0xB1; 16];

    // B1: Trigger simulated disk-full error BEFORE commit -> must NOT ACK!
    let fault_db = HubDb::open(&db_path, "NORMAL").unwrap();
    fault_db
        .with_conn(|c| {
            c.execute_batch(
                "CREATE TRIGGER fail_i19 BEFORE INSERT ON metrics_10s
                 BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;",
            )
        })
        .unwrap();

    let (mut c1, _c1_tx, _c1_in, conn1, _) =
        handshake_uds(&uds, "node-b", &tok, sess.clone(), 0, 0, 0).await;
    let (t1_tx, t1_rx) = mpsc::channel(8);
    let mut t1_in = c1.open_telemetry_stream(&conn1, t1_rx).await.unwrap();
    t1_tx
        .send(TelemetryFrame {
            session_id: sess.clone(),
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 1,
                batch: Some(MetricBatch {
                    created_at_ms: base_ts,
                    samples: vec![sample_counter(base_ts, 77)],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    let pre_commit_err = tokio::time::timeout(Duration::from_secs(5), t1_in.message())
        .await
        .expect("B1 pre-commit message timeout")
        .unwrap_err();
    assert_eq!(pre_commit_err.code(), tonic::Code::Unavailable);

    // Clear disk-full fault and commit seq=1..=2.
    fault_db
        .with_conn(|c| c.execute_batch("DROP TRIGGER fail_i19;"))
        .unwrap();
    drop(fault_db);
    let (mut c2, _c2_tx, _c2_in, conn2, ack_after_err) =
        handshake_uds(&uds, "node-b", &tok, sess.clone(), 0, 0, 0).await;
    assert_eq!(ack_after_err, 0);
    let (t2_tx, t2_rx) = mpsc::channel(8);
    let mut t2_in = c2.open_telemetry_stream(&conn2, t2_rx).await.unwrap();
    for seq in 1..=2u64 {
        t2_tx
            .send(TelemetryFrame {
                session_id: sess.clone(),
                body: Some(TelBody::Batch(MetricBatchFrame {
                    seq,
                    batch: Some(MetricBatch {
                        created_at_ms: base_ts,
                        samples: vec![sample_counter(base_ts, 50)],
                        topologies: vec![],
                    }),
                })),
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_secs(5), t2_in.message())
            .await
            .expect("B1 recovery ack timeout")
            .unwrap()
            .unwrap();
        assert_eq!(ack.acked_seq, seq);
    }

    // B2: SIGKILL Hub immediately after commit, restart on same DB -> acked_seq=2 preserved!
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&status_file);
    let _ = std::fs::remove_file(&uds);
    let mut child2 = spawn_hub_bin(&hub_bin, &cfg_path);
    for _ in 0..100 {
        if status_file.exists() && uds.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(status_file.exists(), "hub child 2 failed to start");

    let (mut c3, _c3_tx, _c3_in, conn3, ack_after_kill) =
        handshake_uds(&uds, "node-b", &tok, sess.clone(), 0, 0, 2).await;
    assert_eq!(ack_after_kill, 2);
    // Replay seq=2 -> must not double count.
    let (t3_tx, t3_rx) = mpsc::channel(8);
    let mut t3_in = c3.open_telemetry_stream(&conn3, t3_rx).await.unwrap();
    t3_tx
        .send(TelemetryFrame {
            session_id: sess.clone(),
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 2,
                batch: Some(MetricBatch {
                    created_at_ms: base_ts,
                    samples: vec![sample_counter(base_ts, 50)],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    let ack3 = tokio::time::timeout(Duration::from_secs(5), t3_in.message())
        .await
        .expect("B2 replay ack timeout")
        .unwrap()
        .unwrap();
    assert_eq!(ack3.acked_seq, 2);

    // B3: Agent restart (new session_id) resets acked_seq to 0 and creates distinct session row once committed.
    let sess2 = vec![0xB2; 16];
    let (mut c4, _c4_tx, _c4_in, conn4, ack_new_sess) =
        handshake_uds(&uds, "node-b", &tok, sess2.clone(), 0, 0, 0).await;
    assert_eq!(ack_new_sess, 0);
    let (t4_tx, t4_rx) = mpsc::channel(8);
    let mut t4_in = c4.open_telemetry_stream(&conn4, t4_rx).await.unwrap();
    t4_tx
        .send(TelemetryFrame {
            session_id: sess2,
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 1,
                batch: Some(MetricBatch {
                    created_at_ms: base_ts,
                    samples: vec![sample_gauge(base_ts, 42.0)],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    let ack4 = tokio::time::timeout(Duration::from_secs(5), t4_in.message())
        .await
        .expect("B3 new session ack timeout")
        .unwrap()
        .unwrap();
    assert_eq!(ack4.acked_seq, 1);

    // B4: Cross-bucket late data conservation across 5m and 1h rollups.
    let db_check = HubDb::open(&db_path, "NORMAL").unwrap();
    let total_b: i64 = db_check
        .query_metrics_10s(
            "node-b",
            "net_if.rx_dropped",
            None,
            base_ts - 10_000,
            base_ts + 20_000,
        )
        .unwrap()
        .iter()
        .map(|r| r.delta_sum)
        .sum();
    assert_eq!(total_b, 100);
    let distinct_sessions: i64 = db_check
        .with_read_conn(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM ingest_sessions WHERE node_id = 'node-b'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(distinct_sessions, 2);

    let mut late = BTreeMap::<BucketKey, BucketDelta>::new();
    aggregate_sample(
        &mut late,
        "node-b",
        &MetricSample {
            collected_at_ms: base_ts + BUCKET_5M_MS + 30_000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![Label {
                key: "iface".into(),
                value: "eth0".into(),
            }],
            covered_duration_ms: Some(60_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 100.0,
                delta: 1001,
                peak_per_sec: 120.0,
            })),
        },
    );
    db_check
        .commit_ingest_batch(
            &late,
            &[],
            &[SessionCommitUpdate {
                node_id: "node-b".into(),
                session_id: sess,
                acked_seq: 2,
                now_ms: now_ms(),
                dropped_expired_delta: 0,
                dropped_anomaly_delta: 0,
                gap_count_delta: 0,
            }],
            None,
        )
        .unwrap();
    run_rollup_once(&db_check, now_ms(), 100).unwrap();
    let net_5m = query_tier_metrics(
        &db_check,
        "5m",
        "node-b",
        "net_if.rx_bytes_rate",
        Some(r#"{"iface":"eth0"}"#),
        base_ts,
        base_ts + BUCKET_1H_MS,
    )
    .unwrap();
    let sum_5m: i64 = net_5m.iter().map(|r| r.delta_sum).sum();
    assert_eq!(sum_5m, 1001);
    let net_1h = query_tier_metrics(
        &db_check,
        "1h",
        "node-b",
        "net_if.rx_bytes_rate",
        Some(r#"{"iface":"eth0"}"#),
        base_ts,
        base_ts + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(net_1h[0].delta_sum, 1001);

    let _ = child2.kill();
    let _ = child2.wait();
    let _ = std::fs::remove_dir_all(&dir);

    json!({
        "passed": true,
        "pre_commit_unacked_code": "Unavailable",
        "post_kill_acked_seq": ack_after_kill,
        "replay_counter_delta_sum": total_b,
        "new_session_acked_seq": ack_new_sess,
        "distinct_ingest_sessions": distinct_sessions,
        "late_cross_bucket_sum_5m": sum_5m,
        "late_cross_bucket_sum_1h": net_1h[0].delta_sum
    })
}

async fn run_matrix_c_scale(node_count: usize) -> JsonValue {
    let dir = temp_dir(&format!("matrix-c-{node_count}"));
    let cert = generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert_pem = cert.cert.pem();
    let cert_path = dir.join("server.pem");
    let key_path = dir.join("server.key");
    let uds = dir.join("hub.sock");
    std::fs::write(&cert_path, &cert_pem).unwrap();
    std::fs::write(&key_path, cert.key_pair.serialize_pem()).unwrap();

    let (hub, hub_task) = start_server(HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: Some(uds.clone()),
            uds_mode: "0660".into(),
            tls_cert: cert_path,
            tls_key: key_path,
            ..ServerConfig::default()
        },
        storage: StorageConfig {
            data_dir: dir.join("hub"),
            commit_interval_ms: 100,
            ..StorageConfig::default()
        },
        auth: AuthConfig::default(),
        ws: WsConfig {
            max_client_pending_bytes: 1024 * 1024,
            slow_client_write_timeout_ms: 350,
            global_memory_budget_bytes: 32 * 1024 * 1024,
            lease_ttl_ms: 15_000,
            lease_renew_interval_ms: 10_000,
            max_lease_ttl_ms: 60_000,
        },
        runtime: Default::default(),
    })
    .await
    .unwrap();

    let cookie = login_cookie(hub.listen_addr, cert_pem.as_bytes()).await;
    let mut fast_ws1 = connect_ws(hub.listen_addr, cert_pem.as_bytes(), &cookie).await;
    let mut fast_ws2 = connect_ws(hub.listen_addr, cert_pem.as_bytes(), &cookie).await;
    let sub_req = json!({
        "type": "subscribe",
        "node_ids": ["node-c-0"],
        "modules": ["sys", "net_if"],
        "view": "detail",
        "requests": [
            {"node_id": "node-c-0", "module_id": "sys", "interval_ms": 1000, "include_details": false},
            {"node_id": "node-c-0", "module_id": "conntrack", "interval_ms": 1000, "include_details": true}
        ]
    });
    fast_ws1
        .send(WsMsg::Text(sub_req.to_string().into()))
        .await
        .unwrap();
    fast_ws2
        .send(WsMsg::Text(sub_req.to_string().into()))
        .await
        .unwrap();

    let mut slow_ws = connect_ws(hub.listen_addr, cert_pem.as_bytes(), &cookie).await;
    slow_ws
        .send(WsMsg::Text(sub_req.to_string().into()))
        .await
        .unwrap();

    let batches_per_node = 6u64;
    let base_ts = now_ms();
    let t_start = Instant::now();
    let mut join_set = tokio::task::JoinSet::new();

    for i in 0..node_count {
        let nid = format!("node-c-{i}");
        let tok = hub.tokens.issue(&nid, "load", None).unwrap().token;
        let uds_c = uds.clone();
        join_set.spawn(async move {
            let sess = vec![(i as u8).wrapping_add(1); 16];
            let (mut client, ctrl_tx, mut ctrl_in, conn_id, _) =
                handshake_uds(&uds_c, &nid, &tok, sess.clone(), 0, 0, 0).await;
            let (tel_tx, tel_rx) = mpsc::channel(32);
            let mut tel_in = client
                .open_telemetry_stream(&conn_id, tel_rx)
                .await
                .unwrap();

            let mut ping_rtts = Vec::new();
            let mut ack_lats = Vec::new();

            for seq in 1..=batches_per_node {
                let p_start = Instant::now();
                ctrl_tx
                    .send(AgentControl {
                        body: Some(AgentCtrlBody::Ping(ControlPing {
                            id: seq,
                            sent_ns: 0,
                        })),
                    })
                    .await
                    .unwrap();
                while let Ok(Ok(Some(m))) =
                    tokio::time::timeout(Duration::from_secs(5), ctrl_in.message()).await
                {
                    if matches!(m.body, Some(HubCtrlBody::Pong(_))) {
                        ping_rtts.push(p_start.elapsed().as_secs_f64() * 1000.0);
                        break;
                    }
                }

                let a_start = Instant::now();
                tel_tx
                    .send(TelemetryFrame {
                        session_id: sess.clone(),
                        body: Some(TelBody::Batch(MetricBatchFrame {
                            seq,
                            batch: Some(MetricBatch {
                                created_at_ms: base_ts + (seq as i64) * 1000,
                                samples: vec![
                                    sample_gauge(
                                        base_ts + (seq as i64) * 1000,
                                        35.0 + (i % 50) as f64,
                                    ),
                                    sample_counter(base_ts + (seq as i64) * 1000, 10),
                                ],
                                topologies: vec![],
                            }),
                        })),
                    })
                    .await
                    .unwrap();
                let ack = tokio::time::timeout(Duration::from_secs(5), tel_in.message())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert_eq!(ack.acked_seq, seq);
                ack_lats.push(a_start.elapsed().as_secs_f64() * 1000.0);
            }
            (ping_rtts, ack_lats)
        });
    }

    // Flood mock FlowSnapshots into node-c-0 to exercise slow client protection concurrently.
    let rt_flood = hub.realtime.clone();
    let flood_task = tokio::spawn(async move {
        for seq in 1..=60u64 {
            let big = build_mock_flow_snapshot(&[1u8; 16], seq, 640);
            let _ = rt_flood.update_flow_snapshot("node-c-0", big);
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
    });

    let mut all_pings = Vec::new();
    let mut all_acks = Vec::new();
    while let Some(res) = join_set.join_next().await {
        let (p, a) = res.unwrap();
        all_pings.extend(p);
        all_acks.extend(a);
    }
    let _ = flood_task.await;
    let elapsed_sec = t_start.elapsed().as_secs_f64().max(0.001);

    // Wait briefly for slow client timeout disconnect.
    for _ in 0..20 {
        if hub.realtime.slow_client_disconnects() >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    fast_ws1.close(None).await.ok();
    fast_ws2.close(None).await.ok();
    drop(slow_ws);
    for _ in 0..20 {
        if hub.leases.all_active_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let total_batches = (node_count as u64) * batches_per_node;
    let health = hub.ingest.health();
    let peak_mem_bytes = hub.realtime.peak_memory_bytes();
    let slow_disc = hub.realtime.slow_client_disconnects();
    let flow_repl = hub.realtime.flow_snapshot_replacements();
    let active_after = hub.leases.all_active_count();
    let db_bytes = hub.db.db_size_bytes();
    let hwm_kb = read_proc_kb("VmHWM:");

    let _ = hub.shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), hub_task).await;
    let _ = std::fs::remove_dir_all(&dir);

    json!({
        "nodes": node_count,
        "total_batches": total_batches,
        "elapsed_ms": (elapsed_sec * 1000.0).round() as u64,
        "throughput_batches_per_sec": (total_batches as f64) / elapsed_sec,
        "control_ping_p50_ms": percentile_ms(&mut all_pings, 0.50),
        "control_ping_p95_ms": percentile_ms(&mut all_pings, 0.95),
        "control_ping_p99_ms": percentile_ms(&mut all_pings, 0.99),
        "ack_latency_p50_ms": percentile_ms(&mut all_acks, 0.50),
        "ack_latency_p95_ms": percentile_ms(&mut all_acks, 0.95),
        "realtime_peak_memory_bytes": peak_mem_bytes,
        "process_vm_hwm_kb": hwm_kb,
        "db_size_bytes": db_bytes,
        "slow_client_disconnects": slow_disc,
        "flow_snapshot_replacements": flow_repl,
        "active_leases_after_close": active_after,
        "write_errors": health.write_errors,
        "sustainable": health.write_errors == 0 && active_after == 0
    })
}

#[tokio::test]
#[ignore]
async fn phase2_issue19_full_acceptance_matrix() {
    let a = run_matrix_a().await;
    let b = run_matrix_b().await;
    let c1 = run_matrix_c_scale(1).await;
    let c10 = run_matrix_c_scale(10).await;
    let c50 = run_matrix_c_scale(50).await;

    let report = json!({
        "generated_at_ms": now_ms(),
        "matrix_a_outage_takeover_regression": a,
        "matrix_b_fault_sigkill_restart_late": b,
        "matrix_c_scale": [c1, c10, c50]
    });

    let rendered = serde_json::to_string_pretty(&report).unwrap();
    println!("{rendered}");
    if let Ok(out_path) = std::env::var("PILOTD_ISSUE19_RESULTS_PATH") {
        if let Some(parent) = Path::new(&out_path).parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&out_path, format!("{rendered}\n")).unwrap();
    }
    assert!(report["matrix_c_scale"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["sustainable"] == true));
}
