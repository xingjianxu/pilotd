use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ingest_state (
    node_id TEXT NOT NULL,
    session_id BLOB NOT NULL,
    acked_seq INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (node_id, session_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS ingest_gaps (
    node_id TEXT NOT NULL,
    session_id BLOB NOT NULL,
    first_seq INTEGER NOT NULL,
    last_seq INTEGER NOT NULL,
    PRIMARY KEY (node_id, session_id, first_seq)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metrics_10s (
    node_id TEXT NOT NULL,
    series_id INTEGER NOT NULL,
    bucket_ms INTEGER NOT NULL,
    min_val REAL NOT NULL,
    max_val REAL NOT NULL,
    count INTEGER NOT NULL,
    weighted_sum REAL NOT NULL,
    covered_ms INTEGER NOT NULL,
    delta_sum INTEGER NOT NULL,
    PRIMARY KEY (node_id, series_id, bucket_ms)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metrics_5m (
    node_id TEXT NOT NULL,
    series_id INTEGER NOT NULL,
    bucket_ms INTEGER NOT NULL,
    min_val REAL NOT NULL,
    max_val REAL NOT NULL,
    count INTEGER NOT NULL,
    weighted_sum REAL NOT NULL,
    covered_ms INTEGER NOT NULL,
    delta_sum INTEGER NOT NULL,
    PRIMARY KEY (node_id, series_id, bucket_ms)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS metrics_1h (
    node_id TEXT NOT NULL,
    series_id INTEGER NOT NULL,
    bucket_ms INTEGER NOT NULL,
    min_val REAL NOT NULL,
    max_val REAL NOT NULL,
    count INTEGER NOT NULL,
    weighted_sum REAL NOT NULL,
    covered_ms INTEGER NOT NULL,
    delta_sum INTEGER NOT NULL,
    PRIMARY KEY (node_id, series_id, bucket_ms)
) WITHOUT ROWID;
"#;

fn open_db(path: &Path, sync_mode: &str) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.execute_batch(&format!(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous={sync_mode};
         PRAGMA wal_autocheckpoint=0;
         PRAGMA busy_timeout=5000;"
    ))?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn wal_size(db_path: &Path) -> u64 {
    let mut s = db_path.as_os_str().to_os_string();
    s.push("-wal");
    file_size(Path::new(&s))
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn checkpoint_truncate(conn: &Connection) -> rusqlite::Result<(i64, i64, i64)> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
}

fn apply_batch(
    tx: &rusqlite::Transaction<'_>,
    node_id: &str,
    session_id: &[u8],
    seq: u64,
    samples_per_batch: u64,
    bucket_base_ms: i64,
) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare_cached(
        "INSERT INTO metrics_10s (node_id, series_id, bucket_ms, min_val, max_val, count, weighted_sum, covered_ms, delta_sum)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, 1000, ?7)
         ON CONFLICT(node_id, series_id, bucket_ms) DO UPDATE SET
           min_val = MIN(min_val, excluded.min_val),
           max_val = MAX(max_val, excluded.max_val),
           count = count + 1,
           weighted_sum = weighted_sum + excluded.weighted_sum,
           covered_ms = covered_ms + excluded.covered_ms,
           delta_sum = delta_sum + excluded.delta_sum",
    )?;
    let bucket_ms = bucket_base_ms + ((seq / 10) as i64) * 10_000;
    for s in 0..samples_per_batch {
        let series_id = ((seq * samples_per_batch + s) % 200) as i64;
        let val = (seq % 100) as f64 + (s as f64) * 0.25;
        stmt.execute(params![node_id, series_id, bucket_ms, val, val, val * 1000.0, 100i64])?;
    }
    tx.execute(
        "INSERT INTO ingest_state (node_id, session_id, acked_seq, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(node_id, session_id) DO UPDATE SET acked_seq = excluded.acked_seq, updated_at_ms = excluded.updated_at_ms",
        params![node_id, session_id, seq as i64, bucket_ms],
    )?;
    Ok(())
}

fn run_replay_bench(
    db_path: &Path,
    sync_mode: &str,
    mode: &str,
    total_batches: u64,
    samples_per_batch: u64,
    window_batches: u64,
    early_threshold: u64,
    timer_ms: u64,
    arrival_delay_ms: u64,
    allow_window_full_commit: bool,
) -> rusqlite::Result<serde_json::Value> {
    let _ = fs::remove_file(db_path);
    let _ = fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = fs::remove_file(format!("{}-shm", db_path.display()));

    let mut conn = open_db(db_path, sync_mode)?;
    let session = [0x42u8; 16];
    let node_id = "node-bench";
    let base_ms = 1_766_600_000_000i64;

    let start_all = Instant::now();
    let mut tx_count = 0u64;
    let mut commit_lat_ms = Vec::<f64>::new();
    let mut ack_lat_ms = Vec::<f64>::new();
    let mut peak_wal = 0u64;

    let mut pending_times = Vec::<Instant>::new();
    let mut pending_seqs = Vec::<u64>::new();
    let mut next_seq = 1u64;
    let mut acked_seq = 0u64;
    let mut first_pending_at: Option<Instant> = None;

    while acked_seq < total_batches {
        while next_seq <= total_batches && (next_seq - 1 - acked_seq) < window_batches {
            pending_times.push(Instant::now());
            pending_seqs.push(next_seq);
            if first_pending_at.is_none() {
                first_pending_at = Some(Instant::now());
            }
            next_seq += 1;
            let pending_len = pending_seqs.len() as u64;
            if arrival_delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(arrival_delay_ms));
                break;
            }
            if early_threshold > 0 && pending_len >= early_threshold {
                break;
            }
            if allow_window_full_commit && pending_len >= window_batches {
                break;
            }
        }

        let pending_len = pending_seqs.len() as u64;
        let timer_due = first_pending_at
            .map(|t| t.elapsed() >= Duration::from_millis(timer_ms))
            .unwrap_or(false);
        let early_due = early_threshold > 0 && pending_len >= early_threshold;
        let window_full = allow_window_full_commit && pending_len >= window_batches;
        let drained = next_seq > total_batches && pending_len > 0;

        if pending_len > 0 && (timer_due || early_due || window_full || drained) {
            let t_commit = Instant::now();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for &seq in &pending_seqs {
                apply_batch(&tx, node_id, &session, seq, samples_per_batch, base_ms)?;
            }
            tx.commit()?;
            let c_ms = t_commit.elapsed().as_secs_f64() * 1000.0;
            commit_lat_ms.push(c_ms);
            tx_count += 1;

            let now = Instant::now();
            for t in pending_times.drain(..) {
                ack_lat_ms.push(now.duration_since(t).as_secs_f64() * 1000.0);
            }
            acked_seq = *pending_seqs.last().unwrap();
            pending_seqs.clear();
            first_pending_at = None;

            let w = wal_size(db_path);
            if w > peak_wal {
                peak_wal = w;
            }
        } else if pending_len > 0 && arrival_delay_ms == 0 {
            let wait_ms = first_pending_at
                .map(|t| timer_ms.saturating_sub(t.elapsed().as_millis() as u64))
                .unwrap_or(1)
                .min(20)
                .max(1);
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
    }

    let elapsed_s = start_all.elapsed().as_secs_f64();
    let db_before_cp = file_size(db_path);
    let wal_before_cp = wal_size(db_path);
    let _ = checkpoint_truncate(&conn)?;
    let db_after_cp = file_size(db_path);
    let wal_after_cp = wal_size(db_path);

    commit_lat_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ack_lat_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());

    Ok(serde_json::json!({
        "mode": mode,
        "synchronous": sync_mode,
        "total_batches": total_batches,
        "samples_per_batch": samples_per_batch,
        "window_batches": window_batches,
        "early_threshold": early_threshold,
        "timer_ms": timer_ms,
        "elapsed_ms": round2(elapsed_s * 1000.0),
        "batches_per_sec": round2(total_batches as f64 / elapsed_s.max(0.0001)),
        "tx_count": tx_count,
        "avg_batches_per_tx": round2(total_batches as f64 / tx_count.max(1) as f64),
        "commit_latency_ms": {
            "p50": round2(pct(&commit_lat_ms, 0.50)),
            "p95": round2(pct(&commit_lat_ms, 0.95)),
            "p99": round2(pct(&commit_lat_ms, 0.99)),
            "max": round2(pct(&commit_lat_ms, 1.0)),
        },
        "ack_latency_ms": {
            "p50": round2(pct(&ack_lat_ms, 0.50)),
            "p95": round2(pct(&ack_lat_ms, 0.95)),
            "p99": round2(pct(&ack_lat_ms, 0.99)),
            "max": round2(pct(&ack_lat_ms, 1.0)),
        },
        "db_bytes_before_cp": db_before_cp,
        "wal_bytes_peak": peak_wal,
        "wal_bytes_before_cp": wal_before_cp,
        "db_bytes_after_cp": db_after_cp,
        "wal_bytes_after_cp": wal_after_cp,
    }))
}

fn run_capacity(
    db_path: &Path,
    series_count: u64,
    buckets_per_series: u64,
    sync_mode: &str,
) -> rusqlite::Result<serde_json::Value> {
    let _ = fs::remove_file(db_path);
    let _ = fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = fs::remove_file(format!("{}-shm", db_path.display()));

    let mut conn = open_db(db_path, sync_mode)?;
    let node_id = "node-cap";
    let base_ms = 1_766_600_000_000i64;

    let t0 = Instant::now();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO metrics_10s (node_id, series_id, bucket_ms, min_val, max_val, count, weighted_sum, covered_ms, delta_sum)
             VALUES (?1, ?2, ?3, 1.0, 2.5, 10, 17500.0, 10000, 1000)",
        )?;
        for s in 0..series_count {
            for b in 0..buckets_per_series {
                stmt.execute(params![node_id, s as i64, base_ms + (b as i64) * 10_000])?;
            }
        }
    }
    tx.commit()?;
    let insert_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let rows = series_count * buckets_per_series;
    let db_before = file_size(db_path);
    let wal_before = wal_size(db_path);
    let t_cp = Instant::now();
    let (busy, log_frames, cp_frames) = checkpoint_truncate(&conn)?;
    let cp_ms = t_cp.elapsed().as_secs_f64() * 1000.0;
    let db_after = file_size(db_path);
    let wal_after = wal_size(db_path);
    let bytes_per_row = db_after as f64 / rows.max(1) as f64;

    // Extrapolate per ARCHITECTURE.md §7.2 retention:
    // metrics_10s: 24h = 8640 buckets/series
    // metrics_5m:  30d = 8640 buckets/series
    // metrics_1h:  1y  = 8760 buckets/series
    let est_10s_24h_bytes = (series_count as f64 * 8640.0 * bytes_per_row).round() as u64;
    let est_5m_30d_bytes = (series_count as f64 * 8640.0 * bytes_per_row).round() as u64;
    let est_1h_1y_bytes = (series_count as f64 * 8760.0 * bytes_per_row).round() as u64;
    let est_total_bytes = est_10s_24h_bytes + est_5m_30d_bytes + est_1h_1y_bytes;

    Ok(serde_json::json!({
        "series_count": series_count,
        "buckets_per_series": buckets_per_series,
        "total_rows": rows,
        "insert_ms": round2(insert_ms),
        "db_bytes_before_cp": db_before,
        "wal_bytes_before_cp": wal_before,
        "checkpoint_ms": round2(cp_ms),
        "checkpoint_busy": busy,
        "checkpoint_log_frames": log_frames,
        "checkpoint_frames": cp_frames,
        "db_bytes_after_cp": db_after,
        "wal_bytes_after_cp": wal_after,
        "bytes_per_row_measured": round2(bytes_per_row),
        "extrapolated_mib_per_node": {
            "metrics_10s_24h": round2(est_10s_24h_bytes as f64 / 1048576.0),
            "metrics_5m_30d": round2(est_5m_30d_bytes as f64 / 1048576.0),
            "metrics_1h_1y": round2(est_1h_1y_bytes as f64 / 1048576.0),
            "total_base": round2(est_total_bytes as f64 / 1048576.0),
            "with_50pct_wal_and_maint": round2(est_total_bytes as f64 * 1.5 / 1048576.0),
        }
    }))
}

