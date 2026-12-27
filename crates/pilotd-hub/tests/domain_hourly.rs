use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use pilotd_hub::api::{build_router, WebState};
use pilotd_hub::auth::{LoginRateLimiter, SessionStore, StreamRegistry, TokenStore};
use pilotd_hub::ingest::aggregate::{QUALITY_FLAG_ESTIMATED, QUALITY_FLAG_GAP};
use pilotd_hub::ingest::{EnqueueOutcome, IngestConfig, IngestService};
use pilotd_hub::node::NodeRegistry;
use pilotd_hub::realtime::{LeaseConfig, LeaseManager, RealtimeStore};
use pilotd_hub::storage::domain_hourly::{
    aggregate_domain_sample, bucket_start_1h, compute_coverage_ratio, query_domain_history,
    BUCKET_1H_MS, RETENTION_30D_MS,
};
use pilotd_hub::storage::HubDb;
use pilotd_hub::version::BuildInfo;
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::telemetry_frame::Body as TelBody;
use pilotd_proto::v1::{
    CoverageState, DataQuality, Label, MetricBatch, MetricBatchFrame, MetricKind, MetricSample,
    MetricUnit, TelemetryFrame,
};
use rusqlite::Connection;
use serde_json::Value as JsonValue;
use tower::ServiceExt;

struct TestDir(PathBuf);

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("pilotd-i31-{name}-{}", std::process::id()));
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
fn make_domain_sample(
    collected_at_ms: i64,
    covered_ms: u64,
    scope: &str,
    obs: &str,
    dir: &str,
    domain: &str,
    evidence: &str,
    source: &str,
    metering_cov: &str,
    bytes: u64,
    quality: DataQuality,
) -> MetricSample {
    MetricSample {
        collected_at_ms,
        metric_id: "domain_attr.traffic_bytes_delta".into(),
        unit: MetricUnit::Bytes as i32,
        kind: MetricKind::CounterDelta as i32,
        labels: vec![
            lbl("scope", scope),
            lbl("obs", obs),
            lbl("direction", dir),
            lbl("domain", domain),
            lbl("evidence", evidence),
            lbl("source", source),
            lbl("metering_coverage", metering_cov),
        ],
        covered_duration_ms: Some(covered_ms),
        quality: quality as i32,
        coverage: if metering_cov == "full" {
            CoverageState::Full as i32
        } else {
            CoverageState::Partial as i32
        },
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
fn migration_0006_upgrades_pre_0006_db() {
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
                ('0004_downsampling_tiers'),
                ('0005_lan_client_hourly');",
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
        conn.execute_batch(include_str!("../migrations/0005_lan_client_hourly.sql"))
            .unwrap();
    }

    let db = HubDb::open(&db_path, "NORMAL").unwrap();
    let has_table: bool = db
        .with_read_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='domain_hourly')",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(has_table);
}

#[test]
fn cross_hour_conservation_zero_denom_and_source_filter() {
    assert_eq!(compute_coverage_ratio(0, 0), None);
    assert_eq!(compute_coverage_ratio(75, 100), Some(0.75));

    let mut map = BTreeMap::new();
    let h = 1_760_004_000_000_i64 / BUCKET_1H_MS * BUCKET_1H_MS;
    let s = make_domain_sample(
        h + 3_000,
        10_000,
        "br-lan",
        "lan_ingress",
        "upload",
        "example.com",
        "tls_sni",
        "ebpf_tc_domain",
        "full",
        10_007,
        DataQuality::Ok,
    );
    assert!(aggregate_domain_sample(&mut map, "r1", &s));

    // Reject non-eBPF source.
    let bad = make_domain_sample(
        h + 3_000,
        10_000,
        "br-lan",
        "lan_ingress",
        "upload",
        "bad.example",
        "none",
        "conntrack",
        "full",
        999_999,
        DataQuality::Ok,
    );
    assert!(!aggregate_domain_sample(&mut map, "r1", &bad));

    let total: u64 = map.values().map(|v| v.bytes_delta).sum();
    assert_eq!(total, 10_007);
    let prev = map
        .iter()
        .find(|(k, _)| k.bucket_start_ms == h - BUCKET_1H_MS)
        .unwrap()
        .1
        .bytes_delta;
    let next = map
        .iter()
        .find(|(k, _)| k.bucket_start_ms == h)
        .unwrap()
        .1
        .bytes_delta;
    assert_eq!(prev, 7_005);
    assert_eq!(next, 3_002);
}

