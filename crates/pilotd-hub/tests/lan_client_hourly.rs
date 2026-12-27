use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use pilotd_hub::api::{build_router, WebState};
use pilotd_hub::auth::{LoginRateLimiter, SessionStore, StreamRegistry, TokenStore};
use pilotd_hub::ingest::aggregate::{QUALITY_FLAG_GAP, QUALITY_FLAG_PARTIAL};
use pilotd_hub::ingest::{EnqueueOutcome, IngestConfig, IngestService};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::{LeaseConfig, LeaseManager, RealtimeStore};
use pilotd_hub::storage::lan_client_hourly::{
    aggregate_lan_client_sample, bucket_start_1h, query_lan_client_ranking, BUCKET_1H_MS,
    RETENTION_30D_MS,
};
use pilotd_hub::storage::rollup::run_retention_cleanup_once;
use pilotd_hub::storage::HubDb;
use pilotd_hub::version::BuildInfo;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    CoverageState, DataQuality, Label, MetricBatch, MetricBatchFrame, MetricKind, MetricSample,
    MetricUnit, ObservationPoint, TelemetryFrame, TrafficDelta, TrafficDirection, TrafficSource,
};
use rusqlite::Connection;
use serde_json::Value as JsonValue;
use tower::ServiceExt;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pilotd-i28-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lbl(k: &str, v: &str) -> Label {
    Label {
        key: k.to_string(),
        value: v.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_lan_sample(
    collected_at_ms: i64,
    covered_ms: u64,
    dir: &str,
    scope: &str,
    ip: &str,
    mac: &str,
    hostname: &str,
    evidence: &str,
    policy: &str,
    source: &str,
    bytes: u64,
    quality: DataQuality,
    coverage: CoverageState,
) -> MetricSample {
    let metric_id = if dir == "upload" {
        "lan_clients.upload_bytes_delta"
    } else {
        "lan_clients.download_bytes_delta"
    };
    MetricSample {
        collected_at_ms,
        metric_id: metric_id.to_string(),
        unit: MetricUnit::Bytes as i32,
        kind: MetricKind::CounterDelta as i32,
        labels: vec![
            lbl("scope", scope),
            lbl("ip", ip),
            lbl("mac", mac),
            lbl("hostname", hostname),
            lbl("evidence", evidence),
            lbl("policy", policy),
            lbl("source", source),
        ],
        covered_duration_ms: Some(covered_ms),
        quality: quality as i32,
        coverage: coverage as i32,
        value: Some(Value::CounterDelta(bytes)),
    }
}

fn make_frame(session_id: &[u8], seq: u64, samples: Vec<MetricSample>) -> TelemetryFrame {
    TelemetryFrame {
        session_id: session_id.to_vec(),
        body: Some(TelBody::Batch(MetricBatchFrame {
            seq,
            batch: Some(MetricBatch {
                history_only: false,
                peer_windows: Vec::new(),
                created_at_ms: samples.first().map(|s| s.collected_at_ms).unwrap_or(0),
                samples,
                topologies: Vec::new(),
            }),
        })),
    }
}

#[test]
fn migration_works_on_existing_pre_0005_db() {
    let tmp = TestDir::new("migration");
    let db_path = tmp.path().join("hub.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                version TEXT PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO schema_migrations (version) VALUES
                ('0001_node_tokens'),
                ('0002_metrics_10s_and_ingest'),
                ('0003_node_configs'),
                ('0004_downsampling_tiers');",
        )
        .unwrap();
        conn.execute_batch(include_str!("../migrations/0001_node_tokens.sql"))
            .unwrap();
        conn.execute_batch(include_str!(
            "../migrations/0002_metrics_10s_and_ingest.sql"
        ))
        .unwrap();
        conn.execute_batch(include_str!("../migrations/0003_node_configs.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../migrations/0004_downsampling_tiers.sql"))
            .unwrap();
    }

    let db = HubDb::open(&db_path, "NORMAL").unwrap();
    let has_table: bool = db
        .with_read_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lan_client_hourly')",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(has_table);
}

#[test]
fn cross_hour_split_conservation_and_source_filtering() {
    let mut map = BTreeMap::new();
    let hour_boundary = 1_760_004_000_000_i64 / BUCKET_1H_MS * BUCKET_1H_MS;
    // Sample ends 2s after UTC hour boundary covering 10s (8s in prev hour, 2s in next hour).
    let s_cross = make_lan_sample(
        hour_boundary + 2_000,
        10_000,
        "upload",
        "br-lan",
        "10.0.0.10",
        "aa:bb:cc:dd:ee:01",
        "laptop",
        "neighbor+dhcp",
        "0x10",
        "ebpf_tc_lan",
        10_003,
        DataQuality::Ok,
        CoverageState::Full,
    );
    assert!(aggregate_lan_client_sample(&mut map, "r1", &s_cross));

    // Reject non-eBPF or non-LAN sources.
    let s_conntrack = make_lan_sample(
        hour_boundary + 2_000,
        5_000,
        "upload",
        "br-lan",
        "10.0.0.10",
        "aa:bb:cc:dd:ee:01",
        "laptop",
        "neighbor+dhcp",
        "0x10",
        "conntrack",
        999_999,
        DataQuality::Ok,
        CoverageState::Full,
    );
    assert!(!aggregate_lan_client_sample(&mut map, "r1", &s_conntrack));

    let s_wan_td = MetricSample {
        collected_at_ms: hour_boundary + 2_000,
        metric_id: "ebpf.tc.traffic_bytes".into(),
        unit: MetricUnit::Bytes as i32,
        kind: MetricKind::TrafficDelta as i32,
        labels: vec![],
        covered_duration_ms: Some(5_000),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
        value: Some(Value::TrafficDelta(TrafficDelta {
            source: TrafficSource::EbpfTc as i32,
            observation_point: ObservationPoint::WanEgress as i32,
            direction: TrafficDirection::Upload as i32,
            byte_basis: 0,
            client_ip: vec![10, 0, 0, 10],
            client_mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01],
            fwmark: Some(0x10),
            ctmark: None,
            cgroup_path: String::new(),
            domain: String::new(),
            bytes_delta: 888_888,
            packets_delta: 10,
            iface: "eth0".into(),
            vlan_tagged: false,
        })),
    };
    assert!(!aggregate_lan_client_sample(&mut map, "r1", &s_wan_td));

    // Accept valid LAN TrafficDelta.
    let s_lan_td = MetricSample {
        collected_at_ms: hour_boundary + 5_000,
        metric_id: "ebpf.tc.traffic_bytes".into(),
        unit: MetricUnit::Bytes as i32,
        kind: MetricKind::TrafficDelta as i32,
        labels: vec![lbl("scope", "br-lan"), lbl("hostname", "phone")],
        covered_duration_ms: Some(5_000),
        quality: DataQuality::Ok as i32,
        coverage: CoverageState::Full as i32,
        value: Some(Value::TrafficDelta(TrafficDelta {
            source: TrafficSource::EbpfTc as i32,
            observation_point: ObservationPoint::LanEgress as i32,
            direction: TrafficDirection::Download as i32,
            byte_basis: 0,
            client_ip: vec![10, 0, 0, 20],
            client_mac: vec![0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x02],
            fwmark: None,
            ctmark: None,
            cgroup_path: String::new(),
            domain: String::new(),
            bytes_delta: 500,
            packets_delta: 4,
            iface: "br-lan".into(),
            vlan_tagged: false,
        })),
    };
    let mut raw = s_lan_td.clone();
    raw.labels = vec![lbl("iface", "br-lan")];
    assert!(!aggregate_lan_client_sample(&mut map, "r1", &raw));
    assert!(aggregate_lan_client_sample(&mut map, "r1", &s_lan_td));

    // Verify exact cross-hour byte conservation for s_cross.
    let mut prev_bytes = 0u64;
    let mut next_bytes = 0u64;
    let mut prev_dur = 0u64;
    let mut next_dur = 0u64;
    for (k, v) in &map {
        if k.ip == "10.0.0.10" {
            if k.bucket_start_ms == hour_boundary - BUCKET_1H_MS {
                prev_bytes += v.bytes_delta;
                prev_dur += v.covered_duration_ms;
            } else if k.bucket_start_ms == hour_boundary {
                next_bytes += v.bytes_delta;
                next_dur += v.covered_duration_ms;
            } else {
                panic!("unexpected bucket {}", k.bucket_start_ms);
            }
        } else if k.ip == "10.0.0.20" {
            assert_eq!(v.bytes_delta, 500);
            assert!(v.quality_flags & QUALITY_FLAG_PARTIAL != 0);
        }
    }
    assert_eq!(prev_dur, 8_000);
    assert_eq!(next_dur, 2_000);
    assert_eq!(prev_bytes + next_bytes, 10_003);
    assert_eq!(prev_bytes, 8_002);
    assert_eq!(next_bytes, 2_001);
}

