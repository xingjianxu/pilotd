use std::collections::BTreeMap;

use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::config::HistoryRetention;
use crate::ingest::aggregate::BucketDelta;
use crate::storage::{
    is_legacy_cpu_series, map_metric_row, HubDb, Metric10sRow, StorageError, METRIC_VALUE_COLUMNS,
};

pub const BUCKET_5M_MS: i64 = 5 * 60 * 1_000;
pub const BUCKET_1H_MS: i64 = 60 * 60 * 1_000;

pub const RETENTION_10S_MS: i64 = HistoryRetention::DEFAULT.raw_ms;
pub const RETENTION_5M_MS: i64 = HistoryRetention::DEFAULT.five_min_ms;
pub const RETENTION_1H_MS: i64 = HistoryRetention::DEFAULT.hourly_ms;

pub fn bucket_start_5m(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_5M_MS).saturating_mul(BUCKET_5M_MS)
}

pub fn bucket_start_1h(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(BUCKET_1H_MS).saturating_mul(BUCKET_1H_MS)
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
    pub deleted_lan_peers: usize,
    pub deleted_dae_events: usize,
}

#[derive(Debug, Clone)]
struct DirtyKey {
    series_id: i64,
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

pub(crate) fn schedule_rollup_bucket(
    tx: &Transaction<'_>,
    tier: &str,
    series_id: i64,
    bucket_start_ms: i64,
    now_ms: i64,
) -> Result<(), rusqlite::Error> {
    tx.prepare_cached(
        "INSERT OR IGNORE INTO rollup_dirty_buckets
         (tier, series_id, bucket_start_ms, marked_at_ms) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![tier, series_id, bucket_start_ms, now_ms])?;
    Ok(())
}

fn load_dirty_keys(
    tx: &Transaction<'_>,
    tier: &str,
    limit: usize,
    before_ms: i64,
) -> Result<Vec<DirtyKey>, rusqlite::Error> {
    let mut stmt = tx.prepare(
        "SELECT dirty.series_id, series.metric_id, series.labels_json, dirty.bucket_start_ms
         FROM rollup_dirty_buckets dirty JOIN metric_series series USING (series_id)
         WHERE dirty.tier = ?1 AND dirty.bucket_start_ms < ?2
           AND (?1 = '5m' OR NOT EXISTS (
             SELECT 1 FROM rollup_dirty_buckets lower
             WHERE lower.series_id = dirty.series_id AND lower.tier = '5m'
               AND lower.bucket_start_ms >= dirty.bucket_start_ms
               AND lower.bucket_start_ms < dirty.bucket_start_ms + 3600000
           ))
         ORDER BY dirty.bucket_start_ms ASC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![tier, before_ms, limit as i64], |r| {
        Ok(DirtyKey {
            series_id: r.get(0)?,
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
        "SELECT series.node_id, series.metric_id, series.labels_json, source.bucket_start_ms,
                {METRIC_VALUE_COLUMNS}
         FROM {source_table} source JOIN metric_series series USING (series_id)
         WHERE source.series_id = ?1 AND source.bucket_start_ms >= ?2 AND source.bucket_start_ms < ?3
         ORDER BY source.bucket_start_ms ASC"
    );
    let mut stmt = tx.prepare_cached(&sql)?;
    let end_ms = key.bucket_start_ms.saturating_add(span_ms);
    let rows = stmt.query_map(
        params![key.series_id, key.bucket_start_ms, end_ms],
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
             (bucket_start_ms, series_id, unit, kind,
              sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
              delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
              last_restart_count, state_durations_json, quality_flags)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)"
        );
        tx.execute(
            &sql,
            params![
                key.bucket_start_ms,
                key.series_id,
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
             WHERE bucket_start_ms = ?1 AND series_id = ?2"
        );
        tx.execute(&sql, params![key.bucket_start_ms, key.series_id])?;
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
        let dirty_5m = load_dirty_keys(&tx, "5m", limit, bucket_start_5m(now_ms))?;
        let mut processed_5m = 0usize;
        for key in dirty_5m {
            if !is_legacy_cpu_series(&key.metric_id, &key.labels_json) {
                let merged = merge_source_rows(&tx, "metrics_10s", &key, BUCKET_5M_MS)?;
                write_tier_bucket(&tx, "metrics_5m", &key, merged.as_ref())?;
                schedule_rollup_bucket(
                    &tx,
                    "1h",
                    key.series_id,
                    bucket_start_1h(key.bucket_start_ms),
                    now_ms,
                )?;
            }
            tx.execute(
                "DELETE FROM rollup_dirty_buckets
                 WHERE tier = '5m' AND bucket_start_ms = ?1 AND series_id = ?2",
                params![key.bucket_start_ms, key.series_id],
            )?;
            processed_5m += 1;
        }

        let dirty_1h = load_dirty_keys(&tx, "1h", limit, bucket_start_1h(now_ms))?;
        let mut processed_1h = 0usize;
        for key in dirty_1h {
            if !is_legacy_cpu_series(&key.metric_id, &key.labels_json) {
                let merged = merge_source_rows(&tx, "metrics_5m", &key, BUCKET_1H_MS)?;
                write_tier_bucket(&tx, "metrics_1h", &key, merged.as_ref())?;
            }
            tx.execute(
                "DELETE FROM rollup_dirty_buckets
                 WHERE tier = '1h' AND bucket_start_ms = ?1 AND series_id = ?2",
                params![key.bucket_start_ms, key.series_id],
            )?;
            processed_1h += 1;
        }

        let pending_after = count_due_rollups(&tx, now_ms)?;
        tx.commit()?;
        Ok(RollupReport {
            processed_5m,
            processed_1h,
            pending_after,
        })
    })
}

pub fn run_retention_cleanup_once(
    db: &HubDb,
    now_ms: i64,
    batch_limit: usize,
) -> Result<RetentionReport, StorageError> {
    run_retention_cleanup_with_policy(db, now_ms, batch_limit, HistoryRetention::DEFAULT)
}

pub fn run_retention_cleanup_with_policy(
    db: &HubDb,
    now_ms: i64,
    batch_limit: usize,
    retention: HistoryRetention,
) -> Result<RetentionReport, StorageError> {
    let limit = batch_limit.max(1) as i64;
    // Keep the complete source of the parent bucket overlapping each expiry boundary.
    let cutoff_10s = bucket_start_5m(now_ms.saturating_sub(retention.raw_ms));
    let cutoff_5m = bucket_start_1h(now_ms.saturating_sub(retention.five_min_ms));
    let cutoff_1h = now_ms.saturating_sub(retention.hourly_ms);

    db.with_conn(|conn| {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let deleted_10s = cleanup_metric_rows_tx(
            &tx,
            "metrics_10s",
            cutoff_10s,
            limit,
            Some(("5m", BUCKET_5M_MS)),
        )?;
        let deleted_5m = cleanup_metric_rows_tx(
            &tx,
            "metrics_5m",
            cutoff_5m,
            limit,
            Some(("1h", BUCKET_1H_MS)),
        )?;
        let deleted_1h = cleanup_metric_rows_tx(&tx, "metrics_1h", cutoff_1h, limit, None)?;
        tx.execute(
            "DELETE FROM metric_series WHERE series_id IN (
                SELECT series_id FROM metric_series s
                WHERE NOT EXISTS (SELECT 1 FROM metrics_10s WHERE series_id = s.series_id)
                  AND NOT EXISTS (SELECT 1 FROM metrics_5m WHERE series_id = s.series_id)
                  AND NOT EXISTS (SELECT 1 FROM metrics_1h WHERE series_id = s.series_id)
                  AND NOT EXISTS (SELECT 1 FROM rollup_dirty_buckets WHERE series_id = s.series_id)
                ORDER BY series_id LIMIT ?1
             )",
            [limit],
        )?;
        let deleted_lan_peers = super::peers::cleanup(&tx, now_ms, limit)?;
        let deleted_dae_events = super::dae::cleanup(&tx, now_ms, limit)?;
        let deleted_lan_client_hourly =
            crate::storage::lan_client_hourly::cleanup_lan_client_hourly_tx(&tx, now_ms, limit)?;
        let deleted_domain_hourly =
            crate::storage::domain_hourly::cleanup_domain_hourly_tx(&tx, now_ms, limit)?;
        if deleted_10s > 0 {
            tx.execute(
                "INSERT INTO metric_retention_progress (id, raw_floor_ms) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET raw_floor_ms = excluded.raw_floor_ms
                 WHERE excluded.raw_floor_ms > raw_floor_ms",
                [cutoff_10s],
            )?;
        }
        tx.commit()?;
        if deleted_10s > 0 {
            db.advance_raw_retention_floor(cutoff_10s);
        }
        Ok(RetentionReport {
            deleted_10s,
            deleted_5m,
            deleted_1h,
            deleted_lan_client_hourly,
            deleted_domain_hourly,
            deleted_lan_peers,
            deleted_dae_events,
        })
    })
}

fn cleanup_metric_rows_tx(
    tx: &Transaction<'_>,
    table: &str,
    cutoff: i64,
    limit: i64,
    dependent_rollup: Option<(&str, i64)>,
) -> Result<usize, rusqlite::Error> {
    let protect = if dependent_rollup.is_some() {
        "AND NOT EXISTS (
            SELECT 1 FROM rollup_dirty_buckets d
            WHERE d.series_id = m.series_id AND (
                (d.tier = ?3 AND d.bucket_start_ms = m.bucket_start_ms - ((m.bucket_start_ms % ?4 + ?4) % ?4))
                OR (?3 = '1h' AND d.tier = '5m'
                   AND d.bucket_start_ms >= m.bucket_start_ms - ((m.bucket_start_ms % ?4 + ?4) % ?4)
                   AND d.bucket_start_ms < m.bucket_start_ms - ((m.bucket_start_ms % ?4 + ?4) % ?4) + ?4)
            )
        )"
    } else {
        ""
    };
    let sql = format!(
        "DELETE FROM {table} WHERE (bucket_start_ms, series_id) IN (
            SELECT m.bucket_start_ms, m.series_id FROM {table} m
            WHERE m.bucket_start_ms < ?1 {protect}
            ORDER BY m.bucket_start_ms, m.series_id LIMIT ?2
        )"
    );
    if let Some((tier, span)) = dependent_rollup {
        tx.execute(&sql, params![cutoff, limit, tier, span])
    } else {
        tx.execute(&sql, params![cutoff, limit])
    }
}

