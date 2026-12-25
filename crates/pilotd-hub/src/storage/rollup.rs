use std::collections::BTreeMap;

use rusqlite::{params, Transaction, TransactionBehavior};

use crate::ingest::aggregate::BucketDelta;
use crate::storage::{is_legacy_cpu_series, map_metric_row, HubDb, Metric10sRow, StorageError};

pub const BUCKET_5M_MS: i64 = 5 * 60 * 1_000;
pub const BUCKET_1H_MS: i64 = 60 * 60 * 1_000;

pub const RETENTION_10S_MS: i64 = 24 * 60 * 60 * 1_000;
pub const RETENTION_5M_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
pub const RETENTION_1H_MS: i64 = 365 * 24 * 60 * 60 * 1_000;

pub fn bucket_start_5m(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_5M_MS) * BUCKET_5M_MS
}

pub fn bucket_start_1h(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_1H_MS) * BUCKET_1H_MS
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollupReport {
    pub processed_5m: usize,
    pub processed_1h: usize,
    pub pending_after: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub deleted_10s: usize,
    pub deleted_5m: usize,
    pub deleted_1h: usize,
    pub deleted_lan_client_hourly: usize,
    pub deleted_domain_hourly: usize,
}

#[derive(Debug, Clone)]
struct DirtyKey {
    node_id: String,
    metric_id: String,
    labels_json: String,
    bucket_start_ms: i64,
}

pub fn row_to_delta(row: &Metric10sRow) -> BucketDelta {
    let state_durations: BTreeMap<String, u64> = row
        .state_durations_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    BucketDelta {
        unit: row.unit,
        kind: row.kind,
        sample_count: row.sample_count.max(0) as u64,
        covered_duration_ms: row.covered_duration_ms.max(0) as u64,
        min_val: row.min_val,
        max_val: row.max_val,
        weighted_sum: row.weighted_sum,
        delta_sum: row.delta_sum.max(0) as u64,
        peak_rate: row.peak_rate,
        ratio_num: row.ratio_num.max(0) as u64,
        ratio_den: row.ratio_den.max(0) as u64,
        last_state: row.last_state.clone(),
        last_state_ts_ms: row.last_state_ts_ms,
        last_restart_count: row.last_restart_count.map(|v| v.max(0) as u64),
        state_durations,
        quality_flags: row.quality_flags.max(0) as u32,
    }
}

pub fn mark_dirty_bucket(
    tx: &Transaction<'_>,
    tier: &str,
    node_id: &str,
    metric_id: &str,
    labels_json: &str,
    bucket_start_ms: i64,
    now_ms: i64,
) -> Result<(), rusqlite::Error> {
    tx.execute(
        "INSERT OR REPLACE INTO rollup_dirty_buckets
         (tier, node_id, metric_id, labels_json, bucket_start_ms, marked_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            tier,
            node_id,
            metric_id,
            labels_json,
            bucket_start_ms,
            now_ms
        ],
    )?;
    Ok(())
}

