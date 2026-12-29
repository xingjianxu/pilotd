use std::collections::BTreeMap;
use std::path::PathBuf;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use pilotd_hub::config::{AuthConfig, HubConfig, ServerConfig, StorageConfig, DAY_MS, HOUR_MS};
use pilotd_hub::ingest::aggregate::{
    aggregate_sample, BucketDelta, BucketKey, QUALITY_FLAG_COUNTER_RESET, QUALITY_FLAG_NO_DATA,
};
use pilotd_hub::start_server;
use pilotd_hub::storage::rollup::{
    bucket_start_1h, bucket_start_5m, query_metric_history, query_tier_metrics,
    run_retention_cleanup_once, run_retention_cleanup_with_policy, run_rollup_once,
    MetricHistoryQuery, BUCKET_1H_MS, BUCKET_5M_MS, RETENTION_10S_MS, RETENTION_1H_MS,
    RETENTION_5M_MS,
};
use pilotd_hub::storage::{GapRecord, HubDb, SessionCommitUpdate};
use pilotd_proto::v1::metric_sample::Value;
use pilotd_proto::v1::{
    CoverageState, DataQuality, Label, MetricKind, MetricSample, MetricUnit, RateValue, RatioValue,
    StateValue,
};
use tokio::net::TcpStream;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pilotd-i18-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn http_get(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<&str>,
) -> (u16, Option<String>, serde_json::Value) {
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
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, set_cookie, json)
}

fn lbl(k: &str, v: &str) -> Label {
    Label {
        key: k.into(),
        value: v.into(),
    }
}

