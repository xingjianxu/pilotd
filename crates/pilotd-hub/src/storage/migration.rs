use std::ffi::CString;
use std::fs::{self, File};
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{
    backup::Backup, Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};

use super::{StorageError, METRIC_VALUE_COLUMNS};

const VERSION: &str = "0007_metric_series";
const MIGRATION: &str = include_str!("../../migrations/0007_metric_series.sql");

pub(super) fn is_compact(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
        [VERSION],
        |row| row.get(0),
    )
}

pub fn metric_series_backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".pre-metric-series");
    PathBuf::from(name)
}

pub fn metric_series_migrated(path: &Path) -> Result<bool, StorageError> {
    if !path.exists() {
        return Ok(false);
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let has_versions: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='schema_migrations')",
        [],
        |row| row.get(0),
    )?;
    Ok(has_versions && is_compact(&conn)?)
}

pub(super) fn apply_compact_schema(conn: &Connection) -> Result<(), StorageError> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(MIGRATION)?;
    for table in ["metrics_10s", "metrics_5m", "metrics_1h"] {
        validate_copy(&tx, table, &["bucket_start_ms"], METRIC_VALUE_COLUMNS)?;
        tx.execute_batch(&format!("DROP TABLE {table}_legacy"))?;
    }
    validate_copy(
        &tx,
        "rollup_dirty_buckets",
        &["tier", "bucket_start_ms"],
        "marked_at_ms",
    )?;
    tx.execute_batch("DROP TABLE rollup_dirty_buckets_legacy")?;
    validate_integrity(&tx)?;
    tx.execute(
        "INSERT INTO schema_migrations (version) VALUES (?1)",
        [VERSION],
    )?;
    tx.commit()?;
    Ok(())
}

fn validate_copy(
    conn: &Connection,
    table: &str,
    keys: &[&str],
    fields: &str,
) -> Result<(), StorageError> {
    let same_rows: bool = conn.query_row(
        &format!("SELECT (SELECT COUNT(*) FROM {table}) = (SELECT COUNT(*) FROM {table}_legacy)"),
        [],
        |row| row.get(0),
    )?;
    let key_match = keys
        .iter()
        .map(|key| format!("current.{key} = old.{key}"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let field_mismatch = fields
        .split(',')
        .map(str::trim)
        .map(|field| format!("current.{field} IS NOT old.{field}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let different_row: bool = conn.query_row(
        &format!(
            "SELECT EXISTS(
                SELECT 1 FROM {table}_legacy old
                LEFT JOIN metric_series series USING (node_id, metric_id, labels_json)
                LEFT JOIN {table} current ON current.series_id = series.series_id AND {key_match}
                WHERE current.series_id IS NULL OR {field_mismatch}
             )"
        ),
        [],
        |row| row.get(0),
    )?;
    if !same_rows || different_row {
        return Err(StorageError::Migration(format!(
            "{table} row or value mismatch"
        )));
    }
    Ok(())
}

fn validate_integrity(conn: &Connection) -> Result<(), StorageError> {
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    let foreign_error: Option<String> = conn
        .query_row("PRAGMA foreign_key_check", [], |row| row.get(0))
        .optional()?;
    if integrity != "ok" || foreign_error.is_some() {
        return Err(StorageError::Migration(
            "integrity or foreign key check failed".into(),
        ));
    }
    Ok(())
}

pub(super) fn upgrade_legacy_db(conn: &Connection, path: &Path) -> Result<(), StorageError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let page_count: u64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let page_size: u64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    // Allow space for a consistent backup, the staged rewrite, VACUUM and sorting.
    let required = page_count
        .saturating_mul(page_size)
        .saturating_mul(4)
        .saturating_add(8 * 1024 * 1024);
    let available = available_bytes(parent)?;
    if available < required {
        return Err(StorageError::Migration(format!(
            "insufficient space in {}: {available} bytes available, {required} required",
            parent.display()
        )));
    }

    // Exclude open WAL users and remove the old WAL before replacing the main file.
    let writer_guard = lock_for_replacement(conn)?;
    if is_compact(&writer_guard)? {
        return Ok(());
    }
    let backup = backup_legacy_db(path, parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".pilotd-series-")
        .tempfile_in(parent)?;
    fs::copy(&backup, staging.path())?;
    let staging_db = Connection::open(staging.path())?;
    staging_db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=DELETE;")?;
    apply_compact_schema(&staging_db)?;
    staging_db.execute_batch("VACUUM")?;
    validate_integrity(&staging_db)?;
    staging_db.close().map_err(|(_, err)| err)?;
    staging.as_file().sync_all()?;
    staging.persist(path).map_err(|err| err.error)?;
    File::open(parent)?.sync_all()?;
    // The old connection never wrote database pages while this guard was held.
    drop(writer_guard);
    tracing::info!(backup = %backup.display(), "SQLite metric series migration verified");
    Ok(())
}

fn backup_legacy_db(path: &Path, parent: &Path) -> Result<PathBuf, StorageError> {
    let source = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let file = tempfile::Builder::new()
        .prefix(".pilotd-backup-")
        .tempfile_in(parent)?;
    let mut dest = Connection::open(file.path())?;
    Backup::new(&source, &mut dest)?.run_to_completion(512, Duration::from_millis(5), None)?;
    dest.execute_batch("PRAGMA journal_mode=DELETE")?;
    validate_integrity(&dest)?;
    dest.close().map_err(|(_, err)| err)?;
    file.as_file().sync_all()?;
    let target = metric_series_backup_path(path);
    file.persist(&target).map_err(|err| err.error)?;
    File::open(parent)?.sync_all()?;
    Ok(target)
}

fn lock_for_replacement(conn: &Connection) -> Result<Transaction<'_>, StorageError> {
    let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    if mode != "delete" {
        return Err(StorageError::Migration(
            "stop other database users before replacing the main database file".into(),
        ));
    }
    Ok(Transaction::new_unchecked(
        conn,
        TransactionBehavior::Immediate,
    )?)
}

/// Restore the offline snapshot before restarting a program that needs the legacy schema.
pub fn restore_metric_series_backup(path: &Path) -> Result<(), StorageError> {
    let path = path.canonicalize()?;
    let parent = path.parent().expect("absolute database path");
    let backup = metric_series_backup_path(&path);
    let saved = Connection::open_with_flags(&backup, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    validate_integrity(&saved)?;
    if is_compact(&saved)? {
        return Err(StorageError::Migration(
            "backup must use the legacy schema".into(),
        ));
    }
    saved.close().map_err(|(_, err)| err)?;
    let conn = Connection::open(&path)?;
    conn.execute_batch("PRAGMA busy_timeout=5000;")?;
    let writer_guard = lock_for_replacement(&conn)?;
    if !is_compact(&writer_guard)? {
        return Err(StorageError::Migration(
            "the active database already uses the legacy schema".into(),
        ));
    }
    let restore = tempfile::Builder::new()
        .prefix(".pilotd-restore-")
        .tempfile_in(parent)?;
    fs::copy(&backup, restore.path())?;
    restore.as_file().sync_all()?;
    restore.persist(&path).map_err(|err| err.error)?;
    File::open(parent)?.sync_all()?;
    drop(writer_guard);
    Ok(())
}

pub(crate) fn available_bytes(path: &Path) -> std::io::Result<u64> {
    let encoded = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the output on success and only reads the supplied path.
    if unsafe { libc::statvfs(encoded.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stats = unsafe { stats.assume_init() };
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}