fn load_dirty_keys(
    tx: &Transaction<'_>,
    tier: &str,
    limit: usize,
) -> Result<Vec<DirtyKey>, rusqlite::Error> {
    let mut stmt = tx.prepare(
        "SELECT node_id, metric_id, labels_json, bucket_start_ms
         FROM rollup_dirty_buckets
         WHERE tier = ?1
         ORDER BY bucket_start_ms ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![tier, limit as i64], |r| {
        Ok(DirtyKey {
            node_id: r.get(0)?,
            metric_id: r.get(1)?,
            labels_json: r.get(2)?,
            bucket_start_ms: r.get(3)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn merge_source_rows(
    tx: &Transaction<'_>,
    source_table: &str,
    key: &DirtyKey,
    span_ms: i64,
) -> Result<Option<BucketDelta>, rusqlite::Error> {
    let sql = format!(
        "SELECT node_id, metric_id, labels_json, bucket_start_ms, unit, kind,
                sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
                delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
                last_restart_count, state_durations_json, quality_flags
         FROM {source_table}
         WHERE node_id = ?1 AND metric_id = ?2 AND labels_json = ?3
           AND bucket_start_ms >= ?4 AND bucket_start_ms < ?5
         ORDER BY bucket_start_ms ASC"
    );
    let mut stmt = tx.prepare(&sql)?;
    let end_ms = key.bucket_start_ms.saturating_add(span_ms);
    let rows = stmt.query_map(
        params![
            key.node_id,
            key.metric_id,
            key.labels_json,
            key.bucket_start_ms,
            end_ms
        ],
        map_metric_row,
    )?;

    let mut acc: Option<BucketDelta> = None;
    for r in rows {
        let d = row_to_delta(&r?);
        if let Some(ref mut existing) = acc {
            existing.merge_from(&d);
        } else {
            acc = Some(d);
        }
    }
    Ok(acc)
}

fn write_tier_bucket(
    tx: &Transaction<'_>,
    target_table: &str,
    key: &DirtyKey,
    merged: Option<&BucketDelta>,
) -> Result<(), rusqlite::Error> {
    if let Some(d) = merged {
        let sd_json = if d.state_durations.is_empty() {
            None
        } else {
            serde_json::to_string(&d.state_durations).ok()
        };
        let sql = format!(
            "INSERT OR REPLACE INTO {target_table}
             (node_id, metric_id, labels_json, bucket_start_ms, unit, kind,
              sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
              delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
              last_restart_count, state_durations_json, quality_flags)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)"
        );
        tx.execute(
            &sql,
            params![
                key.node_id,
                key.metric_id,
                key.labels_json,
                key.bucket_start_ms,
                d.unit,
                d.kind,
                d.sample_count as i64,
                d.covered_duration_ms as i64,
                d.min_val,
                d.max_val,
                d.weighted_sum,
                d.delta_sum as i64,
                d.peak_rate,
                d.ratio_num as i64,
                d.ratio_den as i64,
                d.last_state,
                d.last_state_ts_ms,
                d.last_restart_count.map(|v| v as i64),
                sd_json,
                d.quality_flags as i64,
            ],
        )?;
    } else {
        let sql = format!(
            "DELETE FROM {target_table}
             WHERE node_id = ?1 AND metric_id = ?2 AND labels_json = ?3 AND bucket_start_ms = ?4"
        );
        tx.execute(
            &sql,
            params![
                key.node_id,
                key.metric_id,
                key.labels_json,
                key.bucket_start_ms
            ],
        )?;
    }
    Ok(())
}

pub fn run_rollup_once(
    db: &HubDb,
    now_ms: i64,
    max_buckets: usize,
) -> Result<RollupReport, StorageError> {
    let limit = max_buckets.max(1);
    db.with_conn(|conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let dirty_5m = load_dirty_keys(&tx, "5m", limit)?;
        let mut processed_5m = 0usize;
        for key in dirty_5m {
            if !is_legacy_cpu_series(&key.metric_id, &key.labels_json) {
                let merged = merge_source_rows(&tx, "metrics_10s", &key, BUCKET_5M_MS)?;
                write_tier_bucket(&tx, "metrics_5m", &key, merged.as_ref())?;
                mark_dirty_bucket(
                    &tx,
                    "1h",
                    &key.node_id,
                    &key.metric_id,
                    &key.labels_json,
                    bucket_start_1h(key.bucket_start_ms),
                    now_ms,
                )?;
            }
            tx.execute(
                "DELETE FROM rollup_dirty_buckets
                 WHERE tier = '5m' AND node_id = ?1 AND metric_id = ?2
                   AND labels_json = ?3 AND bucket_start_ms = ?4",
                params![
                    key.node_id,
                    key.metric_id,
                    key.labels_json,
                    key.bucket_start_ms
                ],
            )?;
            processed_5m += 1;
        }

        let dirty_1h = load_dirty_keys(&tx, "1h", limit)?;
        let mut processed_1h = 0usize;
        for key in dirty_1h {
            if !is_legacy_cpu_series(&key.metric_id, &key.labels_json) {
                let merged = merge_source_rows(&tx, "metrics_5m", &key, BUCKET_1H_MS)?;
                write_tier_bucket(&tx, "metrics_1h", &key, merged.as_ref())?;
            }
            tx.execute(
                "DELETE FROM rollup_dirty_buckets
                 WHERE tier = '1h' AND node_id = ?1 AND metric_id = ?2
                   AND labels_json = ?3 AND bucket_start_ms = ?4",
                params![
                    key.node_id,
                    key.metric_id,
                    key.labels_json,
                    key.bucket_start_ms
                ],
            )?;
            processed_1h += 1;
        }

        let pending_after: i64 =
            tx.query_row("SELECT COUNT(*) FROM rollup_dirty_buckets", [], |r| {
                r.get(0)
            })?;
        tx.commit()?;
        Ok(RollupReport {
            processed_5m,
            processed_1h,
            pending_after: pending_after.max(0) as u64,
        })
    })
}

pub fn run_retention_cleanup_once(
    db: &HubDb,
    now_ms: i64,
    batch_limit: usize,
) -> Result<RetentionReport, StorageError> {
    let limit = batch_limit.max(1) as i64;
    let cutoff_10s = now_ms.saturating_sub(RETENTION_10S_MS);
    let cutoff_5m = now_ms.saturating_sub(RETENTION_5M_MS);
    let cutoff_1h = now_ms.saturating_sub(RETENTION_1H_MS);

    db.with_conn(|conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let deleted_10s = tx.execute(
            "DELETE FROM metrics_10s WHERE rowid IN (
                SELECT m.rowid FROM metrics_10s m
                WHERE m.bucket_start_ms < ?1
                  AND NOT EXISTS (
                      SELECT 1 FROM rollup_dirty_buckets d
                      WHERE d.tier = '5m'
                        AND d.node_id = m.node_id
                        AND d.metric_id = m.metric_id
                        AND d.labels_json = m.labels_json
                        AND d.bucket_start_ms = ((m.bucket_start_ms / 300000) * 300000)
                  )
                LIMIT ?2
             )",
            params![cutoff_10s, limit],
        )?;
        let deleted_5m = tx.execute(
            "DELETE FROM metrics_5m WHERE rowid IN (
                SELECT m.rowid FROM metrics_5m m
                WHERE m.bucket_start_ms < ?1
                  AND NOT EXISTS (
                      SELECT 1 FROM rollup_dirty_buckets d
                      WHERE d.tier = '1h'
                        AND d.node_id = m.node_id
                        AND d.metric_id = m.metric_id
                        AND d.labels_json = m.labels_json
                        AND d.bucket_start_ms = ((m.bucket_start_ms / 3600000) * 3600000)
                  )
                LIMIT ?2
             )",
            params![cutoff_5m, limit],
        )?;
        let deleted_1h = tx.execute(
            "DELETE FROM metrics_1h WHERE rowid IN (
                SELECT rowid FROM metrics_1h WHERE bucket_start_ms < ?1 LIMIT ?2
             )",
            params![cutoff_1h, limit],
        )?;
        let deleted_lan_client_hourly =
            crate::storage::lan_client_hourly::cleanup_lan_client_hourly_tx(&tx, now_ms, limit)?;
        let deleted_domain_hourly =
            crate::storage::domain_hourly::cleanup_domain_hourly_tx(&tx, now_ms, limit)?;
        tx.commit()?;
        Ok(RetentionReport {
            deleted_10s,
            deleted_5m,
            deleted_1h,
            deleted_lan_client_hourly,
            deleted_domain_hourly,
        })
    })
}

