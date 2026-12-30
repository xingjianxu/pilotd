pub(crate) mod dae;
pub mod domain_hourly;
pub mod lan_client_hourly;
mod migration;
pub mod observe;
pub mod peers;
pub mod rollup;

pub use migration::{
    metric_series_backup_path, metric_series_migrated, restore_metric_series_backup,
};

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ingest::aggregate::{BucketDelta, BucketKey};

pub(crate) fn is_legacy_cpu_series(metric_id: &str, labels_json: &str) -> bool {
    pilotd_proto::is_cpu_detail_metric(metric_id)
        && serde_json::from_str::<serde_json::Value>(labels_json).is_ok_and(|labels| {
            labels
                .get("cpu")
                .and_then(|cpu| cpu.as_str())
                .is_some_and(|cpu| pilotd_proto::is_per_core_cpu_metric(metric_id, cpu))
        })
}

const MIGRATION_0001_NODE_TOKENS: &str = include_str!("../../migrations/0001_node_tokens.sql");
const MIGRATION_0002_METRICS_10S_AND_INGEST: &str =
    include_str!("../../migrations/0002_metrics_10s_and_ingest.sql");
const MIGRATION_0003_NODE_CONFIGS: &str = include_str!("../../migrations/0003_node_configs.sql");
const MIGRATION_0004_DOWNSAMPLING_TIERS: &str =
    include_str!("../../migrations/0004_downsampling_tiers.sql");
const MIGRATION_0005_LAN_CLIENT_HOURLY: &str =
    include_str!("../../migrations/0005_lan_client_hourly.sql");
const MIGRATION_0006_DOMAIN_HOURLY: &str = include_str!("../../migrations/0006_domain_hourly.sql");

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage lock poisoned")]
    LockPoisoned,
    #[error("storage migration failed: {0}")]
    Migration(String),
}

