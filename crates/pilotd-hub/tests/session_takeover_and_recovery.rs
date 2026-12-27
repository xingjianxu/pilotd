use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pilotd_agent::config::HubLinkConfig;
use pilotd_agent::transport::{connect_hub_channel, AgentGrpcClient};
use pilotd_hub::auth::{StreamRegistry, TokenStore};
use pilotd_hub::config::{HubConfig, RuntimeConfig, ServerConfig, StorageConfig};
use pilotd_hub::grpc::PilotdGrpcService;
use pilotd_hub::ingest::{EnqueueOutcome, IngestConfig, IngestError, IngestService};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::{RealtimeEvent, RealtimeStore};
use pilotd_hub::storage::HubDb;
use pilotd_hub::{start_server, HubError};
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, CoverageState, DataQuality, ErrorCode, HelloAck, HelloReq, Label, MetricBatch,
    MetricBatchFrame, MetricKind, MetricSample, MetricUnit, SequenceGap, TelemetryFrame,
};
use pilotd_proto::PROTOCOL_VERSION;
use rusqlite::Connection;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Channel, Server};
use tonic::Code;

struct TestHub {
    url: String,
    db_path: std::path::PathBuf,
    db: HubDb,
    tokens: TokenStore,
    ingest: IngestService,
    realtime: RealtimeStore,
    nodes: NodeRegistry,
    server: tokio::task::JoinHandle<()>,
}

impl TestHub {
    async fn start_at(dir: std::path::PathBuf, cfg: IngestConfig) -> Self {
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");
        let db = HubDb::open(&db_path, "NORMAL").unwrap();
        let tokens = TokenStore::new(db.clone(), StreamRegistry::default());
        let realtime = RealtimeStore::default();
        let nodes = NodeRegistry::default();
        let ingest = IngestService::start(db.clone(), realtime.clone(), nodes.clone(), cfg);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let svc = PilotdGrpcService::with_services(
            tokens.clone(),
            ingest.clone(),
            realtime.clone(),
            nodes.clone(),
        )
        .into_server();
        let server = tokio::spawn(async move {
            let _ = Server::builder()
                .add_service(svc)
                .serve_with_incoming(TcpListenerStream::new(listener))
                .await;
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        Self {
            url: format!("http://{addr}"),
            db_path,
            db,
            tokens,
            ingest,
            realtime,
            nodes,
            server,
        }
    }

    async fn stop(self) {
        self.server.abort();
        self.ingest.shutdown().await;
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pilotd-i14-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

async fn connect_client(url: &str, node_id: &str, token: &str) -> AgentGrpcClient {
    let channel = Channel::from_shared(url.to_string())
        .unwrap()
        .connect()
        .await
        .unwrap();
    AgentGrpcClient::new(channel, node_id, Some(token.to_string()))
}

async fn open_hello(
    client: &mut AgentGrpcClient,
    node_id: &str,
    session_id: Vec<u8>,
    local_first_seq: u64,
) -> (
    mpsc::Sender<AgentControl>,
    tonic::Streaming<pilotd_proto::v1::HubControl>,
    HelloAck,
) {
    let (ctrl_tx, ctrl_rx) = mpsc::channel(8);
    ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: node_id.into(),
                session_id,
                protocol_version: PROTOCOL_VERSION,
                last_assigned_seq: local_first_seq,
                local_first_seq,
                local_last_seq: local_first_seq,
                max_in_flight_batches: 32,
                max_in_flight_bytes: 1024 * 1024,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let mut ctrl_in = client.open_control_stream(ctrl_rx).await.unwrap();
    let ack = match ctrl_in.message().await.unwrap().unwrap().body {
        Some(HubCtrlBody::HelloAck(a)) => a,
        other => panic!("expected HelloAck, got {other:?}"),
    };
    (ctrl_tx, ctrl_in, ack)
}

fn counter_frame(session_id: &[u8], seq: u64, ts_ms: i64, delta: u64) -> TelemetryFrame {
    TelemetryFrame {
        session_id: session_id.to_vec(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: ts_ms,
                samples: vec![MetricSample {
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
                }],
                topologies: vec![],
            }),
        })),
    }
}