#[tokio::test]
async fn idempotency_coverage_formula_cardinality_cap_retention_and_rest() {
    let tmp = TestDir::new("ingest");
    let db = HubDb::open(&tmp.path().join("hub.db"), "NORMAL").unwrap();
    let base_now = bucket_start_1h(1_760_000_000_000_i64) + 1_800_000;
    let clock_val = Arc::new(AtomicI64::new(base_now));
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
            domain_max_dims_per_node_hour: 2,
            clock: Arc::new(move || clock_ref.load(Ordering::SeqCst)),
            ..IngestConfig::default()
        },
    );

    let sid = vec![9u8; 16];
    // Batch 1: alpha (500), beta (200), unknown (300) + gap marker.
    // Total observed = 1000, attributed (recognized incl. other) = 700 -> coverage = 0.7.
    let f1 = make_frame(
        &sid,
        1,
        vec![
            make_domain_sample(
                base_now - 60_000,
                10_000,
                "br-lan",
                "lan_ingress",
                "upload",
                "alpha.test",
                "tls_sni",
                "ebpf_tc_domain",
                "full",
                500,
                DataQuality::Ok,
            ),
            make_domain_sample(
                base_now - 50_000,
                10_000,
                "br-lan",
                "lan_ingress",
                "upload",
                "beta.test",
                "dns_answer",
                "ebpf_tc_domain",
                "full",
                200,
                DataQuality::Ok,
            ),
            make_domain_sample(
                base_now - 40_000,
                10_000,
                "br-lan",
                "lan_ingress",
                "upload",
                "unknown",
                "ech",
                "ebpf_tc_domain",
                "partial",
                300,
                DataQuality::Partial,
            ),
            MetricSample {
                collected_at_ms: base_now - 30_000,
                metric_id: "domain_attr.traffic_bytes_delta".into(),
                unit: MetricUnit::Bytes as i32,
                kind: MetricKind::CounterDelta as i32,
                labels: vec![
                    lbl("scope", "br-lan"),
                    lbl("obs", "lan_ingress"),
                    lbl("direction", "upload"),
                    lbl("domain", "alpha.test"),
                    lbl("evidence", "tls_sni"),
                    lbl("source", "ebpf_tc_domain"),
                    lbl("metering_coverage", "full"),
                ],
                covered_duration_ms: Some(5_000),
                quality: DataQuality::Gap as i32,
                coverage: CoverageState::Partial as i32,
                value: None,
            },
        ],
    );
    let EnqueueOutcome::PendingCommit(rx1) = ingest.enqueue_frame("r1", f1.clone()).unwrap() else {
        panic!("expected pending commit");
    };
    ingest.flush_now().await.unwrap();
    assert_eq!(rx1.await.unwrap().unwrap(), 1);

    // Replay seq 1 (ACK loss) -> AlreadyAcked, zero double counting.
    assert!(matches!(
        ingest.enqueue_frame("r1", f1).unwrap(),
        EnqueueOutcome::AlreadyAcked(1)
    ));

    // Batch 2: third recognized domain gamma.test exceeds cap (2) -> folded into `other` (estimated=true).
    // Note: `other` counts as attributed! So observed = 1250, attributed = 950 (500+200+250), unknown = 300.
    // Coverage = 950 / 1250 = 0.76.
    let f2 = make_frame(
        &sid,
        2,
        vec![make_domain_sample(
            base_now - 20_000,
            10_000,
            "br-lan",
            "lan_ingress",
            "upload",
            "gamma.test",
            "tls_sni",
            "ebpf_tc_domain",
            "full",
            250,
            DataQuality::Ok,
        )],
    );
    let EnqueueOutcome::PendingCommit(rx2) = ingest.enqueue_frame("r1", f2).unwrap() else {
        panic!("expected pending commit");
    };
    ingest.flush_now().await.unwrap();
    assert_eq!(rx2.await.unwrap().unwrap(), 2);

    let res = query_domain_history(
        &db,
        "r1",
        base_now - RETENTION_30D_MS,
        base_now + BUCKET_1H_MS,
        Some("lan_ingress"),
        None,
        50,
    )
    .unwrap();
    assert!(res.truncated);
    assert!(res.estimated);
    assert_eq!(res.merged_rows, 1);
    assert_eq!(res.merged_bytes, 250);
    assert_eq!(res.coverage_by_obs.len(), 1);
    let cov = &res.coverage_by_obs[0];
    assert_eq!(cov.observed_bytes, 1_250);
    assert_eq!(cov.attributed_bytes, 950);
    assert_eq!(cov.other_bytes, 250);
    assert_eq!(cov.unknown_bytes, 300);
    assert!((cov.attribution_coverage_ratio.unwrap() - 0.76).abs() < 1e-9);
    assert_eq!(cov.metering_coverage, "partial"); // distinct from attribution coverage!
    assert!(cov.quality_flags & QUALITY_FLAG_GAP != 0);
    assert!(cov.quality_flags & QUALITY_FLAG_ESTIMATED != 0);

    // REST check: 401 without session, 200 with session, zero boost leases.
    let sessions = SessionStore::new(3600);
    let sess_id = sessions.create().unwrap().session_id;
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
                .uri("/api/v1/nodes/r1/domains/history")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let uri = format!(
        "/api/v1/nodes/r1/domains/history?start_ms={}&end_ms={}&obs=lan_ingress",
        base_now - RETENTION_30D_MS,
        base_now + BUCKET_1H_MS
    );
    let resp = app
        .clone()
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
    assert_eq!(json["estimated"], true);
    assert_eq!(json["coverage_by_obs"][0]["observed_bytes"], 1_250);
    assert_eq!(json["coverage_by_obs"][0]["attributed_bytes"], 950);
    assert_eq!(json["coverage_by_obs"][0]["unknown_bytes"], 300);
    assert_eq!(json["coverage_by_obs"][0]["metering_coverage"], "partial");
    assert!(leases.active_for_node("r1").is_empty());

    // Direction filter isolates upload vs empty egress (no fabricated zero coverage).
    let up_uri = format!(
        "/api/v1/nodes/r1/domains/history?start_ms={}&end_ms={}&obs=lan_ingress&direction=upload",
        base_now - RETENTION_30D_MS,
        base_now + BUCKET_1H_MS
    );
    let up_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&up_uri)
                .header(header::COOKIE, format!("pilotd_session={sess_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::OK);
    let up_json: JsonValue = serde_json::from_slice(
        &axum::body::to_bytes(up_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(up_json["domains"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["direction"] == "upload"));

    let empty_uri = format!(
        "/api/v1/nodes/r1/domains/history?start_ms={}&end_ms={}&obs=lan_ingress&direction=egress",
        base_now - RETENTION_30D_MS,
        base_now + BUCKET_1H_MS
    );
    let empty_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&empty_uri)
                .header(header::COOKIE, format!("pilotd_session={sess_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_resp.status(), StatusCode::OK);
    let empty_json: JsonValue = serde_json::from_slice(
        &axum::body::to_bytes(empty_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(empty_json["domains"].as_array().unwrap().is_empty());
    assert!(empty_json["coverage_by_obs"].as_array().unwrap().is_empty());

    // Live domains endpoint: 401 without session, 200 with session, zero boost leases.
    let live_unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/nodes/r1/domains")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(live_unauth.status(), StatusCode::UNAUTHORIZED);

    let live_resp = app
        .oneshot(
            Request::builder()
                .uri("/api/v1/nodes/r1/domains?obs=lan_ingress&direction=upload")
                .header(header::COOKIE, format!("pilotd_session={sess_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(live_resp.status(), StatusCode::OK);
    let live_json: JsonValue = serde_json::from_slice(
        &axum::body::to_bytes(live_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(live_json["node_id"], "r1");
    assert_eq!(live_json["estimated"], false);
    assert_eq!(
        live_json["coverage_by_obs"][0]["metering_coverage"],
        "partial"
    );
    assert_eq!(live_json["coverage_by_obs"][0]["observed_bytes"], 1_250);
    assert_eq!(live_json["coverage_by_obs"][0]["attributed_bytes"], 950);
    assert!(leases.active_for_node("r1").is_empty());

    // 30-day retention cleanup removes both data and meta.
    clock_val.store(
        base_now + RETENTION_30D_MS + 2 * BUCKET_1H_MS,
        Ordering::SeqCst,
    );
    let rep = ingest.cleanup_retention_now().await.unwrap();
    assert!(rep.deleted_domain_hourly >= 4);
    let rem: i64 = db
        .with_read_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM domain_hourly", [], |r| r.get(0))
        })
        .unwrap();
    assert_eq!(rem, 0);
    let rem_meta: i64 = db
        .with_read_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM domain_hourly_meta", [], |r| r.get(0))
        })
        .unwrap();
    assert_eq!(rem_meta, 0);

    ingest.shutdown().await;
}