#[test]
fn rollup_mixed_intervals_late_correction_dirty_guard_and_retention() {
    let dir = temp_dir("rollup");
    let db = HubDb::open(&dir.join("pilotd.db"), "NORMAL").unwrap();
    let base_1h = 1_700_002_800_000i64; // aligned to 3_600_000
    assert_eq!(base_1h % BUCKET_1H_MS, 0);
    let sess = vec![0xAA; 16];

    let mut buckets: BTreeMap<BucketKey, BucketDelta> = BTreeMap::new();
    let samples = vec![
        // Mixed 1s, 5s, 60s CPU samples across 10s/5m/1h boundaries.
        MetricSample {
            collected_at_ms: base_1h + 1_000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(1_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(20.0)),
        },
        MetricSample {
            collected_at_ms: base_1h + 6_000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(50.0)),
        },
        // 60s rate sample crossing a 5m boundary at base_1h + 300_000 (30s in each 5m bucket!).
        MetricSample {
            collected_at_ms: base_1h + BUCKET_5M_MS + 30_000,
            metric_id: "net_if.rx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "eth0")],
            covered_duration_ms: Some(60_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RateValue(RateValue {
                value_per_sec: 100.0,
                delta: 1001,
                peak_per_sec: 150.0,
            })),
        },
        // Ratio with denominator == 0 -> loss_ppm must stay None!
        MetricSample {
            collected_at_ms: base_1h + 10_000,
            metric_id: "probe.loss".into(),
            unit: MetricUnit::Ppm as i32,
            kind: MetricKind::Ratio as i32,
            labels: vec![lbl("target", "gw")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::RatioValue(RatioValue {
                numerator: 0,
                denominator: 0,
                loss_ppm: None,
            })),
        },
        // State duration tracking.
        MetricSample {
            collected_at_ms: base_1h + 5_000,
            metric_id: "sys.systemd.unit_state".into(),
            unit: MetricUnit::State as i32,
            kind: MetricKind::State as i32,
            labels: vec![lbl("unit", "sshd")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::StateValue(StateValue {
                current_state: "active".into(),
                restart_count: 1,
                state_since_ms: base_1h,
            })),
        },
        // Counter reset flag without fabricating zero.
        MetricSample {
            collected_at_ms: base_1h + 20_000,
            metric_id: "net_if.tx_bytes_rate".into(),
            unit: MetricUnit::BytesPerSec as i32,
            kind: MetricKind::Rate as i32,
            labels: vec![lbl("iface", "eth0")],
            covered_duration_ms: Some(5_000),
            quality: DataQuality::CounterReset as i32,
            coverage: CoverageState::Partial as i32,
            value: None,
        },
    ];
    for s in &samples {
        aggregate_sample(&mut buckets, "n1", s);
    }

    db.commit_ingest_batch(
        &buckets,
        &[],
        &[SessionCommitUpdate {
            node_id: "n1".into(),
            session_id: sess.clone(),
            acked_seq: 1,
            now_ms: base_1h + 60_000,
            dropped_expired_delta: 0,
            dropped_anomaly_delta: 0,
            gap_count_delta: 0,
        }],
    )
    .unwrap();

    // Dirty guard: even if clock jumps past 24h BEFORE rollup runs, 10s rows MUST NOT be pruned!
    let past_24h = base_1h + RETENTION_10S_MS + 10_000_000;
    let rep_blocked = run_retention_cleanup_once(&db, past_24h, 5_000).unwrap();
    assert_eq!(rep_blocked.deleted_10s, 0);

    let current = base_1h + 60_000;
    let open = run_rollup_once(&db, current, 100).unwrap();
    assert_eq!((open.processed_5m, open.processed_1h), (0, 0));
    let current_rows = query_metric_history(
        &db,
        "1h",
        MetricHistoryQuery {
            node_id: "n1",
            metric_id: "sys.cpu.utilization",
            labels_json: Some(r#"{"cpu":"total"}"#),
            start_ms: base_1h,
            end_ms: base_1h + BUCKET_1H_MS,
        },
        current,
    )
    .unwrap();
    assert_eq!(current_rows.len(), 1);
    assert_eq!(current_rows[0].covered_duration_ms, 6000);
    assert_eq!(current_rows[0].weighted_mean(), Some(45.0));

    let halfway = base_1h + BUCKET_5M_MS + 60_000;
    let first_closed = run_rollup_once(&db, halfway, 100).unwrap();
    assert!(first_closed.processed_5m > 0);
    assert_eq!(first_closed.processed_1h, 0);
    let hour_with_open_tail = query_metric_history(
        &db,
        "1h",
        MetricHistoryQuery {
            node_id: "n1",
            metric_id: "net_if.rx_bytes_rate",
            labels_json: Some(r#"{"iface":"eth0"}"#),
            start_ms: base_1h,
            end_ms: base_1h + BUCKET_1H_MS,
        },
        halfway,
    )
    .unwrap();
    assert_eq!(hour_with_open_tail.len(), 1);
    assert_eq!(hour_with_open_tail[0].delta_sum, 1001);
    assert_eq!(hour_with_open_tail[0].covered_duration_ms, 60_000);

    let rr = run_rollup_once(&db, base_1h + BUCKET_1H_MS, 100).unwrap();
    assert!(rr.processed_5m > 0 && rr.processed_1h > 0);
    assert_eq!(rr.pending_after, 0);

    // Check 1h CPU weighted mean = (20*1000 + 50*5000)/6000 = 45.0, min=20, max=50.
    let cpu_1h = query_tier_metrics(
        &db,
        "1h",
        "n1",
        "sys.cpu.utilization",
        Some(r#"{"cpu":"total"}"#),
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(cpu_1h.len(), 1);
    assert!((cpu_1h[0].weighted_mean().unwrap() - 45.0).abs() < 1e-6);
    assert_eq!(
        (cpu_1h[0].min_val, cpu_1h[0].max_val),
        (Some(20.0), Some(50.0))
    );

    // Check integer delta conservation across two 5m buckets and into 1h.
    let net_5m = query_tier_metrics(
        &db,
        "5m",
        "n1",
        "net_if.rx_bytes_rate",
        Some(r#"{"iface":"eth0"}"#),
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(net_5m.len(), 2);
    assert_eq!(net_5m[0].delta_sum + net_5m[1].delta_sum, 1001);
    let net_1h = query_tier_metrics(
        &db,
        "1h",
        "n1",
        "net_if.rx_bytes_rate",
        Some(r#"{"iface":"eth0"}"#),
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(net_1h[0].delta_sum, 1001);
    assert_eq!(net_1h[0].peak_rate, Some(150.0));

    // Check ratio denominator==0 yields loss_ppm == None.
    let loss_1h = query_tier_metrics(
        &db,
        "1h",
        "n1",
        "probe.loss",
        None,
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(loss_1h[0].loss_ppm(), None);

    // Check state duration preserved.
    let st_1h = query_tier_metrics(
        &db,
        "1h",
        "n1",
        "sys.systemd.unit_state",
        None,
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(st_1h[0].last_state.as_deref(), Some("active"));
    assert_eq!(
        st_1h[0].state_durations_json.as_deref(),
        Some(r#"{"active":5000}"#)
    );

    // Check counter reset flag preserved without fabricating values.
    let tx_1h = query_tier_metrics(
        &db,
        "1h",
        "n1",
        "net_if.tx_bytes_rate",
        None,
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    assert_eq!(tx_1h[0].sample_count, 0);
    assert_ne!(
        tx_1h[0].quality_flags & (QUALITY_FLAG_COUNTER_RESET as i64),
        0
    );

    // Late backfill correction: add late CPU sample (80% for 4000ms) -> overwrites 5m & 1h cleanly!
    let mut late: BTreeMap<BucketKey, BucketDelta> = BTreeMap::new();
    aggregate_sample(
        &mut late,
        "n1",
        &MetricSample {
            collected_at_ms: base_1h + 15_000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(4_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(80.0)),
        },
    );
    db.commit_ingest_batch(&late, &[], &[]).unwrap();
    assert_eq!(bucket_start_5m(base_1h + 15_000), base_1h);
    assert_eq!(bucket_start_1h(base_1h + 15_000), base_1h);
    run_rollup_once(&db, base_1h + BUCKET_1H_MS, 100).unwrap();

    let cpu_1h_after = query_tier_metrics(
        &db,
        "1h",
        "n1",
        "sys.cpu.utilization",
        Some(r#"{"cpu":"total"}"#),
        base_1h,
        base_1h + BUCKET_1H_MS,
    )
    .unwrap();
    // (20*1000 + 50*5000 + 80*4000) / 10000 = 59.0
    assert!((cpu_1h_after[0].weighted_mean().unwrap() - 59.0).abs() < 1e-6);
    assert_eq!(cpu_1h_after[0].max_val, Some(80.0));

    // Retention cleanup: 24h deletes 10s (now that rollup finished), keeps 5m & 1h!
    let rep_24h = run_retention_cleanup_once(&db, past_24h, 5_000).unwrap();
    assert!(rep_24h.deleted_10s > 0);
    assert_eq!(rep_24h.deleted_5m, 0);
    assert_eq!(rep_24h.deleted_1h, 0);

    // 30d deletes 5m, keeps 1h.
    let rep_30d =
        run_retention_cleanup_once(&db, base_1h + RETENTION_5M_MS + 10_000_000, 5_000).unwrap();
    assert!(rep_30d.deleted_5m > 0);
    assert_eq!(rep_30d.deleted_1h, 0);

    // 365d deletes 1h.
    let rep_365d =
        run_retention_cleanup_once(&db, base_1h + RETENTION_1H_MS + 10_000_000, 5_000).unwrap();
    assert!(rep_365d.deleted_1h > 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shorter_retention_keeps_complete_rollup_sources_across_batches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hub.db");
    let db = HubDb::open(&path, "NORMAL").unwrap();
    let now = 400 * DAY_MS + 60_000;
    let short = StorageConfig {
        retention_10s_hours: 1,
        retention_5m_days: 2,
        retention_1h_days: 3,
        ..StorageConfig::default()
    }
    .history_retention()
    .unwrap();
    let old_hour = bucket_start_1h(now - 2 * DAY_MS) - HOUR_MS;
    let cutoff_parent = bucket_start_5m(now - HOUR_MS);
    let expiries = [
        bucket_start_1h(now - 3 * DAY_MS),
        bucket_start_1h(now - 4 * DAY_MS),
    ];
    db.with_conn(|conn| {
        conn.execute("INSERT INTO metric_series VALUES (1, 'node', 'metric', '{}')", [])?;
        for ts in [old_hour + BUCKET_5M_MS, cutoff_parent, cutoff_parent - 10_000] {
            conn.execute(
                "INSERT INTO metrics_10s (bucket_start_ms, series_id, unit, kind, delta_sum)
                 VALUES (?1, 1, 1, 2, 10)", [ts],
            )?;
        }
        conn.execute(
            "INSERT INTO metrics_5m (bucket_start_ms, series_id, unit, kind, delta_sum)
             VALUES (?1, 1, 1, 2, 20)", [old_hour],
        )?;
        for ts in expiries {
            conn.execute("INSERT INTO metrics_1h (bucket_start_ms, series_id, unit, kind) VALUES (?1, 1, 1, 2)", [ts])?;
        }
        conn.execute(
            "INSERT INTO rollup_dirty_buckets (tier, bucket_start_ms, series_id, marked_at_ms)
             VALUES ('5m', ?1, 1, ?2)", [old_hour + BUCKET_5M_MS, now],
        )?;
        Ok(())
    }).unwrap();

    let first = run_retention_cleanup_with_policy(&db, now, 1, short).unwrap();
    assert_eq!(
        (first.deleted_10s, first.deleted_5m, first.deleted_1h),
        (1, 0, 1)
    );
    let second = run_retention_cleanup_with_policy(&db, now, 1, short).unwrap();
    assert_eq!(
        (second.deleted_10s, second.deleted_5m, second.deleted_1h),
        (0, 0, 1)
    );
    let done = run_rollup_once(&db, now, 10).unwrap();
    assert_eq!((done.processed_5m, done.processed_1h), (1, 1));
    let hourly = query_tier_metrics(
        &db,
        "1h",
        "node",
        "metric",
        None,
        old_hour,
        old_hour + HOUR_MS,
    )
    .unwrap();
    assert_eq!(hourly[0].delta_sum, 30);
    let third = run_retention_cleanup_with_policy(&db, now + BUCKET_5M_MS, 10, short).unwrap();
    assert_eq!(
        (third.deleted_10s, third.deleted_5m, third.deleted_1h),
        (2, 2, 0)
    );
    drop(db);

    let reopened = HubDb::open(&path, "NORMAL").unwrap();
    let persisted_floor = reopened
        .with_read_conn(|conn| {
            conn.query_row(
                "SELECT raw_floor_ms FROM metric_retention_progress",
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap();
    assert_eq!(persisted_floor, cutoff_parent + BUCKET_5M_MS);
}

#[test]
fn probe_history_keeps_point_counts_and_ratios_in_every_tier() {
    let dir = temp_dir("probe-points");
    let db = HubDb::open(&dir.join("pilotd.db"), "NORMAL").unwrap();
    let base = bucket_start_1h(1_700_000_000_000);
    let mut buckets = BTreeMap::new();
    let mut add = |ts, metric_id: &str, target, kind, duration, value: Option<Value>| {
        aggregate_sample(
            &mut buckets,
            "node-probe",
            &MetricSample {
                collected_at_ms: ts,
                metric_id: metric_id.into(),
                labels: vec![lbl("target", target)],
                kind: kind as i32,
                covered_duration_ms: duration,
                quality: if value.is_some() {
                    DataQuality::Ok as i32
                } else {
                    DataQuality::NoData as i32
                },
                value,
                ..Default::default()
            },
        );
    };
    let counter = MetricKind::CounterDelta;
    let ratio = MetricKind::Ratio;
    let delta = |n| Some(Value::CounterDelta(n));
    let loss = |numerator, denominator| {
        Some(Value::RatioValue(RatioValue {
            numerator,
            denominator,
            ..Default::default()
        }))
    };

    // Probe attempts belong to the bucket containing their completion timestamp.
    add(base, "probe.sent", "mixed", counter, None, delta(4));
    add(base, "probe.lost", "mixed", counter, None, delta(3));
    add(base, "probe.loss_ppm", "mixed", ratio, None, loss(3, 4));
    let next_bucket = base + 30_000;
    add(
        next_bucket,
        "probe.sent",
        "mixed",
        counter,
        Some(0),
        delta(2),
    );
    add(
        next_bucket,
        "probe.lost",
        "mixed",
        counter,
        Some(0),
        delta(0),
    );
    add(
        next_bucket,
        "probe.loss_ppm",
        "mixed",
        ratio,
        Some(0),
        loss(0, 2),
    );
    add(
        base,
        "probe.loss_ppm",
        "unmeasured",
        ratio,
        None,
        loss(0, 0),
    );
    add(base, "probe.loss_ppm", "missing", ratio, None, None);

    // Existing interval counts still split across the UTC bucket boundary.
    add(
        base + 15_000,
        "test.count",
        "interval",
        counter,
        Some(30_000),
        delta(11),
    );
    db.commit_ingest_batch(&buckets, &[], &[]).unwrap();

    let now = base + BUCKET_1H_MS;
    run_rollup_once(&db, now, 100).unwrap();
    let query = |tier, metric_id, target| {
        let labels_json = format!(r#"{{"target":"{target}"}}"#);
        query_metric_history(
            &db,
            tier,
            MetricHistoryQuery {
                node_id: "node-probe",
                metric_id,
                labels_json: Some(&labels_json),
                start_ms: base - 30_000,
                end_ms: now,
            },
            now,
        )
        .unwrap()
    };
    for tier in ["30s", "5m", "1h"] {
        let sent = query(tier, "probe.sent", "mixed");
        let lost = query(tier, "probe.lost", "mixed");
        assert_eq!(sent.iter().map(|r| r.delta_sum).sum::<i64>(), 6, "{tier}");
        assert_eq!(lost.iter().map(|r| r.delta_sum).sum::<i64>(), 3, "{tier}");
        assert!(sent
            .iter()
            .all(|r| r.covered_duration_ms == 0 && r.effective_rate_per_sec().is_none()));
        let loss = query(tier, "probe.loss_ppm", "mixed");
        assert!(loss.iter().all(|r| r.covered_duration_ms == 0));
        if tier == "30s" {
            assert_eq!(
                sent.iter()
                    .map(|r| (r.bucket_start_ms, r.delta_sum))
                    .collect::<Vec<_>>(),
                vec![(base, 4), (next_bucket, 2)]
            );
            assert_eq!(
                loss.iter().map(|r| r.loss_ppm()).collect::<Vec<_>>(),
                vec![Some(750_000), Some(0)]
            );
            let interval = query(tier, "test.count", "interval");
            assert_eq!(
                interval.iter().map(|r| r.delta_sum).collect::<Vec<_>>(),
                vec![6, 5]
            );
            assert!(interval.iter().all(|r| r.covered_duration_ms == 15_000));
        } else {
            assert_eq!(loss.len(), 1);
            assert_eq!(
                (loss[0].ratio_num, loss[0].ratio_den, loss[0].loss_ppm()),
                (3, 6, Some(500_000))
            );
        }
        let unmeasured = query(tier, "probe.loss_ppm", "unmeasured");
        assert_eq!(unmeasured[0].loss_ppm(), None);
        let missing = query(tier, "probe.loss_ppm", "missing");
        assert_eq!(missing[0].loss_ppm(), None);
        assert_eq!(missing[0].sample_count, 0);
        assert_eq!(missing[0].quality_flags, i64::from(QUALITY_FLAG_NO_DATA));
    }

    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn history_rest_endpoint_validates_bounds_selects_tiers_and_acquires_no_leases() {
    let dir = temp_dir("api");

    let (hub, hub_task) = start_server(HubConfig {
        server: ServerConfig {
            listen: "127.0.0.1:0".into(),
            uds_path: None,
            uds_mode: "0660".into(),
            ..ServerConfig::default()
        },
        storage: StorageConfig {
            data_dir: dir.join("hub-data"),
            commit_interval_ms: 100,
            ..StorageConfig::default()
        },
        auth: AuthConfig::default(),
        ws: Default::default(),
        runtime: Default::default(),
    })
    .await
    .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let base = (now / 3_600_000) * 3_600_000;
    let mut b = BTreeMap::new();
    aggregate_sample(
        &mut b,
        "node-h",
        &MetricSample {
            collected_at_ms: base - 60_000,
            metric_id: "sys.cpu.utilization".into(),
            unit: MetricUnit::Percent as i32,
            kind: MetricKind::Gauge as i32,
            labels: vec![lbl("cpu", "total")],
            covered_duration_ms: Some(10_000),
            quality: DataQuality::Ok as i32,
            coverage: CoverageState::Full as i32,
            value: Some(Value::GaugeValue(42.0)),
        },
    );
    // Simulate two pre-upgrade 10-second rows in the same recent bucket.
    let (mut old_key, old_value) = b
        .first_key_value()
        .map(|(k, v)| (k.clone(), v.clone()))
        .unwrap();
    old_key.bucket_start_ms += 10_000;
    b.insert(old_key, old_value);
    // A time range is inclusive at both ends. Configuration uses insertion
    // order even when the node clock moves backwards.
    let gaps: Vec<_> = (1..=54)
        .map(|seq| GapRecord {
            node_id: if seq == 54 { "other" } else { "node-h" }.into(),
            session_id: vec![1; 16],
            first_seq: seq,
            last_seq: seq,
            reason: "test".into(),
            recorded_at_ms: match seq {
                1 => base,
                2 => base - 3_600_000,
                54 => base - 1,
                _ => base - 3_600_001,
            },
        })
        .collect();
    hub.db.commit_ingest_batch(&b, &gaps, &[]).unwrap();
    hub.ingest.rollup_now().await.unwrap();

    let (st_login, cookie, _) = http_get(
        hub.listen_addr,
        "POST",
        "/api/v1/auth/login",
        None,
        Some(r#"{"password":"1"}"#),
    )
    .await;
    assert_eq!(st_login, 200);
    let cookie = cookie.unwrap();

    // Validation errors -> 400.
    let (st_bad_span, _, _) = http_get(
        hub.listen_addr,
        "GET",
        &format!(
            "/api/v1/nodes/node-h/history?metric_ids=sys.cpu.utilization&start_ms={}&end_ms={}",
            base,
            base + 400 * 86_400_000i64
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(st_bad_span, 400);

    let (st_bad_pts, _, _) = http_get(
        hub.listen_addr,
        "GET",
        &format!(
            "/api/v1/nodes/node-h/history?metric_ids=sys.cpu.utilization&start_ms={}&end_ms={}&max_points=5000",
            base - 3_600_000,
            base
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(st_bad_pts, 400);

    // Valid 1h query -> 30s tier, returns 42.0, zero boost leases acquired!
    let (st_ok, _, body) = http_get(
        hub.listen_addr,
        "GET",
        &format!(
            "/api/v1/nodes/node-h/history?metric_ids=sys.cpu.utilization&start_ms={}&end_ms={}&max_points=400",
            base - 3_600_000,
            base
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(st_ok, 200);
    assert_eq!(body["source_tier"], "30s");
    assert_eq!(body["granularity_ms"], 30_000);
    assert_eq!(
        body["series"][0]["points"][0]["covered_duration_ms"],
        20_000
    );
    assert_eq!(body["pending_recompute"], false);
    assert_eq!(body["series"][0]["points"][0]["weighted_mean"], 42.0);
    assert_eq!(hub.leases.all_active_count(), 0);

    let sequences = |response: &serde_json::Value| {
        response["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["first_seq"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(sequences(&body), [1, 2]);
    let (status, _, config) = http_get(
        hub.listen_addr,
        "GET",
        "/api/v1/nodes/node-h/config",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(sequences(&config), (4..=53).rev().collect::<Vec<_>>());

    // Valid 30d query -> 1h tier when max_points=300.
    let (st_30d, _, body30) = http_get(
        hub.listen_addr,
        "GET",
        &format!(
            "/api/v1/nodes/node-h/history?metric_ids=sys.cpu.utilization&start_ms={}&end_ms={}&max_points=300",
            base - 30 * 86_400_000i64,
            base
        ),
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(st_30d, 200);
    assert_eq!(body30["source_tier"], "1h");
    assert_eq!(hub.leases.all_active_count(), 0);

    let _ = hub.shutdown_tx.send(true);
    let _ = hub_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