fn gauge_frame(session_id: &[u8], seq: u64, ts_ms: i64, val: f64) -> TelemetryFrame {
    TelemetryFrame {
        session_id: session_id.to_vec(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: ts_ms,
                samples: vec![MetricSample {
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
                }],
                topologies: vec![],
            }),
        })),
    }
}

fn gap_frame(session_id: &[u8], first_seq: u64, last_seq: u64) -> TelemetryFrame {
    TelemetryFrame {
        session_id: session_id.to_vec(),
        body: Some(TelBody::Gap(SequenceGap {
            first_seq,
            last_seq,
            reason: "buffer_eviction".into(),
        })),
    }
}

#[tokio::test]
async fn takeover_isolates_old_streams_across_rotated_tokens_and_settles_pending() {
    let base_ts = 1_699_999_980_000i64;
    let dir = temp_dir("takeover-settle");
    let cfg = IngestConfig {
        flush_interval_ms: 60_000,
        clock: Arc::new(move || base_ts + 5_000),
        ..IngestConfig::default()
    };
    let hub = TestHub::start_at(dir.clone(), cfg).await;
    let tok1 = hub.tokens.issue("node-tk", "old", None).unwrap();
    let (tok2, _) = hub
        .tokens
        .rotate(&tok1.metadata.token_id, 600, Some("new"))
        .unwrap();

    let mut rt_rx = hub.realtime.subscribe();
    let mut c1 = connect_client(&hub.url, "node-tk", &tok1.token).await;
    let mut c2 = connect_client(&hub.url, "node-tk", &tok2.token).await;
    let sess = vec![0x11; 16];

    let (_ctrl1_tx, mut ctrl1_in, ack1) = open_hello(&mut c1, "node-tk", sess.clone(), 0).await;
    assert_eq!(ack1.acked_seq, 0);
    let (tel1_tx, tel1_rx) = mpsc::channel(8);
    let mut tel1_in = c1
        .open_telemetry_stream(&ack1.conn_id, tel1_rx)
        .await
        .unwrap();

    // Queue uncommitted seq=1 (+100) and seq=2 (+200) on conn1.
    tel1_tx
        .send(counter_frame(&sess, 1, base_ts + 1_000, 100))
        .await
        .unwrap();
    tel1_tx
        .send(counter_frame(&sess, 2, base_ts + 2_000, 200))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(hub.db.load_session_acked_seq("node-tk", &sess).unwrap(), 0);

    // Clear prior realtime events before takeover.
    while rt_rx.try_recv().is_ok() {}

    // New connection with rotated token takes over while conn1's batches are pending.
    let (_ctrl2_tx, _ctrl2_in, ack2) = open_hello(&mut c2, "node-tk", sess.clone(), 0).await;
    assert_ne!(ack2.conn_id, ack1.conn_id);
    assert_eq!(
        ack2.acked_seq, 2,
        "takeover must settle pending items before returning HelloAck"
    );

    // Old control stream receives SESSION_SUPERSEDED + Aborted.
    let notice = ctrl1_in.message().await.unwrap().unwrap();
    match notice.body {
        Some(HubCtrlBody::Error(e)) => assert_eq!(e.code, ErrorCode::SessionSuperseded as i32),
        other => panic!("expected SessionSuperseded notice, got {other:?}"),
    }
    assert_eq!(ctrl1_in.message().await.unwrap_err().code(), Code::Aborted);
    assert_eq!(tel1_in.message().await.unwrap_err().code(), Code::Aborted);

    // Late frame using fenced old conn_id is rejected and cannot cross-write.
    let late = hub.ingest.enqueue_frame_for_conn(
        "node-tk",
        &ack1.conn_id,
        counter_frame(&sess, 3, base_ts + 3_000, 999),
    );
    assert!(matches!(late, Err(IngestError::SessionSuperseded)));

    // Node must remain online without emitting a bogus offline transition on takeover.
    assert!(hub.nodes.get("node-tk").unwrap().online);
    while let Ok(ev) = rt_rx.try_recv() {
        if let RealtimeEvent::NodeStatusChanged { node_id, online } = ev {
            assert!(
                node_id != "node-tk" || online,
                "superseded conn drop must not mark node offline"
            );
        }
    }

    // Metrics strictly sum to 100 + 200 = 300.
    let rows = hub
        .db
        .query_metrics_10s(
            "node-tk",
            "net_if.rx_dropped",
            None,
            base_ts,
            base_ts + 10_000,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].delta_sum, 300);

    hub.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn takeover_waits_for_real_sqlite_tx_barrier_and_dedups_inflight_frames() {
    let base_ts = 1_699_999_980_000i64;
    let dir = temp_dir("takeover-barrier");
    let cfg = IngestConfig {
        flush_interval_ms: 60_000,
        clock: Arc::new(move || base_ts + 5_000),
        ..IngestConfig::default()
    };
    let hub = TestHub::start_at(dir.clone(), cfg).await;
    let tok = hub.tokens.issue("node-bar", "t", None).unwrap();
    let mut c1 = connect_client(&hub.url, "node-bar", &tok.token).await;
    let mut c2 = connect_client(&hub.url, "node-bar", &tok.token).await;
    let sess = vec![0x22; 16];

    let (_ctrl1_tx, _ctrl1_in, ack1) = open_hello(&mut c1, "node-bar", sess.clone(), 0).await;
    let (tel1_tx, tel1_rx) = mpsc::channel(8);
    let mut tel1_in = c1
        .open_telemetry_stream(&ack1.conn_id, tel1_rx)
        .await
        .unwrap();

    tel1_tx
        .send(counter_frame(&sess, 1, base_ts + 1_000, 55))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Acquire a real SQLite write lock so Hub's commit transaction blocks in-flight.
    let blocker = Connection::open(&hub.db_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let ingest_bg = hub.ingest.clone();
    let flush_task = tokio::spawn(async move { ingest_bg.flush_now().await });
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Duplicate seq=1 arriving WHILE seq=1 is in-flight inside spawn_blocking must wait (NOT early-ACK 0!).
    let dup_rx = match hub
        .ingest
        .enqueue_frame("node-bar", counter_frame(&sess, 1, base_ts + 1_000, 55))
        .unwrap()
    {
        EnqueueOutcome::PendingCommit(rx) => rx,
        EnqueueOutcome::Realtime => panic!("unexpected realtime frame"),
        EnqueueOutcome::AlreadyAcked(seq) => {
            panic!("in-flight duplicate must not early-ACK (got {seq})")
        }
    };

    // Start new connection handshake while old commit transaction is blocked.
    let (ctrl2_tx, ctrl2_rx) = mpsc::channel(8);
    ctrl2_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: "node-bar".into(),
                session_id: sess.clone(),
                protocol_version: PROTOCOL_VERSION,
                max_in_flight_batches: 32,
                max_in_flight_bytes: 1024 * 1024,
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    let mut ctrl2_in = c2.open_control_stream(ctrl2_rx).await.unwrap();

    // Old stream must be isolated immediately even while SQLite barrier is held.
    let err1 = tokio::time::timeout(Duration::from_millis(500), tel1_in.message())
        .await
        .expect("old stream must be fenced immediately")
        .unwrap_err();
    assert_eq!(err1.code(), Code::Aborted);

    // New HelloAck must NOT return before the in-flight SQLite transaction settles!
    let early = tokio::time::timeout(Duration::from_millis(200), ctrl2_in.message()).await;
    assert!(
        early.is_err(),
        "HelloAck must wait for blocked old transaction"
    );

    // Release SQLite barrier so old transaction commits.
    blocker.execute_batch("COMMIT;").unwrap();
    drop(blocker);

    flush_task.await.unwrap().unwrap();
    assert_eq!(dup_rx.await.unwrap().unwrap(), 1);

    let ack2 = match tokio::time::timeout(Duration::from_secs(2), ctrl2_in.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .body
    {
        Some(HubCtrlBody::HelloAck(a)) => a,
        other => panic!("expected HelloAck, got {other:?}"),
    };
    assert_eq!(ack2.acked_seq, 1);

    let rows = hub
        .db
        .query_metrics_10s(
            "node-bar",
            "net_if.rx_dropped",
            None,
            base_ts,
            base_ts + 10_000,
        )
        .unwrap();
    assert_eq!(rows[0].delta_sum, 55);

    hub.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn overlapping_gaps_duplicates_resync_and_undeclared_jumps() {
    let base_ts = 1_699_999_980_000i64;
    let dir = temp_dir("gaps-jumps");
    let cfg = IngestConfig {
        flush_interval_ms: 40,
        clock: Arc::new(move || base_ts + 10_000),
        ..IngestConfig::default()
    };
    let hub = TestHub::start_at(dir.clone(), cfg).await;
    let tok = hub.tokens.issue("node-gap", "t", None).unwrap();
    let mut client = connect_client(&hub.url, "node-gap", &tok.token).await;
    let sess = vec![0x33; 16];

    let (_c_tx, _c_in, ack) = open_hello(&mut client, "node-gap", sess.clone(), 0).await;
    let (tel_tx, tel_rx) = mpsc::channel(16);
    let mut tel_in = client
        .open_telemetry_stream(&ack.conn_id, tel_rx)
        .await
        .unwrap();

    tel_tx
        .send(counter_frame(&sess, 1, base_ts + 1_000, 10))
        .await
        .unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 1);
    tel_tx
        .send(counter_frame(&sess, 2, base_ts + 2_000, 20))
        .await
        .unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 2);

    // Duplicate committed frames & fully covered gap -> ignored.
    tel_tx
        .send(counter_frame(&sess, 1, base_ts + 1_000, 10))
        .await
        .unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 2);
    tel_tx.send(gap_frame(&sess, 1, 2)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 2);
    assert_eq!(
        hub.db.query_sequence_gaps(Some("node-gap")).unwrap().len(),
        0
    );

    // Overlapping gaps trim processed prefix.
    tel_tx.send(gap_frame(&sess, 2, 5)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 5);
    tel_tx.send(gap_frame(&sess, 1, 4)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 5);
    tel_tx.send(gap_frame(&sess, 4, 7)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 7);

    // Undeclared jump batch seq=9 -> rejected with FailedPrecondition.
    tel_tx
        .send(counter_frame(&sess, 9, base_ts + 3_000, 999))
        .await
        .unwrap();
    assert_eq!(
        tel_in.message().await.unwrap_err().code(),
        Code::FailedPrecondition
    );

    // Re-handshake with local_first_seq=10 (> acked+1=8) -> resync_required=true.
    let (_c2_tx, _c2_in, ack2) = open_hello(&mut client, "node-gap", sess.clone(), 10).await;
    assert_eq!(ack2.acked_seq, 7);
    assert!(ack2.resync_required);

    // Undeclared jump gap [9, 10] -> rejected with FailedPrecondition.
    let (tel2_tx, tel2_rx) = mpsc::channel(8);
    let mut tel2_in = client
        .open_telemetry_stream(&ack2.conn_id, tel2_rx)
        .await
        .unwrap();
    tel2_tx.send(gap_frame(&sess, 9, 10)).await.unwrap();
    assert_eq!(
        tel2_in.message().await.unwrap_err().code(),
        Code::FailedPrecondition
    );

    // Recover with valid gap [8, 9] then batch seq=10 (+40).
    let (_c3_tx, _c3_in, ack3) = open_hello(&mut client, "node-gap", sess.clone(), 8).await;
    assert_eq!(ack3.acked_seq, 7);
    assert!(!ack3.resync_required);
    let (tel3_tx, tel3_rx) = mpsc::channel(8);
    let mut tel3_in = client
        .open_telemetry_stream(&ack3.conn_id, tel3_rx)
        .await
        .unwrap();
    tel3_tx.send(gap_frame(&sess, 8, 9)).await.unwrap();
    assert_eq!(tel3_in.message().await.unwrap().unwrap().acked_seq, 9);
    tel3_tx
        .send(counter_frame(&sess, 10, base_ts + 4_000, 40))
        .await
        .unwrap();
    assert_eq!(tel3_in.message().await.unwrap().unwrap().acked_seq, 10);

    let gaps: Vec<(u64, u64)> = hub
        .db
        .query_sequence_gaps(Some("node-gap"))
        .unwrap()
        .into_iter()
        .map(|g| (g.first_seq, g.last_seq))
        .collect();
    assert_eq!(gaps, vec![(3, 5), (6, 7), (8, 9)]);

    let rows = hub
        .db
        .query_metrics_10s(
            "node-gap",
            "net_if.rx_dropped",
            None,
            base_ts,
            base_ts + 10_000,
        )
        .unwrap();
    assert_eq!(rows[0].delta_sum, 70);

    hub.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn tx_failure_restores_committed_snapshot_and_restart_handles_ack_loss() {
    let base_ts = 1_699_999_980_000i64;
    let dir = temp_dir("rollback-restart");
    let clock = Arc::new(AtomicI64::new(base_ts + 5_000));
    let clk1 = clock.clone();
    let cfg = IngestConfig {
        flush_interval_ms: 60_000,
        clock: Arc::new(move || clk1.load(Ordering::Relaxed)),
        ..IngestConfig::default()
    };
    let hub = TestHub::start_at(dir.clone(), cfg).await;
    let tok = hub.tokens.issue("node-rb", "t", None).unwrap();
    let mut client = connect_client(&hub.url, "node-rb", &tok.token).await;
    let sess = vec![0x44; 16];

    let (_c_tx, _c_in, ack) = open_hello(&mut client, "node-rb", sess.clone(), 0).await;
    let (tel_tx, tel_rx) = mpsc::channel(8);
    let mut tel_in = client
        .open_telemetry_stream(&ack.conn_id, tel_rx)
        .await
        .unwrap();

    // Commit seq=1 at t=base+2000 with value 25.0.
    tel_tx
        .send(gauge_frame(&sess, 1, base_ts + 2_000, 25.0))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    hub.ingest.flush_now().await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 1);

    // Inject SQLite failure and stage seq=2 overwriting SAME timestamp with provisional 99.0.
    hub.db
        .with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_upd BEFORE UPDATE ON metrics_10s
                 BEGIN SELECT RAISE(ABORT, 'disk write failure'); END;",
            )
        })
        .unwrap();
    tel_tx
        .send(gauge_frame(&sess, 2, base_ts + 2_000, 99.0))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let staged = hub
        .realtime
        .series_points("node-rb", "sys.cpu.utilization", r#"{"cpu":"total"}"#);
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0].value, Some(99.0));
    assert!(staged[0].provisional);

    // New takeover while trigger is active rolls back seq=2, restores committed 25.0, returns acked_seq=1!
    let (_c2_tx, _c2_in, ack2) = open_hello(&mut client, "node-rb", sess.clone(), 0).await;
    assert_eq!(ack2.acked_seq, 1);
    assert_eq!(tel_in.message().await.unwrap_err().code(), Code::Aborted);
    let reverted =
        hub.realtime
            .series_points("node-rb", "sys.cpu.utilization", r#"{"cpu":"total"}"#);
    assert_eq!(reverted.len(), 1);
    assert_eq!(reverted[0].value, Some(25.0));
    assert!(!reverted[0].provisional);
    assert!(!hub.ingest.health().storage_ok);

    // Remove trigger and commit seq=2 (+42 counter delta) directly (simulating ACK loss on wire).
    hub.db
        .with_conn(|conn| conn.execute_batch("DROP TRIGGER fail_upd;"))
        .unwrap();
    let _rx = hub
        .ingest
        .enqueue_frame_for_conn(
            "node-rb",
            &ack2.conn_id,
            counter_frame(&sess, 2, base_ts + 3_000, 42),
        )
        .unwrap();
    hub.ingest.flush_now().await.unwrap();
    assert_eq!(hub.db.load_session_acked_seq("node-rb", &sess).unwrap(), 2);

    // Restart Hub completely on same SQLite directory.
    hub.stop().await;
    let clk2 = clock.clone();
    let hub2 = TestHub::start_at(
        dir.clone(),
        IngestConfig {
            flush_interval_ms: 40,
            clock: Arc::new(move || clk2.load(Ordering::Relaxed)),
            ..IngestConfig::default()
        },
    )
    .await;

    let mut client2 = connect_client(&hub2.url, "node-rb", &tok.token).await;
    let (_cr_tx, _cr_in, ack_r) = open_hello(&mut client2, "node-rb", sess.clone(), 0).await;
    assert_eq!(
        ack_r.acked_seq, 2,
        "persisted acked_seq must survive Hub restart"
    );

    // Client replays seq=2 after simulated ACK loss -> idempotent ACK 2, delta remains 42.
    let (tr_tx, tr_rx) = mpsc::channel(8);
    let mut tr_in = client2
        .open_telemetry_stream(&ack_r.conn_id, tr_rx)
        .await
        .unwrap();
    tr_tx
        .send(counter_frame(&sess, 2, base_ts + 3_000, 42))
        .await
        .unwrap();
    assert_eq!(tr_in.message().await.unwrap().unwrap().acked_seq, 2);
    let rows = hub2
        .db
        .query_metrics_10s(
            "node-rb",
            "net_if.rx_dropped",
            None,
            base_ts,
            base_ts + 10_000,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].delta_sum, 42);

    // New process session_id starts cleanly at acked_seq=0.
    let new_sess = vec![0x55; 16];
    let (_cn_tx, _cn_in, ack_n) = open_hello(&mut client2, "node-rb", new_sess, 0).await;
    assert_eq!(ack_n.acked_seq, 0);

    hub2.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

