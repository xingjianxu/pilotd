use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pilotd_agent::transport::AgentGrpcClient;
use pilotd_hub::auth::{StreamRegistry, TokenStore};
use pilotd_hub::config::{StorageConfig, DAY_MS, HOUR_MS};
use pilotd_hub::grpc::PilotdGrpcService;
use pilotd_hub::ingest::aggregate::{QUALITY_FLAG_COUNTER_RESET, QUALITY_FLAG_NO_DATA};
use pilotd_hub::ingest::{EnqueueOutcome, IngestConfig, IngestError, IngestService};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::RealtimeStore;
use pilotd_hub::storage::rollup::run_retention_cleanup_with_policy;
use pilotd_hub::storage::HubDb;
use pilotd_proto::v1::agent_control::Body as AgentCtrlBody;
use pilotd_proto::v1::hub_control::Body as HubCtrlBody;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    AgentControl, CoverageState, DataQuality, FlowSnapshot, HelloReq, Label, MetricBatch,
    MetricBatchFrame, MetricKind, MetricSample, MetricUnit, RateValue, RatioValue, SequenceGap,
    TelemetryFrame,
};
use pilotd_proto::PROTOCOL_VERSION;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Channel, Server};
use tonic::Code;

struct TestHub {
    url: String,
    token: String,
    db: HubDb,
    ingest: IngestService,
    realtime: RealtimeStore,
    tmp_dir: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for TestHub {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.tmp_dir);
    }
}