fn run_sync_cost(db_path: &Path, sync_mode: &str, commits: u64) -> rusqlite::Result<serde_json::Value> {
    let _ = fs::remove_file(db_path);
    let _ = fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = fs::remove_file(format!("{}-shm", db_path.display()));

    let mut conn = open_db(db_path, sync_mode)?;
    let session = [0x99u8; 16];
    let mut lats = Vec::<f64>::with_capacity(commits as usize);
    for seq in 1..=commits {
        let t0 = Instant::now();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        apply_batch(&tx, "node-sync", &session, seq, 16, 1_766_600_000_000)?;
        tx.commit()?;
        lats.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let _ = checkpoint_truncate(&conn)?;
    lats.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Ok(serde_json::json!({
        "synchronous": sync_mode,
        "commits": commits,
        "commit_ms": {
            "p50": round2(pct(&lats, 0.50)),
            "p95": round2(pct(&lats, 0.95)),
            "p99": round2(pct(&lats, 0.99)),
            "max": round2(pct(&lats, 1.0)),
        }
    }))
}

fn crash_worker(db_path: &Path, phase: &str) -> rusqlite::Result<()> {
    let mut conn = open_db(db_path, "NORMAL")?;
    let session = [0x77u8; 16];
    let node_id = "node-crash";
    let base_ms = 1_766_600_000_000i64;

    if phase == "init" {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for seq in 1..=5u64 {
            apply_batch(&tx, node_id, &session, seq, 8, base_ms)?;
        }
        tx.commit()?;
        println!("INIT_ACKED=5");
        return Ok(());
    }

    if phase == "crash-before-commit" {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO ingest_gaps (node_id, session_id, first_seq, last_seq) VALUES (?1, ?2, 6, 8)",
            params![node_id, session],
        )?;
        for seq in 9..=12u64 {
            apply_batch(&tx, node_id, &session, seq, 8, base_ms)?;
        }
        std::process::abort();
    }

    if phase == "crash-after-commit" {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO ingest_gaps (node_id, session_id, first_seq, last_seq) VALUES (?1, ?2, 6, 8)",
            params![node_id, session],
        )?;
        for seq in 9..=12u64 {
            apply_batch(&tx, node_id, &session, seq, 8, base_ms)?;
        }
        tx.commit()?;
        std::process::abort();
    }

    if phase == "verify" || phase == "replay" {
        let acked: i64 = conn
            .query_row(
                "SELECT acked_seq FROM ingest_state WHERE node_id=?1 AND session_id=?2",
                params![node_id, session],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let gap_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM ingest_gaps WHERE node_id=?1 AND session_id=?2",
            params![node_id, session],
            |r| r.get(0),
        )?;
        let (sum_count, sum_delta): (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(count),0), COALESCE(SUM(delta_sum),0) FROM metrics_10s WHERE node_id=?1",
            params![node_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        if phase == "replay" {
            // Replay seqs 1..=5, gap 6..=8, seqs 9..=15 skipping anything <= acked
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut skipped = 0u64;
            let mut applied = 0u64;
            if acked < 6 {
                tx.execute(
                    "INSERT OR IGNORE INTO ingest_gaps (node_id, session_id, first_seq, last_seq) VALUES (?1, ?2, 6, 8)",
                    params![node_id, session],
                )?;
            }
            for seq in (1..=5u64).chain(9..=15u64) {
                if (seq as i64) <= acked {
                    skipped += 1;
                    continue;
                }
                apply_batch(&tx, node_id, &session, seq, 8, base_ms)?;
                applied += 1;
            }
            tx.commit()?;
            let new_acked: i64 = conn.query_row(
                "SELECT acked_seq FROM ingest_state WHERE node_id=?1 AND session_id=?2",
                params![node_id, session],
                |r| r.get(0),
            )?;
            let new_gaps: i64 = conn.query_row(
                "SELECT COUNT(*) FROM ingest_gaps WHERE node_id=?1 AND session_id=?2",
                params![node_id, session],
                |r| r.get(0),
            )?;
            let (new_sum_count, new_sum_delta): (i64, i64) = conn.query_row(
                "SELECT COALESCE(SUM(count),0), COALESCE(SUM(delta_sum),0) FROM metrics_10s WHERE node_id=?1",
                params![node_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            println!(
                "{}",
                serde_json::json!({
                    "before_acked": acked,
                    "before_gaps": gap_count,
                    "before_sum_count": sum_count,
                    "before_sum_delta": sum_delta,
                    "skipped_duplicates": skipped,
                    "applied_new": applied,
                    "after_acked": new_acked,
                    "after_gaps": new_gaps,
                    "after_sum_count": new_sum_count,
                    "after_sum_delta": new_sum_delta,
                })
            );
        } else {
            println!(
                "{}",
                serde_json::json!({
                    "acked": acked,
                    "gaps": gap_count,
                    "sum_count": sum_count,
                    "sum_delta": sum_delta,
                })
            );
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("all");

    if cmd == "crash" {
        let db = PathBuf::from(&args[2]);
        let phase = &args[3];
        crash_worker(&db, phase)?;
        return Ok(());
    }

    let work_dir = PathBuf::from(args.get(2).map(|s| s.as_str()).unwrap_or("/data/pilotd/dev/tmp/2/test"));
    fs::create_dir_all(&work_dir)?;

    let sqlite_ver: String = {
        let c = Connection::open_in_memory()?;
        c.query_row("SELECT sqlite_version()", [], |r| r.get(0))?
    };

    let normal_timer = run_replay_bench(
        &work_dir.join("normal_timer.db"), "NORMAL", "normal-timer-10s", 10, 16, 32, 0, 10_000, 1000, false,
    )?;
    let backfill_timer = run_replay_bench(
        &work_dir.join("backfill_timer.db"), "NORMAL", "backfill-timer-10s", 64, 16, 32, 0, 10_000, 0, false,
    )?;
    let backfill_early_normal = run_replay_bench(
        &work_dir.join("backfill_early_normal.db"), "NORMAL", "backfill-early-75pct-1s", 640, 16, 32, 24, 1_000, 0, false,
    )?;
    let backfill_early_full = run_replay_bench(
        &work_dir.join("backfill_early_full.db"), "FULL", "backfill-early-75pct-1s", 640, 16, 32, 24, 1_000, 0, false,
    )?;
    let backfill_timer_1s_fallback = run_replay_bench(
        &work_dir.join("backfill_timer_1s.db"), "NORMAL", "backfill-timer-1s-subthreshold", 10, 16, 32, 24, 1_000, 50, false,
    )?;

    let sync_normal = run_sync_cost(&work_dir.join("sync_normal.db"), "NORMAL", 200)?;
    let sync_full = run_sync_cost(&work_dir.join("sync_full.db"), "FULL", 200)?;

    let cap_100 = run_capacity(&work_dir.join("cap_100.db"), 100, 360, "NORMAL")?;
    let cap_500 = run_capacity(&work_dir.join("cap_500.db"), 500, 360, "NORMAL")?;
    let cap_2000 = run_capacity(&work_dir.join("cap_2000.db"), 2000, 360, "NORMAL")?;

    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "sqlite_version": sqlite_ver,
            "replay": [normal_timer, backfill_timer, backfill_early_normal, backfill_early_full, backfill_timer_1s_fallback],
            "sync_cost": [sync_normal, sync_full],
            "capacity": [cap_100, cap_500, cap_2000],
        }))?
    );
    Ok(())
}