pub fn count_pending_dirty(db: &HubDb) -> u64 {
    db.with_read_conn(|conn| {
        conn.query_row("SELECT COUNT(*) FROM rollup_dirty_buckets", [], |r| {
            r.get::<_, i64>(0)
        })
        .map(|v| v.max(0) as u64)
    })
    .unwrap_or(0)
}

pub fn has_pending_dirty_in_range(
    db: &HubDb,
    node_id: &str,
    metric_ids: &[String],
    start_ms: i64,
    end_ms: i64,
) -> bool {
    if metric_ids.is_empty() {
        return false;
    }
    let aligned_5m_start = bucket_start_5m(start_ms);
    let aligned_1h_start = bucket_start_1h(start_ms);
    db.with_read_conn(|conn| {
        for mid in metric_ids {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM rollup_dirty_buckets
                    WHERE node_id = ?1 AND metric_id = ?2
                      AND (
                        (tier = '5m' AND bucket_start_ms >= ?3 AND bucket_start_ms < ?4)
                        OR (tier = '1h' AND bucket_start_ms >= ?5 AND bucket_start_ms < ?4)
                      )
                 )",
                params![node_id, mid, aligned_5m_start, end_ms, aligned_1h_start],
                |r| r.get(0),
            )?;
            if exists {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .unwrap_or(false)
}

pub fn query_tier_metrics(
    db: &HubDb,
    tier: &str,
    node_id: &str,
    metric_id: &str,
    labels_json: Option<&str>,
    start_ms: i64,
    end_ms: i64,
) -> Result<Vec<Metric10sRow>, StorageError> {
    let table = match tier {
        "5m" => "metrics_5m",
        "1h" => "metrics_1h",
        _ => "metrics_10s",
    };
    db.with_read_conn(|conn| {
        let mut out = Vec::new();
        if let Some(lbl) = labels_json {
            let sql = format!(
                "SELECT node_id, metric_id, labels_json, bucket_start_ms, unit, kind,
                        sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
                        delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
                        last_restart_count, state_durations_json, quality_flags
                 FROM {table}
                 WHERE node_id = ?1 AND metric_id = ?2 AND labels_json = ?3
                   AND bucket_start_ms >= ?4 AND bucket_start_ms < ?5
                 ORDER BY bucket_start_ms ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(
                params![node_id, metric_id, lbl, start_ms, end_ms],
                map_metric_row,
            )?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let sql = format!(
                "SELECT node_id, metric_id, labels_json, bucket_start_ms, unit, kind,
                        sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
                        delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
                        last_restart_count, state_durations_json, quality_flags
                 FROM {table}
                 WHERE node_id = ?1 AND metric_id = ?2
                   AND bucket_start_ms >= ?3 AND bucket_start_ms < ?4
                 ORDER BY bucket_start_ms ASC, labels_json ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(
                params![node_id, metric_id, start_ms, end_ms],
                map_metric_row,
            )?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    })
}