fn count_due_rollups(conn: &Connection, now_ms: i64) -> Result<u64, rusqlite::Error> {
    conn.query_row(
        "SELECT
           (SELECT COUNT(*) FROM rollup_dirty_buckets WHERE tier = '5m' AND bucket_start_ms < ?1)
           + (SELECT COUNT(*) FROM rollup_dirty_buckets WHERE tier = '1h' AND bucket_start_ms < ?2)",
        params![bucket_start_5m(now_ms), bucket_start_1h(now_ms)],
        |row| row.get(0),
    )
}

pub fn has_pending_dirty_in_range(
    db: &HubDb,
    node_id: &str,
    metric_ids: &[String],
    start_ms: i64,
    end_ms: i64,
    now_ms: i64,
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
                    SELECT 1 FROM rollup_dirty_buckets d JOIN metric_series s USING (series_id)
                    WHERE s.node_id = ?1 AND s.metric_id = ?2
                      AND (
                        (tier = '5m' AND bucket_start_ms >= ?3 AND bucket_start_ms < ?4)
                        OR (tier = '1h' AND bucket_start_ms >= ?5 AND bucket_start_ms < ?6)
                      )
                 )",
                params![
                    node_id,
                    mid,
                    aligned_5m_start,
                    end_ms.min(bucket_start_5m(now_ms)),
                    aligned_1h_start,
                    end_ms.min(bucket_start_1h(now_ms))
                ],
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