async fn spawn_test_hub(
    name: &str,
    node_id: &str,
    cfg: IngestConfig,
    realtime: RealtimeStore,
) -> TestHub {
    let dir = std::env::temp_dir().join(format!("pilotd-issue11-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = HubDb::open(&dir.join("hub.db"), "NORMAL").unwrap();
    let tokens = TokenStore::new(db.clone(), StreamRegistry::default());
    let issued = tokens.issue(node_id, "test", None).unwrap();
    let nodes = NodeRegistry::default();
    let ingest = IngestService::start(db.clone(), realtime.clone(), nodes.clone(), cfg);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = PilotdGrpcService::with_services(tokens, ingest.clone(), realtime.clone(), nodes)
        .into_server();
    let server = tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(svc)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    tokio::time::sleep(Duration::from_millis(40)).await;
    TestHub {
        url: format!("http://{addr}"),
        token: issued.token,
        db,
        ingest,
        realtime,
        tmp_dir: dir,
        server,
    }
}

async fn handshake(
    client: &mut AgentGrpcClient,
    node_id: &str,
    session_id: Vec<u8>,
) -> (
    mpsc::Sender<AgentControl>,
    tonic::Streaming<pilotd_proto::v1::HubControl>,
    String,
    u64,
) {
    let (ctrl_tx, ctrl_rx) = mpsc::channel(8);
    ctrl_tx
        .send(AgentControl {
            body: Some(AgentCtrlBody::Hello(HelloReq {
                node_id: node_id.into(),
                session_id,
                protocol_version: PROTOCOL_VERSION,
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
    (ctrl_tx, ctrl_in, ack.conn_id, ack.acked_seq)
}

fn lbl(k: &str, v: &str) -> Label {
    Label {
        key: k.into(),
        value: v.into(),
    }
}

#[tokio::test]
async fn trend_correction_uses_the_shorter_window_and_retains_ack_continuity() {
    let now = 400 * DAY_MS + 60_000;
    for (hours, window, previously_pruned) in [
        (1, HOUR_MS, false),
        (48, DAY_MS, false),
        (48, HOUR_MS + 60_000, true),
    ] {
        let node = "node-retention";
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("hub.db");
        if previously_pruned {
            let db = HubDb::open(&path, "NORMAL").unwrap();
            db.with_conn(|conn| {
                conn.execute("INSERT INTO metric_series VALUES (1, 'node-retention', 'sys.cpu.utilization', '{\"cpu\":\"total\"}')", [])?;
                conn.execute(
                    "INSERT INTO metrics_10s (bucket_start_ms, series_id, unit, kind) VALUES (?1, 1, 1, 1)",
                    [now - 2 * HOUR_MS],
                )?;
                Ok(())
            }).unwrap();
            let short = StorageConfig {
                retention_10s_hours: 1,
                ..StorageConfig::default()
            }
            .history_retention()
            .unwrap();
            assert_eq!(
                run_retention_cleanup_with_policy(&db, now, 10, short)
                    .unwrap()
                    .deleted_10s,
                1
            );
        }
        let db = HubDb::open(&path, "NORMAL").unwrap();
        let ingest = IngestService::start(
            db.clone(),
            RealtimeStore::default(),
            NodeRegistry::default(),
            IngestConfig {
                retention: StorageConfig {
                    retention_10s_hours: hours,
                    ..StorageConfig::default()
                }
                .history_retention()
                .unwrap(),
                clock: Arc::new(move || now),
                ..IngestConfig::default()
            },
        );
        let accepted_end = now - window + if previously_pruned { 1_000 } else { 0 };
        let samples = [(now - window - 1, 99.0), (accepted_end, 24.0)]
            .into_iter()
            .map(|(collected_at_ms, gauge)| MetricSample {
                collected_at_ms,
                metric_id: "sys.cpu.utilization".into(),
                unit: MetricUnit::Percent as i32,
                kind: MetricKind::Gauge as i32,
                labels: vec![lbl("cpu", "total")],
                covered_duration_ms: Some(1_000),
                quality: DataQuality::Ok as i32,
                coverage: CoverageState::Full as i32,
                value: Some(Value::GaugeValue(gauge)),
            })
            .collect();
        let frame = TelemetryFrame {
            session_id: vec![7; 16],
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 1,
                batch: Some(MetricBatch {
                    history_only: false,
                    peer_windows: Vec::new(),
                    created_at_ms: now,
                    samples,
                    topologies: vec![],
                }),
            })),
        };
        let EnqueueOutcome::PendingCommit(receipt) =
            ingest.enqueue_frame(node, frame.clone()).unwrap()
        else {
            panic!("expected pending telemetry");
        };
        ingest.flush_now().await.unwrap();
        assert_eq!(receipt.await.unwrap().unwrap(), 1);
        assert!(matches!(
            ingest.enqueue_frame(node, frame).unwrap(),
            EnqueueOutcome::AlreadyAcked(1)
        ));
        assert_eq!(ingest.health().dropped_expired_samples, 1);
        let rows = db
            .query_metrics_10s(node, "sys.cpu.utilization", None, 0, now)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].weighted_mean(), Some(24.0));
        ingest.shutdown().await;
    }
}

#[tokio::test]
async fn negotiated_window_and_backfill_wait_flush_before_the_normal_interval() {
    let now = 1_700_000_060_000i64;
    for (name, max_batches, age_ms, limit_ms) in [
        ("one-window-slot", 1, 0, 900),
        ("first-backfill", 32, 10_000, 2_000),
    ] {
        let node = "node-flush";
        let cfg = IngestConfig {
            flush_interval_ms: 10_000,
            clock: Arc::new(move || now),
            ..IngestConfig::default()
        };
        let hub = spawn_test_hub(name, node, cfg, RealtimeStore::default()).await;
        let channel = Channel::from_shared(hub.url.clone())
            .unwrap()
            .connect()
            .await
            .unwrap();
        let mut client = AgentGrpcClient::new(channel, node, Some(hub.token.clone()));
        let session_id = vec![1; 16];
        let (ctrl_tx, ctrl_rx) = mpsc::channel(4);
        ctrl_tx
            .send(AgentControl {
                body: Some(AgentCtrlBody::Hello(HelloReq {
                    node_id: node.into(),
                    session_id: session_id.clone(),
                    protocol_version: PROTOCOL_VERSION,
                    max_in_flight_batches: max_batches,
                    max_in_flight_bytes: 1024 * 1024,
                    ..Default::default()
                })),
            })
            .await
            .unwrap();
        let mut ctrl_replies = client.open_control_stream(ctrl_rx).await.unwrap();
        let Some(HubCtrlBody::HelloAck(hello)) =
            ctrl_replies.message().await.unwrap().unwrap().body
        else {
            panic!("missing HelloAck");
        };
        assert_eq!(hello.negotiated_in_flight_batches, max_batches);
        let (telemetry, frames) = mpsc::channel(4);
        let mut replies = client
            .open_telemetry_stream(&hello.conn_id, frames)
            .await
            .unwrap();
        telemetry
            .send(TelemetryFrame {
                session_id: session_id.clone(),
                body: Some(TelBody::Batch(MetricBatchFrame {
                    seq: 1,
                    batch: Some(MetricBatch {
                        history_only: false,
                        peer_windows: Vec::new(),
                        created_at_ms: now,
                        samples: vec![MetricSample {
                            collected_at_ms: now - age_ms,
                            metric_id: "sys.cpu.utilization".into(),
                            unit: MetricUnit::Percent as i32,
                            kind: MetricKind::Gauge as i32,
                            labels: vec![lbl("cpu", "total")],
                            quality: DataQuality::Ok as i32,
                            coverage: CoverageState::Full as i32,
                            covered_duration_ms: Some(1000),
                            value: Some(Value::GaugeValue(10.0)),
                        }],
                        topologies: vec![],
                    }),
                })),
            })
            .await
            .unwrap();
        let ack = tokio::time::timeout(Duration::from_millis(limit_ms), replies.message())
            .await
            .expect("ACK arrived before normal commit interval")
            .unwrap()
            .unwrap();
        assert_eq!(ack.acked_seq, 1);
        assert_eq!(hub.db.load_session_acked_seq(node, &session_id).unwrap(), 1);
    }
}

#[tokio::test]
async fn cross_bucket_aggregation_weighted_mean_integer_conservation_zero_vs_missing_and_retention()
{
    let base_ts: i64 = 1_700_000_000_000; // 10 seconds before a 30-second boundary
    let clock_val = Arc::new(AtomicI64::new(base_ts + 120_000));
    let clock_clone = clock_val.clone();

    let cfg = IngestConfig {
        flush_interval_ms: 40,
        clock: Arc::new(move || clock_clone.load(Ordering::Relaxed)),
        ..IngestConfig::default()
    };
    let hub = spawn_test_hub("agg", "node-agg-1", cfg, RealtimeStore::default()).await;

    let channel = Channel::from_shared(hub.url.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut client = AgentGrpcClient::new(channel, "node-agg-1", Some(hub.token.clone()));
    let sess = vec![0xA1; 16];
    let (_ctrl_tx, _ctrl_in, conn_id, acked) =
        handshake(&mut client, "node-agg-1", sess.clone()).await;
    assert_eq!(acked, 0);

    let (tel_tx, tel_rx) = mpsc::channel(16);
    let mut tel_in = client
        .open_telemetry_stream(&conn_id, tel_rx)
        .await
        .unwrap();

    // Batch 1:
    // - Gauge CPU:
    //   sample A: [base+0, base+4000) -> 20.0 (4s in bucket 0)
    //   sample B: [base+4000, base+16000) -> 80.0 (6s in bucket 0, 6s in bucket 1)
    //   => bucket 0 weighted mean = (20*4000 + 80*6000)/10000 = 56.0, min=20, max=80
    //   => bucket 1 weighted mean = 80.0, covered=6000
    // - Rate net_if.rx_bytes_rate:
    //   delta = 1001 bytes over 15s [base+0, base+15000) -> bucket 0 (10s) + bucket 1 (5s), peak=120.0
    //   exact conservation: b0.delta_sum + b1.delta_sum == 1001!
    // - Real zero rate in bucket 2 [base+60000, base+65000): delta=0, quality=OK
    // - Missing / counter reset in bucket 3 [base+90000, base+95000): quality=NO_DATA / COUNTER_RESET, value=None
    // - Ratio probe loss: 3/1000 in bucket 0 -> 3000 ppm; 0/0 in bucket 1 -> None
    // - Expired sample (>24h older than clock) -> dropped, NOT written to metrics_10s!
    let samples = vec![
        MetricSample {
            collected_at_ms: base_ts + 4_000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(4_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(20.0)),
        },
        MetricSample {
            collected_at_ms: base_ts + 16_000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(12_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(80.0)),
        },
        MetricSample {
            collected_at_ms: base_ts + 15_000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "eth0")],
            covered_duration_ms: Some(15_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 1001.0 / 15.0,
                delta: 1001,
                peak_per_sec: 120.0,
            })),
        },
        MetricSample {
            collected_at_ms: base_ts + 65_000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "eth0")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 0.0,
                delta: 0,
                peak_per_sec: 0.0,
            })),
        },
        MetricSample {
            collected_at_ms: base_ts + 95_000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "eth0")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::CounterReset as i32,
            coverage: CoverageState::Partial as i32,
            value: None,
        },
        MetricSample {
            collected_at_ms: base_ts + 105_000,
            metric_id: "sys.temp.millicelsius".into(),
            unit: MetricUnit::Millicelsius as i32,
            kind: MetricKind::Temperature as i32,
            labels: vec![lbl("sensor", "pkg0")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::NoData as i32,
            coverage: CoverageState::Unavailable as i32,
            value: None,
        },
        MetricSample {
            collected_at_ms: base_ts + 5_000,
            metric_id: "probe.loss".into(),
            unit: MetricUnit::Ppm as i32,
            kind: MetricKind::Ratio as i32,
            labels: vec![lbl("target", "1.1.1.1")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RatioValue(RatioValue {
                numerator: 3,
                denominator: 1000,
                loss_ppm: Some(3000),
            })),
        },
        MetricSample {
            collected_at_ms: base_ts - 90_000_000, // > 24h old -> expired!
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(99.0)),
        },
    ];

    tel_tx
        .send(TelemetryFrame {
            session_id: sess.clone(),
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 1,
                batch: Some(MetricBatch {
                    history_only: false,
                    peer_windows: Vec::new(),
                    created_at_ms: base_ts + 105_000,
                    samples,
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();

    let ack1 = tel_in.message().await.unwrap().unwrap();
    assert_eq!(ack1.acked_seq, 1);

    // Verify CPU buckets
    let cpu_rows = hub
        .db
        .query_metrics_10s(
            "node-agg-1",
            "sys.cpu.utilization",
            Some(r#"{"cpu":"total"}"#),
            base_ts - 100_000_000,
            base_ts + 120_000,
        )
        .unwrap();
    assert_eq!(cpu_rows.len(), 2, "expired sample must not be written");
    assert_eq!(cpu_rows[0].bucket_start_ms, base_ts - 20_000);
    assert_eq!(cpu_rows[0].covered_duration_ms, 10_000);
    assert!((cpu_rows[0].weighted_mean().unwrap() - 56.0).abs() < 1e-6);
    assert_eq!(cpu_rows[0].min_val, Some(20.0));
    assert_eq!(cpu_rows[0].max_val, Some(80.0));
    assert_eq!(cpu_rows[1].bucket_start_ms, base_ts + 10_000);
    assert_eq!(cpu_rows[1].covered_duration_ms, 6_000);
    assert!((cpu_rows[1].weighted_mean().unwrap() - 80.0).abs() < 1e-6);

    // Verify Rate conservation + real zero vs counter reset
    let net_rows = hub
        .db
        .query_metrics_10s(
            "node-agg-1",
            "net_if.rx_bytes_rate",
            Some(r#"{"iface":"eth0"}"#),
            base_ts - 20_000,
            base_ts + 100_000,
        )
        .unwrap();
    assert_eq!(net_rows.len(), 4);
    assert_eq!(net_rows[0].delta_sum + net_rows[1].delta_sum, 1001);
    assert_eq!(net_rows[0].peak_rate, Some(120.0));
    // Bucket 2: real zero
    assert_eq!(net_rows[2].bucket_start_ms, base_ts + 40_000);
    assert_eq!(net_rows[2].sample_count, 1);
    assert_eq!(net_rows[2].covered_duration_ms, 5_000);
    assert_eq!(net_rows[2].delta_sum, 0);
    assert_eq!(net_rows[2].effective_rate_per_sec(), Some(0.0));
    // Bucket 3: counter reset -> missing (no fabricated zero)
    assert_eq!(net_rows[3].bucket_start_ms, base_ts + 70_000);
    assert_eq!(net_rows[3].sample_count, 0);
    assert_eq!(net_rows[3].covered_duration_ms, 0);
    assert_eq!(net_rows[3].min_val, None);
    assert_eq!(net_rows[3].effective_rate_per_sec(), None);
    assert_ne!(
        net_rows[3].quality_flags & (QUALITY_FLAG_COUNTER_RESET as i64),
        0
    );

    // Verify NO_DATA temperature row has 0 coverage and NO_DATA flag
    let temp_rows = hub
        .db
        .query_metrics_10s(
            "node-agg-1",
            "sys.temp.millicelsius",
            None,
            base_ts - 20_000,
            base_ts + 120_000,
        )
        .unwrap();
    assert_eq!(temp_rows.len(), 1);
    assert_eq!(temp_rows[0].sample_count, 0);
    assert_eq!(temp_rows[0].weighted_mean(), None);
    assert_ne!(
        temp_rows[0].quality_flags & (QUALITY_FLAG_NO_DATA as i64),
        0
    );

    // Verify ratio loss_ppm
    let loss_rows = hub
        .db
        .query_metrics_10s(
            "node-agg-1",
            "probe.loss",
            None,
            base_ts - 20_000,
            base_ts + 60_000,
        )
        .unwrap();
    assert_eq!(loss_rows[0].loss_ppm(), Some(3000));

    // Verify expired sample counter incremented
    assert_eq!(hub.ingest.health().dropped_expired_samples, 1);

    // Advance clock > 24h and send batch 2 -> old 24h buckets pruned!
    let next_day = base_ts + 90_000_000;
    clock_val.store(next_day, Ordering::Relaxed);
    tel_tx
        .send(TelemetryFrame {
            session_id: sess,
            body: Some(TelBody::Batch(MetricBatchFrame {
                seq: 2,
                batch: Some(MetricBatch {
                    history_only: false,
                    peer_windows: Vec::new(),
                    created_at_ms: next_day,
                    samples: vec![MetricSample {
                        collected_at_ms: next_day,
                        metric_id: "sys.cpu.utilization".into(),
                        unit: MetricUnit::Percent as i32,
                        kind: MetricKind::Gauge as i32,
                        labels: vec![lbl("cpu", "total")],
                        covered_duration_ms: Some(1_000),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(Value::GaugeValue(12.0)),
                    }],
                    topologies: vec![],
                }),
            })),
        })
        .await
        .unwrap();
    let ack2 = tel_in.message().await.unwrap().unwrap();
    assert_eq!(ack2.acked_seq, 2);

    assert_eq!(
        hub.db
            .query_metrics_10s(
                "node-agg-1",
                "sys.cpu.utilization",
                Some(r#"{"cpu":"total"}"#),
                0,
                next_day + 10_000,
            )
            .unwrap()
            .len(),
        3,
        "committing a batch leaves expired rows for background maintenance",
    );
    hub.ingest.rollup_now().await.unwrap();
    hub.ingest.cleanup_retention_now().await.unwrap();
    assert!(hub.ingest.health().retention_deleted_rows >= 2);
    let after_prune = hub
        .db
        .query_metrics_10s(
            "node-agg-1",
            "sys.cpu.utilization",
            Some(r#"{"cpu":"total"}"#),
            0,
            next_day + 10_000,
        )
        .unwrap();
    assert_eq!(
        after_prune.len(),
        1,
        "buckets older than 24h must be pruned"
    );
    assert_eq!(after_prune[0].min_val, Some(12.0));
}

#[tokio::test]
async fn deduplication_idempotency_gap_trimming_session_isolation_and_jump_rejection() {
    let base_ts: i64 = 1_699_999_980_000;
    let cfg = IngestConfig {
        flush_interval_ms: 40,
        clock: Arc::new(move || base_ts + 10_000),
        ..IngestConfig::default()
    };
    let hub = spawn_test_hub("dedup", "node-dedup-1", cfg, RealtimeStore::default()).await;

    let channel = Channel::from_shared(hub.url.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut client = AgentGrpcClient::new(channel, "node-dedup-1", Some(hub.token.clone()));
    let sess_a = vec![0xB1; 16];
    let (_ctrl_tx, _ctrl_in, conn_id, _) =
        handshake(&mut client, "node-dedup-1", sess_a.clone()).await;

    let (tel_tx, tel_rx) = mpsc::channel(16);
    let mut tel_in = client
        .open_telemetry_stream(&conn_id, tel_rx)
        .await
        .unwrap();

    let mk_batch = |sess: &[u8], seq: u64, delta: u64| TelemetryFrame {
        session_id: sess.to_vec(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: base_ts + 5_000,
                samples: vec![MetricSample {
                    collected_at_ms: base_ts + 5_000,
                    metric_id: "net_if.rx_dropped".into(),
                    unit: MetricUnit::Packets as i32,
                    kind: MetricKind::CounterDelta as i32,
                    labels: vec![lbl("iface", "eth0")],
                    covered_duration_ms: Some(5_000),
                    quality: DataQuality::Ok as i32,
                    coverage: CoverageState::Full as i32,
                    value: Some(Value::CounterDelta(delta)),
                }],
                topologies: vec![],
            }),
        })),
    };

    // Send seq=1 (+10) and seq=2 (+20)
    tel_tx.send(mk_batch(&sess_a, 1, 10)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 1);
    tel_tx.send(mk_batch(&sess_a, 2, 20)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 2);

    // Re-send already-committed seq=1 and seq=2 -> must reply acked_seq=2 without double-counting!
    tel_tx.send(mk_batch(&sess_a, 1, 10)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 2);
    tel_tx.send(mk_batch(&sess_a, 2, 20)).await.unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 2);

    // Send gap [2, 5] -> prefix 2 trimmed, effective gap [3, 5] committed!
    tel_tx
        .send(TelemetryFrame {
            session_id: sess_a.clone(),
            body: Some(TelBody::Gap(SequenceGap {
                first_seq: 2,
                last_seq: 5,
                reason: "ring_eviction".into(),
            })),
        })
        .await
        .unwrap();
    assert_eq!(tel_in.message().await.unwrap().unwrap().acked_seq, 5);

    let gaps = hub.db.query_sequence_gaps(Some("node-dedup-1")).unwrap();
    assert_eq!(gaps.len(), 1);
    assert_eq!((gaps[0].first_seq, gaps[0].last_seq), (3, 5));

    // Verify delta_sum is strictly 10 + 20 = 30 (no duplicate inflation)
    let rows = hub
        .db
        .query_metrics_10s(
            "node-dedup-1",
            "net_if.rx_dropped",
            None,
            base_ts,
            base_ts + 10_000,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].delta_sum, 30);

    // Send undeclared sequence jump seq=9 (expected 6) -> rejected with FailedPrecondition!
    tel_tx.send(mk_batch(&sess_a, 9, 999)).await.unwrap();
    let err = tel_in.message().await.unwrap_err();
    assert_eq!(err.code(), Code::FailedPrecondition);

    // Re-handshake with same session_a -> HelloAck returns persisted acked_seq=5
    let (_c2_tx, _c2_in, _, acked_a) = handshake(&mut client, "node-dedup-1", sess_a.clone()).await;
    assert_eq!(acked_a, 5);

    // Handshake with new process session_b -> acked_seq resets to 0 (no cross-session reuse!)
    let sess_b = vec![0xB2; 16];
    let (_c3_tx, _c3_in, _, acked_b) = handshake(&mut client, "node-dedup-1", sess_b).await;
    assert_eq!(acked_b, 0);
}

#[tokio::test]
async fn write_failure_rolls_back_without_ack_and_pending_budget_and_memory_stay_bounded() {
    let base_ts: i64 = 1_699_999_980_000;
    let cfg = IngestConfig {
        flush_interval_ms: 40,
        max_pending_batches: 2,
        max_pending_bytes: 64 * 1024,
        clock: Arc::new(move || base_ts + 5_000),
        ..IngestConfig::default()
    };
    let realtime = RealtimeStore::new(4, 6);
    let hub = spawn_test_hub("fault", "node-fault-1", cfg, realtime).await;

    // 1. Inject real SQLite write fault via BEFORE INSERT trigger on metrics_10s.
    hub.db
        .with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_metrics_insert BEFORE INSERT ON metrics_10s
                 BEGIN SELECT RAISE(ABORT, 'simulated disk full'); END;",
            )
        })
        .unwrap();

    let channel = Channel::from_shared(hub.url.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut client = AgentGrpcClient::new(channel, "node-fault-1", Some(hub.token.clone()));
    let sess = vec![0xC1; 16];
    let (_ctrl_tx, _ctrl_in, conn_id, _) =
        handshake(&mut client, "node-fault-1", sess.clone()).await;

    let frame1 = TelemetryFrame {
        session_id: sess.clone(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq: 1,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: base_ts + 2_000,
                samples: vec![MetricSample {
                    collected_at_ms: base_ts + 2_000,
                    metric_id: "sys.cpu.utilization".into(),
                    unit: MetricUnit::Percent as i32,
                    kind: MetricKind::Gauge as i32,
                    labels: vec![lbl("cpu", "total")],
                    covered_duration_ms: Some(1_000),
                    quality: DataQuality::Ok as i32,
                    coverage: CoverageState::Full as i32,
                    value: Some(Value::GaugeValue(42.0)),
                }],
                topologies: vec![],
            }),
        })),
    };

    let (tel_tx, tel_rx) = mpsc::channel(4);
    let mut tel_in = client
        .open_telemetry_stream(&conn_id, tel_rx)
        .await
        .unwrap();
    tel_tx.send(frame1.clone()).await.unwrap();

    // Must fail with Unavailable and NEVER issue a MetricAck!
    let err = tel_in.message().await.unwrap_err();
    assert_eq!(err.code(), Code::Unavailable);

    // Persisted acked_seq remains 0, realtime staged point rolled back, health exposes storage error!
    assert_eq!(
        hub.db
            .load_session_acked_seq("node-fault-1", &sess)
            .unwrap(),
        0
    );
    assert_eq!(hub.realtime.total_points(), 0);
    let health = hub.ingest.health();
    assert!(!health.storage_ok);
    assert!(health.write_errors >= 1);
    assert!(health
        .last_write_error
        .as_deref()
        .unwrap_or("")
        .contains("simulated disk full"));

    // 2. Clear fault -> replay seq=1 succeeds and commits!
    hub.db
        .with_conn(|conn| conn.execute_batch("DROP TRIGGER fail_metrics_insert;"))
        .unwrap();
    let (tel_tx2, tel_rx2) = mpsc::channel(4);
    let mut tel_in2 = client
        .open_telemetry_stream(&conn_id, tel_rx2)
        .await
        .unwrap();
    tel_tx2.send(frame1).await.unwrap();
    let ack = tel_in2.message().await.unwrap().unwrap();
    assert_eq!(ack.acked_seq, 1);
    assert!(hub.ingest.health().storage_ok);
    assert_eq!(
        hub.db
            .load_session_acked_seq("node-fault-1", &sess)
            .unwrap(),
        1
    );

    // 3. FlowSnapshot stays strictly in memory; SQLite has NO raw samples or flow tables!
    let (flow_tx, flow_rx) = mpsc::channel(4);
    flow_tx
        .send(FlowSnapshot {
            session_id: sess.clone(),
            snapshot_id: 7,
            collected_at_ms: base_ts + 3_000,
            aggregation_coverage: CoverageState::Full as i32,
            ..Default::default()
        })
        .await
        .unwrap();
    drop(flow_tx);
    let fack = client.send_flow_stream(&conn_id, flow_rx).await.unwrap();
    assert_eq!(fack.received_snapshots, 1);
    assert_eq!(
        hub.realtime
            .latest_flow_snapshot("node-fault-1")
            .unwrap()
            .snapshot_id,
        7
    );

    let tables: Vec<String> = hub
        .db
        .with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect()
        })
        .unwrap();
    assert_eq!(
        tables,
        vec![
            "dae_selection_events",
            "domain_hourly",
            "domain_hourly_meta",
            "ingest_sessions",
            "lan_client_hourly",
            "lan_client_hourly_meta",
            "lan_peer_buckets",
            "lan_peer_coverage",
            "lan_peer_keys",
            "metric_retention_progress",
            "metric_series",
            "metrics_10s",
            "metrics_1h",
            "metrics_5m",
            "node_configs",
            "node_tokens",
            "rollup_dirty_buckets",
            "schema_migrations",
            "sequence_gaps",
        ]
    );

    // 4. Verify bounded pending write budget rejects excess batches without ACK.
    let dir2 = std::env::temp_dir().join(format!("pilotd-issue11-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir2);
    let db2 = HubDb::open(&dir2.join("b.db"), "NORMAL").unwrap();
    let rt2 = RealtimeStore::new(3, 5);
    let nodes2 = NodeRegistry::default();
    let ingest2 = IngestService::start(
        db2,
        rt2.clone(),
        nodes2,
        IngestConfig {
            flush_interval_ms: 60_000, // hold pending until explicit flush
            early_flush_batches: 100,
            early_flush_bytes: 10 * 1024 * 1024,
            max_pending_batches: 2,
            max_pending_bytes: 1024 * 1024,
            clock: Arc::new(move || base_ts + 10_000),
            ..IngestConfig::default()
        },
    );
    let s2 = vec![0xD1; 16];
    let mk_seq = |seq: u64| TelemetryFrame {
        session_id: s2.clone(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: base_ts + (seq as i64) * 100,
                samples: (0..4)
                    .map(|k| MetricSample {
                        collected_at_ms: base_ts + (seq as i64) * 1000 + k * 10,
                        metric_id: "sys.cpu.utilization".into(),
                        unit: MetricUnit::Percent as i32,
                        kind: MetricKind::Gauge as i32,
                        labels: vec![lbl("cpu", "total")],
                        covered_duration_ms: Some(10),
                        quality: DataQuality::Ok as i32,
                        coverage: CoverageState::Full as i32,
                        value: Some(Value::GaugeValue(10.0)),
                    })
                    .collect(),
                topologies: vec![],
            }),
        })),
    };

    let rx1 = match ingest2.enqueue_frame("n-budget", mk_seq(1)).unwrap() {
        EnqueueOutcome::PendingCommit(rx) => rx,
        _ => panic!("expected pending"),
    };
    let rx2 = match ingest2.enqueue_frame("n-budget", mk_seq(2)).unwrap() {
        EnqueueOutcome::PendingCommit(rx) => rx,
        _ => panic!("expected pending"),
    };
    // Duplicate in-flight seq=2 must NOT consume budget or early-ACK!
    let rx2_dup = match ingest2.enqueue_frame("n-budget", mk_seq(2)).unwrap() {
        EnqueueOutcome::PendingCommit(rx) => rx,
        _ => panic!("expected pending waiter for in-flight duplicate"),
    };
    // 3rd distinct batch exceeds max_pending_batches=2!
    match ingest2.enqueue_frame("n-budget", mk_seq(3)) {
        Err(IngestError::PendingBudgetExceeded { .. }) => {}
        Ok(_) => panic!("expected PendingBudgetExceeded"),
        Err(e) => panic!("unexpected err: {e}"),
    }
    assert!(ingest2.health().budget_rejections >= 1);
    // Realtime ring stays strictly bounded (<= max_points_per_series=3, <= max_total_points=5)
    assert!(rt2.total_points() <= 3);

    // Flush commits batches 1 & 2 and releases all 3 waiters (including in-flight dup)
    ingest2.flush_now().await.unwrap();
    assert_eq!(rx1.await.unwrap().unwrap(), 2);
    assert_eq!(rx2.await.unwrap().unwrap(), 2);
    assert_eq!(rx2_dup.await.unwrap().unwrap(), 2);
    ingest2.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir2);
}