#[derive(Debug, Clone)]
pub struct SessionCommitUpdate {
    pub node_id: String,
    pub session_id: Vec<u8>,
    pub acked_seq: u64,
    pub now_ms: i64,
    pub dropped_expired_delta: u64,
    pub dropped_anomaly_delta: u64,
    pub gap_count_delta: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredModuleConfig {
    pub module_id: String,
    pub enabled: bool,
    pub interval_ms: u32,
    #[serde(default)]
    pub realtime_interval_ms: u32,
    #[serde(default)]
    pub topology_every_n: u32,
    #[serde(default)]
    pub details_allowed: bool,
    #[serde(default)]
    pub probe_targets: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct StoredNodeConfig {
    pub node_id: String,
    pub desired_version: u64,
    pub desired_modules: Vec<StoredModuleConfig>,
    pub effective_version: u64,
    pub effective_modules: Vec<StoredModuleConfig>,
    pub last_ack_status: String,
    pub last_ack_reason: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct NodeIngestSummary {
    pub dropped_expired_samples: u64,
    pub dropped_anomaly_samples: u64,
    pub gap_count: u64,
}

#[derive(Debug, Clone)]
pub struct GapRecord {
    pub node_id: String,
    pub session_id: Vec<u8>,
    pub first_seq: u64,
    pub last_seq: u64,
    pub reason: String,
    pub recorded_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct Metric10sRow {
    pub node_id: String,
    pub metric_id: String,
    pub labels_json: String,
    pub bucket_start_ms: i64,
    pub unit: i32,
    pub kind: i32,
    pub sample_count: i64,
    pub covered_duration_ms: i64,
    pub min_val: Option<f64>,
    pub max_val: Option<f64>,
    pub weighted_sum: f64,
    pub delta_sum: i64,
    pub peak_rate: Option<f64>,
    pub ratio_num: i64,
    pub ratio_den: i64,
    pub last_state: Option<String>,
    pub last_state_ts_ms: Option<i64>,
    pub last_restart_count: Option<i64>,
    pub state_durations_json: Option<String>,
    pub quality_flags: i64,
}

impl Metric10sRow {
    pub fn weighted_mean(&self) -> Option<f64> {
        if self.covered_duration_ms > 0 && self.sample_count > 0 {
            Some(self.weighted_sum / (self.covered_duration_ms as f64))
        } else {
            None
        }
    }

    pub fn effective_rate_per_sec(&self) -> Option<f64> {
        if self.covered_duration_ms > 0 && self.sample_count > 0 {
            Some((self.delta_sum as f64) / ((self.covered_duration_ms as f64) / 1000.0))
        } else {
            None
        }
    }

    pub fn loss_ppm(&self) -> Option<u32> {
        if self.ratio_den > 0 {
            let num = self.ratio_num.max(0) as u128;
            let den = self.ratio_den as u128;
            let ppm = (num * 1_000_000 + den / 2) / den;
            Some(ppm.min(1_000_000) as u32)
        } else {
            None
        }
    }
}

#[derive(Clone)]
pub struct HubDb {
    pub(crate) peers: Arc<Mutex<peers::Live>>,
    path: PathBuf,
    conn: Arc<Mutex<Connection>>,
    read_conn: Arc<Mutex<Connection>>,
    raw_retention_floor_ms: Arc<AtomicI64>,
}

impl HubDb {
    pub fn open(path: &Path, synchronous: &str) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let is_new = !path.exists() || fs::metadata(path)?.len() == 0;
        let mut conn = Connection::open(path)?;
        if path.exists() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }

        let sync_mode = match synchronous {
            "FULL" => "FULL",
            _ => "NORMAL",
        };
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;")?;
        apply_migrations(&conn)?;
        if !migration::is_compact(&conn)? {
            if is_new {
                migration::apply_compact_schema(&conn)?;
            } else {
                migration::upgrade_legacy_db(&conn, &path.canonicalize()?)?;
                conn.close().map_err(|(_, err)| err)?;
                conn = Connection::open(path)?;
            }
        }
        apply_migration(
            &conn,
            "0008_metric_retention_progress",
            include_str!("../../migrations/0008_metric_retention_progress.sql"),
        )?;

        apply_migration(
            &conn,
            "0009_lan_peers",
            include_str!("../../migrations/0009_lan_peers.sql"),
        )?;
        apply_migration(
            &conn,
            "0010_dae_selections",
            include_str!("../../migrations/0010_dae_selections.sql"),
        )?;
        conn.execute_batch(&format!(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous={sync_mode};
             PRAGMA wal_autocheckpoint=1000;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;"
        ))?;

        // Separate read-only WAL connection so auth/status/query reads never block behind commits.
        let read_conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        read_conn.execute_batch(
            "PRAGMA query_only=ON;
             PRAGMA busy_timeout=5000;",
        )?;
        let raw_retention_floor_ms = conn
            .query_row(
                "SELECT raw_floor_ms FROM metric_retention_progress WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(i64::MIN);
        Ok(Self {
            path: path.to_path_buf(),
            peers: Default::default(),
            conn: Arc::new(Mutex::new(conn)),
            read_conn: Arc::new(Mutex::new(read_conn)),
            raw_retention_floor_ms: Arc::new(AtomicI64::new(raw_retention_floor_ms)),
        })
    }

    pub(crate) fn raw_retention_floor(&self) -> i64 {
        self.raw_retention_floor_ms.load(Ordering::Relaxed)
    }

    pub(crate) fn advance_raw_retention_floor(&self, floor_ms: i64) {
        self.raw_retention_floor_ms
            .fetch_max(floor_ms, Ordering::Relaxed);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn db_size_bytes(&self) -> u64 {
        let main = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        let wal = fs::metadata(format!("{}-wal", self.path.display()))
            .map(|m| m.len())
            .unwrap_or(0);
        main.saturating_add(wal)
    }

    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
    ) -> Result<T, StorageError> {
        let guard = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        Ok(f(&guard)?)
    }

    pub fn with_read_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, rusqlite::Error>,
    ) -> Result<T, StorageError> {
        let guard = self
            .read_conn
            .lock()
            .map_err(|_| StorageError::LockPoisoned)?;
        Ok(f(&guard)?)
    }

    pub fn load_session_acked_seq(
        &self,
        node_id: &str,
        session_id: &[u8],
    ) -> Result<u64, StorageError> {
        self.with_read_conn(|conn| {
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT acked_seq FROM ingest_sessions WHERE node_id = ?1 AND session_id = ?2",
                    params![node_id, session_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(seq.unwrap_or(0).max(0) as u64)
        })
    }

    pub fn commit_ingest_batch(
        &self,
        buckets: &BTreeMap<BucketKey, BucketDelta>,
        gaps: &[GapRecord],
        sessions: &[SessionCommitUpdate],
    ) -> Result<(), StorageError> {
        let empty = BTreeMap::new();
        self.commit_ingest_batch_with_hourly(
            buckets,
            &empty,
            lan_client_hourly::DEFAULT_MAX_DIMENSIONS_PER_NODE_HOUR,
            gaps,
            sessions,
        )
    }

    pub fn commit_ingest_batch_with_hourly(
        &self,
        buckets: &BTreeMap<BucketKey, BucketDelta>,
        lan_client_deltas: &BTreeMap<
            lan_client_hourly::LanClientHourlyKey,
            lan_client_hourly::LanClientHourlyDelta,
        >,
        lan_client_max_dims_per_node_hour: usize,
        gaps: &[GapRecord],
        sessions: &[SessionCommitUpdate],
    ) -> Result<(), StorageError> {
        let empty_domains = BTreeMap::new();
        self.commit_ingest_batch_with_all_hourly(
            buckets,
            lan_client_deltas,
            lan_client_max_dims_per_node_hour,
            &empty_domains,
            domain_hourly::DEFAULT_MAX_DOMAINS_PER_NODE_HOUR,
            &[],
            &[],
            gaps,
            sessions,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_ingest_batch_with_all_hourly(
        &self,
        buckets: &BTreeMap<BucketKey, BucketDelta>,
        lan_client_deltas: &BTreeMap<
            lan_client_hourly::LanClientHourlyKey,
            lan_client_hourly::LanClientHourlyDelta,
        >,
        lan_client_max_dims_per_node_hour: usize,
        domain_deltas: &BTreeMap<domain_hourly::DomainHourlyKey, domain_hourly::DomainHourlyDelta>,
        domain_max_dims_per_node_hour: usize,
        windows: &[peers::Window],
        dae_selections: &[dae::SelectionEvent],
        gaps: &[GapRecord],
        sessions: &[SessionCommitUpdate],
    ) -> Result<(), StorageError> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;

            let mark_ts = sessions.first().map(|s| s.now_ms).unwrap_or(0);
            let mut current_series = None;
            let mut last_scheduled = None;
            let mut dae_budget = dae::SeriesBudget::default();
            for (key, delta) in buckets {
                if !dae_budget.admit(&tx, key)? {
                    continue;
                }
                let identity = (key.node_id.as_str(), key.metric_id.as_str(), key.labels_json.as_str());
                let series_id = match current_series {
                    Some((previous, series_id)) if previous == identity => series_id,
                    _ => {
                        let series_id = resolve_series_id(&tx, identity)?;
                        current_series = Some((identity, series_id));
                        series_id
                    }
                };
                upsert_bucket(&tx, series_id, key.bucket_start_ms, delta)?;
                let bucket_start = rollup::bucket_start_5m(key.bucket_start_ms);
                if last_scheduled != Some((series_id, bucket_start)) {
                    rollup::schedule_rollup_bucket(&tx, "5m", series_id, bucket_start, mark_ts)?;
                    last_scheduled = Some((series_id, bucket_start));
                }
            }

            lan_client_hourly::upsert_lan_client_hourly_tx(
                &tx,
                lan_client_deltas,
                lan_client_max_dims_per_node_hour,
            )?;

            domain_hourly::upsert_domain_hourly_tx(
                &tx,
                domain_deltas,
                domain_max_dims_per_node_hour,
            )?;

            peers::write(&tx, windows)?;
            dae::write(&tx, dae_selections)?;
            for gap in gaps {
                tx.execute(
                    "INSERT OR IGNORE INTO sequence_gaps
                     (node_id, session_id, first_seq, last_seq, reason, recorded_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        gap.node_id,
                        gap.session_id.as_slice(),
                        gap.first_seq as i64,
                        gap.last_seq as i64,
                        gap.reason,
                        gap.recorded_at_ms,
                    ],
                )?;
            }

            for sess in sessions {
                tx.execute(
                    "INSERT INTO ingest_sessions
                     (node_id, session_id, acked_seq, first_seen_at_ms, updated_at_ms,
                      dropped_expired_samples, dropped_anomaly_samples, gap_count)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7)
                     ON CONFLICT(node_id, session_id) DO UPDATE SET
                       acked_seq = MAX(ingest_sessions.acked_seq, excluded.acked_seq),
                       updated_at_ms = excluded.updated_at_ms,
                       dropped_expired_samples = ingest_sessions.dropped_expired_samples + excluded.dropped_expired_samples,
                       dropped_anomaly_samples = ingest_sessions.dropped_anomaly_samples + excluded.dropped_anomaly_samples,
                       gap_count = ingest_sessions.gap_count + excluded.gap_count",
                    params![
                        sess.node_id,
                        sess.session_id.as_slice(),
                        sess.acked_seq as i64,
                        sess.now_ms,
                        sess.dropped_expired_delta as i64,
                        sess.dropped_anomaly_delta as i64,
                        sess.gap_count_delta as i64,
                    ],
                )?;
            }

            tx.commit()?;
            Ok(())
        })
    }

    pub fn query_metrics_10s(
        &self,
        node_id: &str,
        metric_id: &str,
        labels_json: Option<&str>,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<Metric10sRow>, StorageError> {
        rollup::query_tier_metrics(
            self,
            "10s",
            node_id,
            metric_id,
            labels_json,
            start_ms,
            end_ms,
        )
    }

    pub fn query_sequence_gaps(
        &self,
        node_id: Option<&str>,
    ) -> Result<Vec<GapRecord>, StorageError> {
        match node_id {
            Some(id) => self.read_gaps("WHERE node_id = ?1 ORDER BY id", [id]),
            None => self.read_gaps("ORDER BY id", []),
        }
    }

    pub(crate) fn recent_sequence_gaps(
        &self,
        node_id: &str,
        limit: u32,
    ) -> Result<Vec<GapRecord>, StorageError> {
        self.read_gaps(
            "WHERE node_id = ?1 ORDER BY id DESC LIMIT ?2",
            params![node_id, limit],
        )
    }

    pub(crate) fn sequence_gaps_in_range(
        &self,
        node_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<GapRecord>, StorageError> {
        self.read_gaps(
            "WHERE node_id = ?1 AND recorded_at_ms BETWEEN ?2 AND ?3 ORDER BY id",
            params![node_id, start_ms, end_ms],
        )
    }

    fn read_gaps(
        &self,
        clause: &'static str,
        args: impl rusqlite::Params,
    ) -> Result<Vec<GapRecord>, StorageError> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT node_id, session_id, first_seq, last_seq, reason, recorded_at_ms
                 FROM sequence_gaps {clause}"
            ))?;
            let rows = stmt.query_map(args, |row| {
                Ok(GapRecord {
                    node_id: row.get(0)?,
                    session_id: row.get(1)?,
                    first_seq: row.get::<_, i64>(2)?.max(0) as u64,
                    last_seq: row.get::<_, i64>(3)?.max(0) as u64,
                    reason: row.get(4)?,
                    recorded_at_ms: row.get(5)?,
                })
            })?;
            rows.collect()
        })
    }

    pub fn save_desired_node_config(
        &self,
        node_id: &str,
        modules: &[StoredModuleConfig],
        now_ms: i64,
    ) -> Result<StoredNodeConfig, StorageError> {
        let json = serde_json::to_string(modules).unwrap_or_else(|_| "[]".to_string());
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let current_ver: u64 = tx
                .query_row(
                    "SELECT desired_version FROM node_configs WHERE node_id = ?1",
                    [node_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .unwrap_or(0)
                .max(0) as u64;
            let next_ver = current_ver.saturating_add(1);
            tx.execute(
                "INSERT INTO node_configs
                 (node_id, desired_version, desired_modules_json, effective_version, effective_modules_json,
                  last_ack_status, last_ack_reason, updated_at_ms)
                 VALUES (?1, ?2, ?3, 0, '[]', 'pending', '', ?4)
                 ON CONFLICT(node_id) DO UPDATE SET
                   desired_version = excluded.desired_version,
                   desired_modules_json = excluded.desired_modules_json,
                   last_ack_status = 'pending',
                   last_ack_reason = '',
                   updated_at_ms = excluded.updated_at_ms",
                params![node_id, next_ver as i64, json, now_ms],
            )?;
            let row = tx.query_row(
                "SELECT node_id, desired_version, desired_modules_json, effective_version,
                        effective_modules_json, last_ack_status, last_ack_reason, updated_at_ms
                 FROM node_configs WHERE node_id = ?1",
                [node_id],
                map_node_config_row,
            )?;
            tx.commit()?;
            Ok(row)
        })
    }

    pub fn record_node_config_ack(
        &self,
        node_id: &str,
        version: u64,
        status: &str,
        effective_modules: &[StoredModuleConfig],
        reason: &str,
        now_ms: i64,
    ) -> Result<(), StorageError> {
        let eff_json =
            serde_json::to_string(effective_modules).unwrap_or_else(|_| "[]".to_string());
        let accepted = matches!(status, "applied" | "clamped");
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let exists: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT desired_version, effective_version FROM node_configs WHERE node_id = ?1",
                    [node_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((_desired_ver, cur_eff)) = exists {
                if accepted && (version as i64) >= cur_eff {
                    tx.execute(
                        "UPDATE node_configs
                         SET effective_version = ?1, effective_modules_json = ?2,
                             last_ack_status = ?3, last_ack_reason = ?4, updated_at_ms = ?5
                         WHERE node_id = ?6",
                        params![version as i64, eff_json, status, reason, now_ms, node_id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE node_configs
                         SET last_ack_status = ?1, last_ack_reason = ?2, updated_at_ms = ?3
                         WHERE node_id = ?4",
                        params![status, reason, now_ms, node_id],
                    )?;
                }
            } else {
                let eff_ver = if accepted { version as i64 } else { 0 };
                let eff_mod_json = if accepted { eff_json.as_str() } else { "[]" };
                tx.execute(
                    "INSERT INTO node_configs
                     (node_id, desired_version, desired_modules_json, effective_version, effective_modules_json,
                      last_ack_status, last_ack_reason, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        node_id,
                        version as i64,
                        eff_mod_json,
                        eff_ver,
                        eff_mod_json,
                        status,
                        reason,
                        now_ms
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn get_node_config(&self, node_id: &str) -> Result<Option<StoredNodeConfig>, StorageError> {
        self.with_read_conn(|conn| {
            conn.query_row(
                "SELECT node_id, desired_version, desired_modules_json, effective_version,
                        effective_modules_json, last_ack_status, last_ack_reason, updated_at_ms
                 FROM node_configs WHERE node_id = ?1",
                [node_id],
                map_node_config_row,
            )
            .optional()
        })
    }

    pub fn list_node_configs(&self) -> Result<Vec<StoredNodeConfig>, StorageError> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT node_id, desired_version, desired_modules_json, effective_version,
                        effective_modules_json, last_ack_status, last_ack_reason, updated_at_ms
                 FROM node_configs ORDER BY node_id ASC",
            )?;
            let mut out = Vec::new();
            let rows = stmt.query_map([], map_node_config_row)?;
            for r in rows {
                out.push(r?);
            }
            Ok(out)
        })
    }

    pub fn query_node_ingest_summary(
        &self,
        node_id: &str,
    ) -> Result<NodeIngestSummary, StorageError> {
        self.with_read_conn(|conn| {
            let row = conn.query_row(
                "SELECT COALESCE(SUM(dropped_expired_samples), 0),
                        COALESCE(SUM(dropped_anomaly_samples), 0),
                        COALESCE(SUM(gap_count), 0)
                 FROM ingest_sessions WHERE node_id = ?1",
                [node_id],
                |r| {
                    Ok(NodeIngestSummary {
                        dropped_expired_samples: r.get::<_, i64>(0)?.max(0) as u64,
                        dropped_anomaly_samples: r.get::<_, i64>(1)?.max(0) as u64,
                        gap_count: r.get::<_, i64>(2)?.max(0) as u64,
                    })
                },
            )?;
            Ok(row)
        })
    }
}

pub(crate) const METRIC_VALUE_COLUMNS: &str = concat!(
    "unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum, delta_sum, ",
    "peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms, last_restart_count, ",
    "state_durations_json, quality_flags",
);

fn map_node_config_row(r: &rusqlite::Row<'_>) -> Result<StoredNodeConfig, rusqlite::Error> {
    let desired_json: String = r.get(2)?;
    let effective_json: String = r.get(4)?;
    Ok(StoredNodeConfig {
        node_id: r.get(0)?,
        desired_version: r.get::<_, i64>(1)?.max(0) as u64,
        desired_modules: serde_json::from_str(&desired_json).unwrap_or_default(),
        effective_version: r.get::<_, i64>(3)?.max(0) as u64,
        effective_modules: serde_json::from_str(&effective_json).unwrap_or_default(),
        last_ack_status: r.get(5)?,
        last_ack_reason: r.get(6)?,
        updated_at_ms: r.get(7)?,
    })
}

pub(crate) fn map_metric_row(r: &rusqlite::Row<'_>) -> Result<Metric10sRow, rusqlite::Error> {
    Ok(Metric10sRow {
        node_id: r.get(0)?,
        metric_id: r.get(1)?,
        labels_json: r.get(2)?,
        bucket_start_ms: r.get(3)?,
        unit: r.get(4)?,
        kind: r.get(5)?,
        sample_count: r.get(6)?,
        covered_duration_ms: r.get(7)?,
        min_val: r.get(8)?,
        max_val: r.get(9)?,
        weighted_sum: r.get(10)?,
        delta_sum: r.get(11)?,
        peak_rate: r.get(12)?,
        ratio_num: r.get(13)?,
        ratio_den: r.get(14)?,
        last_state: r.get(15)?,
        last_state_ts_ms: r.get(16)?,
        last_restart_count: r.get(17)?,
        state_durations_json: r.get(18)?,
        quality_flags: r.get(19)?,
    })
}

struct ExistingBucket {
    sample_count: i64,
    covered_duration_ms: i64,
    min_val: Option<f64>,
    max_val: Option<f64>,
    weighted_sum: f64,
    delta_sum: i64,
    peak_rate: Option<f64>,
    ratio_num: i64,
    ratio_den: i64,
    last_state: Option<String>,
    last_state_ts_ms: Option<i64>,
    last_restart_count: Option<i64>,
    state_durations_json: Option<String>,
    quality_flags: i64,
}

fn resolve_series_id(
    tx: &Transaction<'_>,
    identity: (&str, &str, &str),
) -> Result<i64, rusqlite::Error> {
    let args = params![identity.0, identity.1, identity.2];
    if let Some(id) = tx.prepare_cached(
        "SELECT series_id FROM metric_series WHERE node_id = ?1 AND metric_id = ?2 AND labels_json = ?3",
    )?.query_row(args, |row| row.get(0)).optional()? {
        return Ok(id);
    }
    tx.prepare_cached(
        "INSERT INTO metric_series (node_id, metric_id, labels_json) VALUES (?1, ?2, ?3) RETURNING series_id",
    )?.query_row(args, |row| row.get(0))
}

fn upsert_bucket(
    tx: &rusqlite::Transaction<'_>,
    series_id: i64,
    bucket_start_ms: i64,
    delta: &BucketDelta,
) -> Result<(), rusqlite::Error> {
    let existing: Option<ExistingBucket> = tx
        .query_row(
            "SELECT sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
                    delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
                    last_restart_count, state_durations_json, quality_flags
             FROM metrics_10s
             WHERE bucket_start_ms = ?1 AND series_id = ?2",
            params![bucket_start_ms, series_id],
            |r| {
                Ok(ExistingBucket {
                    sample_count: r.get(0)?,
                    covered_duration_ms: r.get(1)?,
                    min_val: r.get(2)?,
                    max_val: r.get(3)?,
                    weighted_sum: r.get(4)?,
                    delta_sum: r.get(5)?,
                    peak_rate: r.get(6)?,
                    ratio_num: r.get(7)?,
                    ratio_den: r.get(8)?,
                    last_state: r.get(9)?,
                    last_state_ts_ms: r.get(10)?,
                    last_restart_count: r.get(11)?,
                    state_durations_json: r.get(12)?,
                    quality_flags: r.get(13)?,
                })
            },
        )
        .optional()?;

    if let Some(ex) = existing {
        let new_sc = ex.sample_count.saturating_add(delta.sample_count as i64);
        let new_cov = ex
            .covered_duration_ms
            .saturating_add(delta.covered_duration_ms as i64);
        let new_min = match (ex.min_val, delta.min_val) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let new_max = match (ex.max_val, delta.max_val) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let new_wsum = ex.weighted_sum + delta.weighted_sum;
        let new_dsum = ex.delta_sum.saturating_add(delta.delta_sum as i64);
        let new_peak = match (ex.peak_rate, delta.peak_rate) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let new_rnum = ex.ratio_num.saturating_add(delta.ratio_num as i64);
        let new_rden = ex.ratio_den.saturating_add(delta.ratio_den as i64);

        let (new_state, new_state_ts, new_restarts) = match (
            &delta.last_state,
            delta.last_state_ts_ms,
            ex.last_state_ts_ms,
        ) {
            (Some(s), Some(ts), Some(old_ts)) if ts >= old_ts => (
                Some(s.clone()),
                Some(ts),
                delta.last_restart_count.map(|v| v as i64),
            ),
            (Some(s), Some(ts), None) => (
                Some(s.clone()),
                Some(ts),
                delta.last_restart_count.map(|v| v as i64),
            ),
            _ => (ex.last_state, ex.last_state_ts_ms, ex.last_restart_count),
        };

        let merged_sd_json =
            merge_state_durations_json(ex.state_durations_json.as_deref(), &delta.state_durations);
        let new_qflags = ex.quality_flags | (delta.quality_flags as i64);

        tx.execute(
            "UPDATE metrics_10s
             SET sample_count = ?1, covered_duration_ms = ?2, min_val = ?3, max_val = ?4,
                 weighted_sum = ?5, delta_sum = ?6, peak_rate = ?7, ratio_num = ?8, ratio_den = ?9,
                 last_state = ?10, last_state_ts_ms = ?11, last_restart_count = ?12,
                 state_durations_json = ?13, quality_flags = ?14
             WHERE bucket_start_ms = ?15 AND series_id = ?16",
            params![
                new_sc,
                new_cov,
                new_min,
                new_max,
                new_wsum,
                new_dsum,
                new_peak,
                new_rnum,
                new_rden,
                new_state,
                new_state_ts,
                new_restarts,
                merged_sd_json,
                new_qflags,
                bucket_start_ms,
                series_id,
            ],
        )?;
    } else {
        let sd_json = if delta.state_durations.is_empty() {
            None
        } else {
            serde_json::to_string(&delta.state_durations).ok()
        };
        tx.execute(
            "INSERT INTO metrics_10s
             (bucket_start_ms, series_id, unit, kind,
              sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
              delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
              last_restart_count, state_durations_json, quality_flags)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                bucket_start_ms,
                series_id,
                delta.unit,
                delta.kind,
                delta.sample_count as i64,
                delta.covered_duration_ms as i64,
                delta.min_val,
                delta.max_val,
                delta.weighted_sum,
                delta.delta_sum as i64,
                delta.peak_rate,
                delta.ratio_num as i64,
                delta.ratio_den as i64,
                delta.last_state,
                delta.last_state_ts_ms,
                delta.last_restart_count.map(|v| v as i64),
                sd_json,
                delta.quality_flags as i64,
            ],
        )?;
    }
    Ok(())
}