#[tokio::test]
async fn ingest_idempotency_cardinality_retention_and_rest_no_lease() {
    let tmp = TestDir::new("ingest");
    let db = HubDb::open(&tmp.path().join("hub.db"), "NORMAL").unwrap();
    let base_now = bucket_start_1h(1_760_000_000_000_i64) + 1_800_000;
    let clock_val = Arc::new(AtomicI64::new(base_now + 2 * BUCKET_1H_MS));
    let clock_ref = clock_val.clone();

    let realtime = RealtimeStore::default();
    let nodes = NodeRegistry::default();
    let leases = LeaseManager::new(LeaseConfig::default(), nodes.clone(), realtime.clone());
    let ingest = IngestService::start(
        db.clone(),
        realtime.clone(),
        nodes.clone(),
        IngestConfig {
            flush_interval_ms: 50,
            retention: pilotd_hub::config::StorageConfig {
                retention_10s_hours: 1,
                ..Default::default()
            }
            .history_retention()
            .unwrap(),
            lan_client_max_dims_per_node_hour: 2,
            clock: Arc::new(move || clock_ref.load(Ordering::SeqCst)),
            ..IngestConfig::default()
        },
    );

    let sid = vec![7u8; 16];
    // Batch 1: DHCP identity A on 10.0.0.10 + gap marker + unknown identity + conntrack (must be ignored).
    let mut f1 = make_frame(
        &sid,
        1,
        vec![
            make_lan_sample(
                base_now - 60_000,
                10_000,
                "upload",
                "br-lan",
                "10.0.0.10",
                "aa:bb:cc:00:00:01",
                "host-a",
                "neighbor+dhcp",
                "0x1",
                "ebpf_tc_lan",
                1_000,
                DataQuality::Ok,
                CoverageState::Full,
            ),
            make_lan_sample(
                base_now - 50_000,
                10_000,
                "download",
                "br-lan",
                "10.0.0.10",
                "aa:bb:cc:00:00:01",
                "host-a",
                "neighbor+dhcp",
                "0x1",
                "ebpf_tc_lan",
                2_000,
                DataQuality::Ok,
                CoverageState::Full,
            ),
            make_lan_sample(
                base_now - 40_000,
                5_000,
                "upload",
                "br-lan",
                "10.0.0.10",
                "aa:bb:cc:00:00:01",
                "host-a",
                "neighbor+dhcp",
                "0x1",
                "conntrack",
                999_999,
                DataQuality::Ok,
                CoverageState::Full,
            ),
            MetricSample {
                collected_at_ms: base_now - 30_000,
                metric_id: "lan_clients.upload_bytes_delta".into(),
                unit: MetricUnit::Bytes as i32,
                kind: MetricKind::CounterDelta as i32,
                labels: vec![
                    lbl("scope", "br-lan"),
                    lbl("ip", "10.0.0.10"),
                    lbl("mac", "aa:bb:cc:00:00:01"),
                    lbl("hostname", "host-a"),
                    lbl("evidence", "neighbor+dhcp"),
                    lbl("policy", "0x1"),
                    lbl("source", "ebpf_tc_lan"),
                ],
                covered_duration_ms: Some(5_000),
                quality: DataQuality::Gap as i32,
                coverage: CoverageState::Partial as i32,
                value: None,
            },
        ],
    );
    if let Some(TelBody::Batch(frame)) = &mut f1.body {
        frame
            .batch
            .as_mut()
            .unwrap()
            .peer_windows
            .push(pilotd_proto::v1::LanPeerWindow {
                scope: "br-lan".into(),
                collected_at_ms: base_now,
                duration_ms: 5000,
                parts: 1,
                rows: vec![pilotd_proto::v1::LanPeerDelta {
                    ip: "10.0.0.10".into(),
                    peer: "192.0.2.1".into(),
                    upload: 730,
                    download: 120,
                    ..Default::default()
                }],
                ..Default::default()
            });
    }
    let EnqueueOutcome::PendingCommit(rx1) = ingest.enqueue_frame("router-1", f1.clone()).unwrap()
    else {
        panic!("expected pending commit for seq 1");
    };
    ingest.flush_now().await.unwrap();
    assert_eq!(rx1.await.unwrap().unwrap(), 1);

    // Replay seq 1 (simulate lost ACK): must return AlreadyAcked(1) and NOT double-count.
    match ingest.enqueue_frame("router-1", f1).unwrap() {
        EnqueueOutcome::AlreadyAcked(seq) => assert_eq!(seq, 1),
        _ => panic!("expected AlreadyAcked on replay"),
    }

    // Batch 2: DHCP reassignment of 10.0.0.10 to host-b (new identity) -> triggers overflow
    // because max_dims_per_node_hour = 2 and (upload, host-a) + (download, host-a) already occupy 2 slots.
    // Also includes an expired sample (> 24h) that must be dropped & counted.
    let f2 = make_frame(
        &sid,
        2,
        vec![
            make_lan_sample(
                base_now - 20_000,
                10_000,
                "upload",
                "br-lan",
                "10.0.0.10",
                "aa:bb:cc:00:00:02",
                "host-b",
                "neighbor+dhcp",
                "0x2",
                "ebpf_tc_lan",
                500,
                DataQuality::Ok,
                CoverageState::Full,
            ),
            make_lan_sample(
                base_now - 25 * BUCKET_1H_MS,
                10_000,
                "upload",
                "br-lan",
                "10.0.0.99",
                "aa:bb:cc:00:00:99",
                "expired",
                "neighbor+dhcp",
                "0x9",
                "ebpf_tc_lan",
                777,
                DataQuality::Ok,
                CoverageState::Full,
            ),
        ],
    );
    let EnqueueOutcome::PendingCommit(rx2) = ingest.enqueue_frame("router-1", f2).unwrap() else {
        panic!("expected pending commit for seq 2");
    };
    ingest.flush_now().await.unwrap();
    assert_eq!(rx2.await.unwrap().unwrap(), 2);

    // Updating existing key (host-a upload) must NOT trigger overflow.
    let f3 = make_frame(
        &sid,
        3,
        vec![make_lan_sample(
            base_now - 10_000,
            10_000,
            "upload",
            "br-lan",
            "10.0.0.10",
            "aa:bb:cc:00:00:01",
            "host-a",
            "neighbor+dhcp",
            "0x1",
            "ebpf_tc_lan",
            400,
            DataQuality::Ok,
            CoverageState::Full,
        )],
    );
    let EnqueueOutcome::PendingCommit(rx3) = ingest.enqueue_frame("router-1", f3).unwrap() else {
        panic!("expected pending commit for seq 3");
    };
    ingest.flush_now().await.unwrap();
    assert_eq!(rx3.await.unwrap().unwrap(), 3);

    // All seven samples exceed trend retention. Six are still eligible for hourly processing.
    let (acked, expired): (i64, i64) = db
        .with_read_conn(|conn| {
            conn.query_row(
                "SELECT acked_seq, dropped_expired_samples FROM ingest_sessions WHERE node_id='router-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(acked, 3);
    assert_eq!(expired, 7);

    // Check ranking reconciliation against SQL.
    let rank = query_lan_client_ranking(
        &db,
        "router-1",
        base_now - RETENTION_30D_MS,
        base_now + BUCKET_1H_MS,
        None,
        50,
    )
    .unwrap();
    assert!(rank.truncated);
    assert_eq!(rank.merged_rows, 1);
    assert_eq!(rank.merged_bytes, 500);
    assert_eq!(rank.clients.len(), 2);
    assert_eq!(rank.clients[0].hostname, "host-a");
    assert_eq!(rank.clients[0].upload_bytes, 1_400);
    assert_eq!(rank.clients[0].download_bytes, 2_000);
    assert_eq!(rank.clients[0].total_bytes, 3_400);
    assert!(rank.clients[0].quality_flags & QUALITY_FLAG_GAP != 0);
    assert!(rank.clients[1].is_overflow);
    assert_eq!(rank.clients[1].upload_bytes, 500);
    let sql_total: i64 = db
        .with_read_conn(|conn| {
            conn.query_row(
                "SELECT SUM(bytes_delta) FROM lan_client_hourly WHERE node_id='router-1'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(sql_total, 3_900);
    let observed: u64 = db
        .with_read_conn(|c| {
            c.query_row(
                "SELECT SUM(up+down) FROM lan_peer_buckets WHERE step=60000",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(observed, 850, "replay must not add traffic twice");

    // REST check: 401 without session, 200 with session, and ZERO leases emitted.
    let sessions = SessionStore::new(3600);
    let created = sessions.create().unwrap();
    let sess_id = created.session_id;
    let app = build_router(WebState {
        build: BuildInfo {
            service: "pilotd-hub",
            version: "0.1.0",
            git_sha: "test",
            dirty: false,
            build_time: "now",
            protocol_version: 1,
        },
        db: db.clone(),
        sessions,
        rate_limiter: LoginRateLimiter::new(5),
        tokens: TokenStore::new(db.clone(), StreamRegistry::default()),
        ingest: ingest.clone(),
        realtime,
        leases: leases.clone(),
        nodes,
        public_https: false,
        trusted_origins: vec![],
        ws_max_pending_bytes: 1024 * 1024,
        ws_slow_timeout: Duration::from_secs(5),
    });

    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/nodes/router-1/lan_clients/history")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let uri = format!(
        "/api/v1/nodes/router-1/lan_clients/history?start_ms={}&end_ms={}",
        base_now - RETENTION_30D_MS,
        base_now + BUCKET_1H_MS
    );
    let resp = app
        .oneshot(
            Request::builder()
                .uri(&uri)
                .header(header::COOKIE, format!("pilotd_session={sess_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json: JsonValue = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["truncated"], true);
    assert_eq!(json["merged_rows"], 1);
    assert_eq!(json["clients"][0]["total_bytes"], 3_400);
    assert_eq!(json["policies"][0]["policy"], "0x1");
    assert!(leases.active_for_node("router-1").is_empty());

    // Advance clock past 30d retention and verify cleanup deletes hourly + meta rows.
    let after_30d = base_now + RETENTION_30D_MS + 2 * BUCKET_1H_MS;
    let rep = run_retention_cleanup_once(&db, after_30d, 100).unwrap();
    assert!(rep.deleted_lan_client_hourly >= 3);
    let remaining: i64 = db
        .with_read_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM lan_client_hourly", [], |r| r.get(0))
        })
        .unwrap();
    assert_eq!(remaining, 0);
    let remaining_meta: i64 = db
        .with_read_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM lan_client_hourly_meta", [], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(remaining_meta, 0);

    ingest.shutdown().await;
}