#[tokio::test]
async fn live_frames_bypass_ack_and_history_and_stay_separate_from_aggregates() {
    let now = 1_700_000_010_000;
    let hub = spawn_test_hub(
        "live",
        "router",
        IngestConfig {
            clock: Arc::new(move || now),
            flush_interval_ms: 50,
            ..IngestConfig::default()
        },
        RealtimeStore::default(),
    )
    .await;
    let channel = Channel::from_shared(hub.url.clone())
        .unwrap()
        .connect()
        .await
        .unwrap();
    let mut client = AgentGrpcClient::new(channel, "router", Some(hub.token.clone()));
    let session = vec![8; 16];
    let (_control, _events, conn, _) = handshake(&mut client, "router", session.clone()).await;
    let (tx, rx) = mpsc::channel(16);
    let mut acks = client.open_telemetry_stream(&conn, rx).await.unwrap();
    let sample = |time, value, duration, cpu| MetricSample {
        collected_at_ms: time,
        metric_id: "sys.cpu.utilization".into(),
        labels: vec![lbl("cpu", cpu)],
        unit: MetricUnit::Percent as i32,
        kind: MetricKind::Gauge as i32,
        covered_duration_ms: Some(duration),
        value: Some(Value::GaugeValue(value)),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
    };
    for i in 0..30 {
        let time = now - 29_000 + i * 1000;
        tx.send(TelemetryFrame {
            session_id: session.clone(),
            body: Some(TelBody::Realtime(MetricBatch {
                samples: vec![
                    sample(time, i as f64, 1000, "total"),
                    sample(time, 42., 1000, "cpu0"),
                ],
                ..Default::default()
            })),
        })
        .await
        .unwrap();
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(250), acks.message())
            .await
            .is_err()
    );
    assert_eq!(hub.realtime.total_points(), 30);
    assert_eq!(hub.ingest.health().pending_batches, 0);
    assert_eq!(hub.ingest.health().committed_batches, 0);
    assert!(hub
        .db
        .query_metrics_10s("router", "sys.cpu.utilization", None, 0, now + 1)
        .unwrap()
        .is_empty());
    tx.send(TelemetryFrame {
        session_id: session.clone(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq: 1,
            batch: Some(MetricBatch {
                history_only: true,
                samples: vec![sample(now, 14.5, 30_000, "total")],
                ..Default::default()
            }),
        })),
    })
    .await
    .unwrap();
    assert_eq!(acks.message().await.unwrap().unwrap().acked_seq, 1);
    let rows = hub
        .db
        .query_metrics_10s("router", "sys.cpu.utilization", None, 0, now + 1)
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].weighted_mean(), Some(14.5));
    assert_eq!(rows[0].covered_duration_ms, 30_000);
    assert_eq!(
        hub.realtime
            .latest_for_node("router")
            .values()
            .next()
            .unwrap()
            .value,
        Some(29.)
    );
}

#[test]
fn realtime_at_capacity_evicts_only_when_a_new_point_needs_room() {
    let store = RealtimeStore::new(2, 3);
    let put = |metric: &str, ts, commit| {
        let sample = MetricSample {
            metric_id: metric.into(),
            collected_at_ms: ts,
            value: Some(Value::GaugeValue(ts as f64)),
            ..Default::default()
        };
        store.stage_samples("node", &[sample], commit, 10);
    };
    put("other", 1, 0);
    put("busy", 2, 0);
    put("busy", 3, 0);
    put("busy", 3, 1); // History must not displace a live point or evict another metric.
    put("busy", 4, 0); // This series already evicts its own oldest point.
    assert_eq!(store.total_points(), 3);
    assert_eq!(store.series_points("node", "other", "{}").len(), 1);
    put("late", 0, 0); // Older than the entire cache.
    assert!(store.series_points("node", "late", "{}").is_empty());
    put("new", 5, 0);
    assert!(store.series_points("node", "other", "{}").is_empty());
    assert_eq!(store.total_points(), 3);
}