#[derive(Clone, Copy)]
pub struct MetricHistoryQuery<'a> {
    pub node_id: &'a str,
    pub metric_id: &'a str,
    pub labels_json: Option<&'a str>,
    pub start_ms: i64,
    pub end_ms: i64,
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
    db.with_read_conn(|conn| {
        query_stored(
            conn,
            tier,
            MetricHistoryQuery {
                node_id,
                metric_id,
                labels_json,
                start_ms,
                end_ms,
            },
        )
    })
}

fn query_stored(
    conn: &Connection,
    tier: &str,
    query: MetricHistoryQuery<'_>,
) -> Result<Vec<Metric10sRow>, rusqlite::Error> {
    let table = match tier {
        "5m" => "metrics_5m",
        "1h" => "metrics_1h",
        _ => "metrics_10s",
    };
    let filter = if query.labels_json.is_some() {
        "AND series.labels_json = ?5"
    } else {
        ""
    };
    let sql = format!(
        "SELECT series.node_id, series.metric_id, series.labels_json, metric.bucket_start_ms,
                {METRIC_VALUE_COLUMNS}
         FROM metric_series series JOIN {table} metric USING (series_id)
         WHERE series.node_id = ?1 AND series.metric_id = ?2
            AND metric.bucket_start_ms >= ?3 AND metric.bucket_start_ms < ?4
            {filter}
         ORDER BY metric.bucket_start_ms, series.labels_json"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let MetricHistoryQuery {
        node_id,
        metric_id,
        labels_json,
        start_ms,
        end_ms,
    } = query;
    let rows = if let Some(labels) = labels_json {
        stmt.query_map(
            params![node_id, metric_id, start_ms, end_ms, labels],
            map_metric_row,
        )?
    } else {
        stmt.query_map(
            params![node_id, metric_id, start_ms, end_ms],
            map_metric_row,
        )?
    };
    rows.collect()
}

