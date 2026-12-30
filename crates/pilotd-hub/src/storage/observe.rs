use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use ts_rs::TS;

use crate::config::{HistoryRetention, DAY_MS, HOUR_MS};

use super::migration::available_bytes;
use super::rollup::{bucket_start_1h, bucket_start_5m, BUCKET_1H_MS, BUCKET_5M_MS};
use super::HubDb;

const FILE_SAMPLE_INTERVAL: Duration = Duration::from_secs(60);
const TABLE_SAMPLE_INTERVAL: Duration = Duration::from_secs(900);
const HOURS_24_MS: i64 = DAY_MS;
const MAX_FILE_SAMPLES: usize = 25 * 60 + 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct StorageFileSampleDto {
    #[ts(type = "number")]
    pub sampled_at_ms: i64,
    #[ts(type = "number")]
    pub database_bytes: u64,
    #[ts(type = "number")]
    pub wal_bytes: u64,
    #[ts(type = "number | null")]
    pub disk_available_bytes: Option<u64>,
    #[ts(type = "number | null")]
    pub free_pages: Option<u64>,
    #[ts(type = "number | null")]
    pub write_bytes_per_sec: Option<f64>,
    #[ts(type = "number | null")]
    pub growth_1h_bytes: Option<i64>,
    #[ts(type = "number | null")]
    pub growth_24h_bytes: Option<i64>,
    #[ts(type = "number | null")]
    pub pending_rollups: Option<u64>,
    #[ts(type = "number | null")]
    pub oldest_rollup_age_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct StorageObjectSizeDto {
    pub name: String,
    #[ts(type = "number")]
    pub table_bytes: u64,
    #[ts(type = "number")]
    pub index_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NodeStorageCapacityDto {
    pub node_id: String,
    #[ts(type = "number")]
    pub active_series: u64,
    #[ts(type = "number | null")]
    pub estimated_steady_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct StorageCheckpointDto {
    pub busy: bool,
    #[ts(type = "number")]
    pub wal_frames: i64,
    #[ts(type = "number")]
    pub checkpointed_frames: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct StorageTableSampleDto {
    #[ts(type = "number")]
    pub sampled_at_ms: i64,
    pub objects: Vec<StorageObjectSizeDto>,
    pub nodes: Vec<NodeStorageCapacityDto>,
    pub checkpoint: Option<StorageCheckpointDto>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct StorageCapacityDto {
    #[serde(default)]
    pub retention: StorageRetentionDto,
    pub files: StorageFileSampleDto,
    pub tables: Option<StorageTableSampleDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct StorageRetentionDto {
    #[ts(type = "number")]
    pub retention_10s_hours: i64,
    #[ts(type = "number")]
    pub retention_5m_days: i64,
    #[ts(type = "number")]
    pub retention_1h_days: i64,
}

impl From<HistoryRetention> for StorageRetentionDto {
    fn from(retention: HistoryRetention) -> Self {
        Self {
            retention_10s_hours: retention.raw_ms / HOUR_MS,
            retention_5m_days: retention.five_min_ms / DAY_MS,
            retention_1h_days: retention.hourly_ms / DAY_MS,
        }
    }
}

impl Default for StorageRetentionDto {
    fn default() -> Self {
        HistoryRetention::DEFAULT.into()
    }
}

#[derive(Clone)]
pub(crate) struct StorageObserver {
    cached: Arc<RwLock<StorageCapacityDto>>,
}

struct FileSampleHistory {
    sizes: VecDeque<(Instant, u64)>,
    last_write: Option<(Instant, u64)>,
}

impl FileSampleHistory {
    fn record_size(&mut self, now: Instant, bytes: u64) -> (Option<i64>, Option<i64>) {
        let growth = |interval| {
            let previous = self.sizes.iter().rev().find(|(at, _)| {
                let age = now.duration_since(*at);
                age >= interval && age <= interval + 2 * FILE_SAMPLE_INTERVAL
            });
            previous.map(|(_, previous)| {
                (i128::from(bytes) - i128::from(*previous))
                    .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
            })
        };
        let result = (
            growth(Duration::from_secs(3600)),
            growth(Duration::from_secs(86400)),
        );
        while self.sizes.len() >= MAX_FILE_SAMPLES {
            self.sizes.pop_front();
        }
        self.sizes.push_back((now, bytes));
        result
    }

    fn record_writes(&mut self, now: Instant, bytes: Option<u64>) -> Option<f64> {
        let current = (now, bytes?);
        let (previous_at, previous_bytes) = self.last_write.replace(current)?;
        let delta = current.1.checked_sub(previous_bytes)?;
        let seconds = now.duration_since(previous_at).as_secs_f64();
        (seconds > 0.0).then(|| delta as f64 / seconds)
    }
}

impl StorageObserver {
    pub fn new(db: &HubDb, now_ms: i64, retention: HistoryRetention) -> Self {
        Self {
            cached: Arc::new(RwLock::new(StorageCapacityDto {
                retention: retention.into(),
                files: sample_files(db.path(), now_ms),
                tables: None,
            })),
        }
    }

    pub fn snapshot(&self) -> StorageCapacityDto {
        self.cached
            .read()
            .expect("storage observation cache")
            .clone()
    }

    pub fn files(&self) -> StorageFileSampleDto {
        self.cached
            .read()
            .expect("storage observation cache")
            .files
            .clone()
    }

    pub async fn run(
        &self,
        db: HubDb,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        retention: HistoryRetention,
        cancel: CancellationToken,
    ) {
        let mut history = FileSampleHistory {
            sizes: VecDeque::new(),
            last_write: None,
        };
        let first = self.files();
        history.record_size(
            Instant::now(),
            first.database_bytes.saturating_add(first.wal_bytes),
        );
        history.record_writes(Instant::now(), process_write_bytes());
        let mut file_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + FILE_SAMPLE_INTERVAL,
            FILE_SAMPLE_INTERVAL,
        );
        let mut table_tick = tokio::time::interval(TABLE_SAMPLE_INTERVAL);
        file_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        table_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = file_tick.tick() => {
                    let path = db.path().to_owned();
                    let now_ms = clock();
                    let result = tokio::task::spawn_blocking(move || (sample_files(&path, now_ms), process_write_bytes())).await;
                    if let Ok((mut sample, writes)) = result {
                        let now = Instant::now();
                        (sample.growth_1h_bytes, sample.growth_24h_bytes) =
                            history.record_size(now, sample.database_bytes.saturating_add(sample.wal_bytes));
                        sample.write_bytes_per_sec = history.record_writes(now, writes);
                        self.cached.write().expect("storage observation cache").files = sample;
                    }
                    file_tick.reset();
                }
                _ = table_tick.tick() => {
                    let path = db.path().to_owned();
                    let now_ms = clock();
                    match tokio::task::spawn_blocking(move || sample_tables(&path, now_ms, retention)).await {
                        Ok(Ok(sample)) => self.cached.write().expect("storage observation cache").tables = Some(sample),
                        Ok(Err(err)) => warn!(error = %err, "SQLite capacity sampling failed"),
                        Err(err) => warn!(error = %err, "SQLite capacity sampler stopped"),
                    }
                    table_tick.reset();
                }
            }
        }
    }
}

fn file_bytes(path: &Path) -> u64 {
    fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn open_read(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

fn sample_files(path: &Path, now_ms: i64) -> StorageFileSampleDto {
    let mut wal: OsString = path.as_os_str().to_owned();
    wal.push("-wal");
    let mut files = StorageFileSampleDto {
        sampled_at_ms: now_ms,
        database_bytes: file_bytes(path),
        wal_bytes: file_bytes(&PathBuf::from(wal)),
        disk_available_bytes: path
            .parent()
            .and_then(|parent| available_bytes(parent).ok()),
        ..Default::default()
    };
    if let Ok(connection) = open_read(path) {
        files.free_pages = connection
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))
            .ok();
        if let Ok((pending, oldest)) = rollup_backlog(&connection, now_ms) {
            files.pending_rollups = Some(pending);
            files.oldest_rollup_age_ms = oldest.map(|since| now_ms.saturating_sub(since).max(0));
        }
    }
    files
}

fn process_write_bytes() -> Option<u64> {
    let io = fs::read_to_string("/proc/self/io").ok()?;
    io.lines()
        .find_map(|line| line.strip_prefix("write_bytes:")?.trim().parse().ok())
}

fn rollup_backlog(connection: &Connection, now_ms: i64) -> rusqlite::Result<(u64, Option<i64>)> {
    connection.query_row(
        "SELECT SUM(items), MIN(due_since) FROM (
            SELECT COUNT(*) items, MIN(MAX(marked_at_ms, bucket_start_ms + ?3)) due_since
            FROM rollup_dirty_buckets WHERE tier = '5m' AND bucket_start_ms < ?1
            UNION ALL
            SELECT COUNT(*), MIN(MAX(marked_at_ms, bucket_start_ms + ?4))
            FROM rollup_dirty_buckets WHERE tier = '1h' AND bucket_start_ms < ?2
         )",
        params![
            bucket_start_5m(now_ms),
            bucket_start_1h(now_ms),
            BUCKET_5M_MS,
            BUCKET_1H_MS
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

fn sample_tables(
    path: &Path,
    now_ms: i64,
    retention: HistoryRetention,
) -> rusqlite::Result<StorageTableSampleDto> {
    let connection = open_read(path)?;
    let read = connection.unchecked_transaction()?;
    let mut sizes = {
        let mut stmt = read.prepare("SELECT name, pgsize FROM dbstat WHERE aggregate = TRUE")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
        })?;
        rows.collect::<rusqlite::Result<BTreeMap<_, _>>>()?
    };
    let mut objects = Vec::new();
    let mut estimated_bytes_per_series = Some(0.0);
    for (table, width_ms, retention) in [
        (
            "metrics_10s",
            crate::ingest::aggregate::BUCKET_30S_MS,
            retention.raw_ms,
        ),
        ("metrics_5m", BUCKET_5M_MS, retention.five_min_ms),
        ("metrics_1h", BUCKET_1H_MS, retention.hourly_ms),
    ] {
        let table_bytes = sizes.remove(table).unwrap_or(0);
        let index_bytes = sizes
            .remove(&format!("idx_{table}_series_bucket"))
            .unwrap_or(0);
        let (rows, series, first, last): (u64, u64, Option<i64>, Option<i64>) = read.query_row(
            &format!("SELECT COUNT(*), COUNT(DISTINCT series_id), MIN(bucket_start_ms), MAX(bucket_start_ms) FROM {table}"),
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        estimated_bytes_per_series = estimated_bytes_per_series.and_then(|total| {
            if rows == 0 || series == 0 {
                return None;
            }
            let bucket_count = last?
                .saturating_sub(first?)
                .div_euclid(width_ms)
                .saturating_add(1);
            let density = (rows as f64 / (series as f64 * bucket_count as f64)).min(1.0);
            let bytes_per_row = (table_bytes + index_bytes) as f64 / rows as f64;
            Some(total + density * bytes_per_row * (retention as f64 / width_ms as f64))
        });
        objects.push(StorageObjectSizeDto {
            name: table.to_owned(),
            table_bytes,
            index_bytes,
        });
    }
    let dictionary = StorageObjectSizeDto {
        name: "metric_series".into(),
        table_bytes: sizes.remove("metric_series").unwrap_or(0),
        index_bytes: sizes
            .remove("sqlite_autoindex_metric_series_1")
            .unwrap_or(0),
    };
    let series_count: u64 =
        read.query_row("SELECT COUNT(*) FROM metric_series", [], |row| row.get(0))?;
    if series_count > 0 {
        estimated_bytes_per_series = estimated_bytes_per_series.map(|estimate| {
            estimate
                + (dictionary.table_bytes + dictionary.index_bytes) as f64 / series_count as f64
        });
    }
    objects.push(dictionary);
    for (table, index) in [
        ("dae_selection_events", "dae_selection_events_retention"),
        ("lan_peer_keys", "sqlite_autoindex_lan_peer_keys_1"),
        ("lan_peer_buckets", "lan_peer_history"),
        ("lan_peer_coverage", "lan_peer_scope"),
    ] {
        objects.push(StorageObjectSizeDto {
            name: table.into(),
            table_bytes: sizes.remove(table).unwrap_or(0),
            index_bytes: sizes.remove(index).unwrap_or(0),
        });
    }
    let nodes = {
        let mut stmt = read.prepare(
            "SELECT s.node_id, COUNT(*) FROM metric_series s
             WHERE EXISTS(SELECT 1 FROM metrics_10s WHERE series_id = s.series_id AND bucket_start_ms >= ?1)
                OR EXISTS(SELECT 1 FROM metrics_5m WHERE series_id = s.series_id AND bucket_start_ms >= ?1)
                OR EXISTS(SELECT 1 FROM metrics_1h WHERE series_id = s.series_id AND bucket_start_ms >= ?1)
             GROUP BY s.node_id ORDER BY s.node_id",
        )?;
        let rows = stmt.query_map([now_ms.saturating_sub(HOURS_24_MS)], |row| {
            let active_series: u64 = row.get(1)?;
            Ok(NodeStorageCapacityDto {
                node_id: row.get(0)?,
                active_series,
                estimated_steady_bytes: estimated_bytes_per_series
                    .map(|bytes| (bytes * active_series as f64).round() as u64),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    read.commit()?;
    Ok(StorageTableSampleDto {
        sampled_at_ms: now_ms,
        objects,
        nodes,
        checkpoint: checkpoint(path).ok(),
    })
}

fn checkpoint(path: &Path) -> rusqlite::Result<StorageCheckpointDto> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    connection.busy_timeout(Duration::ZERO)?;
    connection.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
        Ok(StorageCheckpointDto {
            busy: row.get::<_, i64>(0)? != 0,
            wal_frames: row.get(1)?,
            checkpointed_frames: row.get(2)?,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_waits_for_the_requested_horizon_and_writes_use_elapsed_seconds() {
        let origin = Instant::now();
        let mut history = FileSampleHistory {
            sizes: VecDeque::new(),
            last_write: None,
        };
        assert_eq!(history.record_size(origin, 10_000), (None, None));
        assert_eq!(
            history.record_size(origin + Duration::from_secs(3600), 10_100),
            (Some(100), None)
        );
        history.record_size(origin + Duration::from_secs(23 * 3600), 10_100);
        assert_eq!(
            history.record_size(origin + Duration::from_secs(86400), 9_900),
            (Some(-200), Some(-100))
        );
        assert_eq!(
            history.record_size(origin + Duration::from_secs(26 * 3600), 10_001),
            (None, None)
        );
        assert_eq!(history.record_writes(origin, Some(10_000)), None);
        assert_eq!(
            history.record_writes(origin + Duration::from_secs(70), Some(11_400)),
            Some(20.0)
        );
        assert_eq!(
            history.record_writes(origin + Duration::from_secs(130), Some(100)),
            None
        );
    }

    #[test]
    fn reads_allocated_capacity_and_counts_only_due_rollup_backlog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pilotd.db");
        let db = HubDb::open(&path, "NORMAL").unwrap();
        let now = 2 * HOURS_24_MS + 60_000;
        let recent = bucket_start_1h(now);
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO metric_series (series_id, node_id, metric_id, labels_json)
                 VALUES (1, 'active', 'fixture', '{}'), (2, 'inactive', 'fixture', '{}')",
                [],
            )?;
            for table in ["metrics_10s", "metrics_5m", "metrics_1h"] {
                conn.execute(
                    &format!("INSERT INTO {table} (bucket_start_ms, series_id, unit, kind) VALUES (?1, 1, 0, 0), (0, 2, 0, 0)"),
                    [recent],
                )?;
            }
            conn.execute(
                "INSERT INTO rollup_dirty_buckets (tier, bucket_start_ms, series_id, marked_at_ms)
                 VALUES ('5m', ?1, 1, ?1), ('5m', ?2, 1, ?2)",
                params![recent - BUCKET_5M_MS, recent],
            )?;
            Ok(())
        }).unwrap();
        let files = sample_files(&path, now);
        assert!(files.database_bytes > 0 && files.wal_bytes > 0);
        assert!(files.disk_available_bytes.is_some_and(|free| free > 0));
        assert_eq!(files.pending_rollups, Some(1));
        assert_eq!(files.oldest_rollup_age_ms, Some(60_000));

        let tables = sample_tables(&path, now, HistoryRetention::DEFAULT).unwrap();
        assert_eq!(tables.objects.len(), 8);
        assert!(tables
            .objects
            .iter()
            .any(|row| row.name == "dae_selection_events"));
        assert!(tables
            .objects
            .iter()
            .all(|row| row.table_bytes > 0 && row.index_bytes > 0));
        assert_eq!(tables.nodes.len(), 1);
        assert_eq!(tables.nodes[0].node_id, "active");
        assert_eq!(tables.nodes[0].active_series, 1);
        assert!(tables.nodes[0]
            .estimated_steady_bytes
            .is_some_and(|bytes| bytes > 0));
        assert!(tables.checkpoint.is_some());
    }
}
