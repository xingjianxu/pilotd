use std::path::Path;

use pilotd_hub::storage::rollup::{query_tier_metrics, run_retention_cleanup_once};
use pilotd_hub::storage::{
    metric_series_backup_path, metric_series_migrated, restore_metric_series_backup, HubDb,
};
use rusqlite::{types::Value, Connection, OpenFlags};

const TABLES: [&str; 3] = ["metrics_10s", "metrics_5m", "metrics_1h"];
const COLUMNS: &str = concat!(
    "node_id, metric_id, labels_json, bucket_start_ms, unit, kind, sample_count, ",
    "covered_duration_ms, min_val, max_val, weighted_sum, delta_sum, peak_rate, ratio_num, ratio_den, ",
    "last_state, last_state_ts_ms, last_restart_count, state_durations_json, quality_flags",
);

fn legacy_database(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE schema_migrations (version TEXT PRIMARY KEY, applied_at_ms INTEGER DEFAULT 0);",
    ).unwrap();
    for (version, sql) in [
        (
            "0001_node_tokens",
            include_str!("../migrations/0001_node_tokens.sql"),
        ),
        (
            "0002_metrics_10s_and_ingest",
            include_str!("../migrations/0002_metrics_10s_and_ingest.sql"),
        ),
        (
            "0003_node_configs",
            include_str!("../migrations/0003_node_configs.sql"),
        ),
        (
            "0004_downsampling_tiers",
            include_str!("../migrations/0004_downsampling_tiers.sql"),
        ),
        (
            "0005_lan_client_hourly",
            include_str!("../migrations/0005_lan_client_hourly.sql"),
        ),
        (
            "0006_domain_hourly",
            include_str!("../migrations/0006_domain_hourly.sql"),
        ),
    ] {
        conn.execute_batch(sql).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations(version) VALUES (?1)",
            [version],
        )
        .unwrap();
    }
    for table in TABLES {
        conn.execute_batch(&format!(
            r#"INSERT INTO {table} ({COLUMNS})
             VALUES ('node-1', 'fixture.gauge', '{{"location":"a"}}', 3600000,
                     2, 3, 4, 8000, 1.25, 82.5, 16000.125, 237, 45.5, 1, 3,
                     'active', 3609000, 7, '{{"active":7000,"unknown":1000}}', 16),
                    ('node-1', 'fixture.gauge', '{{"location":"b"}}', 3600000,
                     2, 3, 0, 0, NULL, NULL, 0.0, 0, NULL, 0, 0,
                     NULL, NULL, NULL, NULL, 32)"#
        ))
        .unwrap();
    }
    conn.execute(
        "INSERT INTO rollup_dirty_buckets (tier,node_id,metric_id,labels_json,bucket_start_ms,marked_at_ms)
         VALUES ('5m','node-2','pending.without.rows','{}',3600000,3605000)",
        [],
    ).unwrap();
    conn
}

fn rows(conn: &Connection, table: &str, compact: bool) -> Vec<Vec<Value>> {
    let join = if compact {
        "JOIN metric_series USING (series_id)"
    } else {
        ""
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM {table} {join} ORDER BY bucket_start_ms, labels_json"
        ))
        .unwrap();
    let width = stmt.column_count();
    stmt.query_map([], |row| (0..width).map(|index| row.get(index)).collect())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn migrates_every_field_reclaims_unreferenced_ids_and_restores_the_legacy_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let before = legacy_database(&path);
    let expected = TABLES.map(|table| rows(&before, table, false));
    before.close().unwrap();
    assert!(!metric_series_migrated(&path).unwrap());

    let db = HubDb::open(&path, "FULL").unwrap();
    assert!(metric_series_migrated(&path).unwrap());
    db.with_read_conn(|conn| {
        for (table, expected) in TABLES.into_iter().zip(&expected) {
            assert_eq!(rows(conn, table, true), *expected);
            let sql: String = conn.query_row(
                "SELECT sql FROM sqlite_schema WHERE name = ?1",
                [table],
                |row| row.get(0),
            )?;
            assert!(sql.contains("PRIMARY KEY (bucket_start_ms, series_id)"));
            assert!(sql.contains("WITHOUT ROWID"));
        }
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))?,
            "ok"
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })?,
            0
        );
        Ok(())
    })
    .unwrap();
    for tier in ["10s", "5m", "1h"] {
        let values =
            query_tier_metrics(&db, tier, "node-1", "fixture.gauge", None, 3600000, 3610000)
                .unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(values[0].weighted_mean(), Some(16000.125 / 8000.0));
        assert_eq!(values[1].weighted_mean(), None);
    }
    db.with_conn(|conn| {
        conn.execute(
        "INSERT INTO metric_series(node_id,metric_id,labels_json) VALUES ('node-3','unused','{}')",
        [],
    )
    })
    .unwrap();
    run_retention_cleanup_once(&db, 400 * 86_400_000, 20).unwrap();
    db.with_read_conn(|conn| {
        assert_eq!(
            conn.query_row("SELECT metric_id FROM metric_series", [], |row| row
                .get::<_, String>(0),)?,
            "pending.without.rows"
        );
        Ok(())
    })
    .unwrap();
    drop(db);

    let backup = Connection::open_with_flags(
        metric_series_backup_path(&path),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    for (table, expected) in TABLES.into_iter().zip(&expected) {
        assert_eq!(rows(&backup, table, false), *expected);
    }
    backup.close().unwrap();
    restore_metric_series_backup(&path).unwrap();
    assert!(!metric_series_migrated(&path).unwrap());
    let restored = Connection::open(&path).unwrap();
    for (table, expected) in TABLES.into_iter().zip(&expected) {
        assert_eq!(rows(&restored, table, false), *expected);
    }
}

#[test]
fn unsuccessful_staged_migration_preserves_the_legacy_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let before = legacy_database(&path);
    before
        .execute("CREATE TABLE metric_series (unrelated TEXT)", [])
        .unwrap();
    let expected = rows(&before, "metrics_10s", false);
    before.close().unwrap();

    assert!(HubDb::open(&path, "NORMAL").is_err());
    assert!(!metric_series_migrated(&path).unwrap());
    let after = Connection::open(&path).unwrap();
    assert_eq!(rows(&after, "metrics_10s", false), expected);
    assert!(metric_series_backup_path(&path).exists());
    assert_eq!(
        after
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
}