const UDS_DEADLINE: Duration = Duration::from_secs(5);

async fn expect_clean_exit(task: JoinHandle<Result<(), HubError>>) {
    timeout(UDS_DEADLINE, task)
        .await
        .expect("Hub shutdown stalled with an authenticated UDS Agent")
        .expect("Hub task panicked")
        .expect("Hub shutdown failed");
}

fn uds_hub_config(dir: &Path) -> HubConfig {
    HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: Some(dir.join("hub.sock")),
            ..ServerConfig::default()
        },
        storage: StorageConfig {
            data_dir: dir.join("data"),
            commit_interval_ms: 10_000,
            ..StorageConfig::default()
        },
        auth: Default::default(),
        ws: Default::default(),
        runtime: RuntimeConfig {
            status_file: Some(dir.join("hub.json")),
            pid_file: Some(dir.join("hub.pid")),
        },
    }
}

async fn connect_uds_client(path: &Path, node_id: &str, token: &str) -> AgentGrpcClient {
    let mut cfg: HubLinkConfig = toml::from_str("transport = 'uds'").unwrap();
    cfg.uds_path = Some(path.to_path_buf());
    AgentGrpcClient::new(
        connect_hub_channel(&cfg).await.unwrap(),
        node_id,
        Some(token.into()),
    )
}