pub fn query_metric_history(
    db: &HubDb,
    tier: &str,
    query: MetricHistoryQuery<'_>,
    now_ms: i64,
) -> Result<Vec<Metric10sRow>, StorageError> {
    db.with_read_conn(|conn| {
        let tx = conn.unchecked_transaction()?;
        let rows = query_history_snapshot(&tx, tier, query, now_ms)?;
        tx.commit()?;
        Ok(rows)
    })
}

fn query_history_snapshot(
    conn: &Connection,
    tier: &str,
    query: MetricHistoryQuery<'_>,
    now_ms: i64,
) -> Result<Vec<Metric10sRow>, rusqlite::Error> {
    let (lower, width) = match tier {
        "5m" => ("10s", BUCKET_5M_MS),
        "1h" => ("5m", BUCKET_1H_MS),
        _ => return query_stored(conn, tier, query),
    };
    let open = now_ms.div_euclid(width) * width;
    let mut rows = query_stored(
        conn,
        tier,
        MetricHistoryQuery {
            end_ms: query.end_ms.min(open),
            ..query
        },
    )?;
    // The just-ended bucket may be waiting for the background worker. Use its
    // lower tier only for series that have no corresponding stored result yet.
    for start in [open.saturating_sub(width), open] {
        if start < query.start_ms || start >= query.end_ms {
            continue;
        }
        let stored: std::collections::BTreeSet<_> = rows
            .iter()
            .filter(|row| row.bucket_start_ms == start)
            .map(|row| row.labels_json.as_str())
            .collect();
        let mut combined = BTreeMap::<String, (Metric10sRow, BucketDelta)>::new();
        for row in query_history_snapshot(
            conn,
            lower,
            MetricHistoryQuery {
                start_ms: start,
                end_ms: start.saturating_add(width),
                ..query
            },
            now_ms,
        )? {
            if stored.contains(row.labels_json.as_str()) {
                continue;
            }
            let delta = row_to_delta(&row);
            match combined.entry(row.labels_json.clone()) {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    entry.get_mut().1.merge_from(&delta)
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert((row, delta));
                }
            }
        }
        rows.extend(
            combined
                .into_values()
                .map(|(row, delta)| rollup_row(row, start, delta)),
        );
    }
    rows.sort_by(|left, right| {
        (left.bucket_start_ms, &left.labels_json).cmp(&(right.bucket_start_ms, &right.labels_json))
    });
    Ok(rows)
}

fn rollup_row(row: Metric10sRow, bucket_start_ms: i64, delta: BucketDelta) -> Metric10sRow {
    Metric10sRow {
        bucket_start_ms,
        unit: delta.unit,
        kind: delta.kind,
        sample_count: delta.sample_count as i64,
        covered_duration_ms: delta.covered_duration_ms as i64,
        min_val: delta.min_val,
        max_val: delta.max_val,
        weighted_sum: delta.weighted_sum,
        delta_sum: delta.delta_sum as i64,
        peak_rate: delta.peak_rate,
        ratio_num: delta.ratio_num as i64,
        ratio_den: delta.ratio_den as i64,
        last_state: delta.last_state,
        last_state_ts_ms: delta.last_state_ts_ms,
        last_restart_count: delta.last_restart_count.map(|value| value as i64),
        state_durations_json: (!delta.state_durations.is_empty())
            .then(|| serde_json::to_string(&delta.state_durations).ok())
            .flatten(),
        quality_flags: delta.quality_flags as i64,
        ..row
    }
}