fn merge_state_durations_json(
    existing_json: Option<&str>,
    added: &BTreeMap<String, u64>,
) -> Option<String> {
    if added.is_empty() {
        return existing_json.map(str::to_string);
    }
    let mut map: BTreeMap<String, u64> = existing_json
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    for (k, v) in added {
        *map.entry(k.clone()).or_insert(0) += *v;
    }
    serde_json::to_string(&map).ok()
}

fn apply_migrations(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version TEXT PRIMARY KEY,
             applied_at_ms INTEGER NOT NULL DEFAULT (CAST(unixepoch('subsec') * 1000 AS INTEGER))
         );",
    )?;
    let migrations: &[(&str, &str)] = &[
        ("0001_node_tokens", MIGRATION_0001_NODE_TOKENS),
        (
            "0002_metrics_10s_and_ingest",
            MIGRATION_0002_METRICS_10S_AND_INGEST,
        ),
        ("0003_node_configs", MIGRATION_0003_NODE_CONFIGS),
        ("0004_downsampling_tiers", MIGRATION_0004_DOWNSAMPLING_TIERS),
        ("0005_lan_client_hourly", MIGRATION_0005_LAN_CLIENT_HOURLY),
        ("0006_domain_hourly", MIGRATION_0006_DOMAIN_HOURLY),
    ];
    for (version, sql) in migrations {
        apply_migration(conn, version, sql)?;
    }
    Ok(())
}

fn apply_migration(conn: &Connection, version: &str, sql: &str) -> Result<(), rusqlite::Error> {
    let applied: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
        [version],
        |row| row.get(0),
    )?;
    if !applied {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_migrations (version) VALUES (?1)",
            [version],
        )?;
        tx.commit()?;
    }
    Ok(())
}