#[tokio::test]
async fn uds_shutdown_ends_active_streams_and_commits_pending_batch_for_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = uds_hub_config(dir.path());
    let (hub, task) = start_server(cfg.clone()).await.unwrap();
    let uds = hub.uds_path.as_deref().unwrap();
    for file in ["hub.sock", "hub.pid", "hub.json"] {
        assert!(dir.path().join(file).exists(), "{file} missing at startup");
    }
    let node = "node-uds";
    let session = vec![0x17; 16];
    let token = hub.tokens.issue(node, "local", None).unwrap().token;
    let mut client = connect_uds_client(uds, node, &token).await;
    let (ctrl_tx, mut ctrl_in, hello) = open_hello(&mut client, node, session.clone(), 0).await;
    assert_eq!(hello.acked_seq, 0);

    let (tel_tx, tel_rx) = mpsc::channel(8);
    let mut ack_in = client
        .open_telemetry_stream(&hello.conn_id, tel_rx)
        .await
        .unwrap();
    let mut events = hub.realtime.subscribe();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let bucket = now.div_euclid(30_000) * 30_000;
    let first = counter_frame(&session, 1, now, 42);
    tel_tx.send(first.clone()).await.unwrap();
    assert!(matches!(
        timeout(UDS_DEADLINE, events.recv()).await.unwrap().unwrap(),
        RealtimeEvent::SamplesUpdated {
            provisional: true,
            ..
        }
    ));
    assert_eq!(hub.ingest.health().pending_batches, 1);
    assert_eq!(hub.db.load_session_acked_seq(node, &session).unwrap(), 0);
    assert!(timeout(Duration::from_millis(50), ack_in.message())
        .await
        .is_err());

    // Keep the Agent request streams open throughout shutdown.
    hub.shutdown_tx.send(true).unwrap();
    expect_clean_exit(task).await;
    timeout(UDS_DEADLINE, async {
        while let Ok(Some(msg)) = ctrl_in.message().await {
            assert!(!matches!(msg.body, Some(HubCtrlBody::Error(_))));
        }
        while let Ok(Some(_)) = ack_in.message().await {}
    })
    .await
    .expect("Hub left an active UDS stream open after shutdown");
    drop((client, ctrl_tx, tel_tx));
    for file in ["hub.sock", "hub.pid", "hub.json"] {
        assert!(
            !dir.path().join(file).exists(),
            "{file} left after shutdown"
        );
    }
    assert_eq!(hub.db.load_session_acked_seq(node, &session).unwrap(), 1);

    // The same process session can replay the last batch if the final ACK was lost.
    cfg.storage.commit_interval_ms = 20;
    let (restarted, task) = start_server(cfg).await.unwrap();
    let mut client = connect_uds_client(uds, node, &token).await;
    let (_ctrl_tx, _ctrl_in, hello) = open_hello(&mut client, node, session.clone(), 1).await;
    assert_eq!(hello.acked_seq, 1);
    assert!(restarted.nodes.get(node).unwrap().online);
    let (tel_tx, tel_rx) = mpsc::channel(8);
    let mut ack_in = client
        .open_telemetry_stream(&hello.conn_id, tel_rx)
        .await
        .unwrap();
    for (frame, seq) in [(first, 1), (counter_frame(&session, 2, now + 1, 7), 2)] {
        tel_tx.send(frame).await.unwrap();
        let ack = timeout(UDS_DEADLINE, ack_in.message())
            .await
            .expect("missing ACK after reconnect")
            .unwrap()
            .unwrap();
        assert_eq!(ack.acked_seq, seq);
    }
    assert_eq!(
        restarted.db.load_session_acked_seq(node, &session).unwrap(),
        2
    );
    let rows = restarted
        .db
        .query_metrics_10s(
            node,
            "net_if.rx_dropped",
            None,
            bucket - 30_000,
            bucket + 60_000,
        )
        .unwrap();
    assert_eq!(rows.iter().map(|row| row.delta_sum).sum::<i64>(), 49);

    restarted.shutdown_tx.send(true).unwrap();
    expect_clean_exit(task).await;
}

#[tokio::test]
async fn uds_shutdown_completes_when_agent_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let (hub, task) = start_server(uds_hub_config(dir.path())).await.unwrap();
    let node = "node-uds";
    let token = hub.tokens.issue(node, "local", None).unwrap().token;
    let mut client = connect_uds_client(hub.uds_path.as_deref().unwrap(), node, &token).await;
    let (ctrl_tx, ctrl_in, _) = open_hello(&mut client, node, vec![0x18; 16], 0).await;

    hub.shutdown_tx.send(true).unwrap();
    tokio::task::yield_now().await;
    drop((client, ctrl_tx, ctrl_in));
    expect_clean_exit(task).await;
    assert!(!dir.path().join("hub.sock").exists());
}
