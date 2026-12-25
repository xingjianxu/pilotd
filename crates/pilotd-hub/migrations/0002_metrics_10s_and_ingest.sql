CREATE TABLE IF NOT EXISTS ingest_sessions (
    node_id TEXT NOT NULL,
    session_id BLOB NOT NULL CHECK (length(session_id) = 16),
    acked_seq INTEGER NOT NULL DEFAULT 0 CHECK (acked_seq >= 0),
    first_seen_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    dropped_expired_samples INTEGER NOT NULL DEFAULT 0,
    dropped_anomaly_samples INTEGER NOT NULL DEFAULT 0,
    gap_count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (node_id, session_id)
);

CREATE TABLE IF NOT EXISTS sequence_gaps (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id TEXT NOT NULL,
    session_id BLOB NOT NULL CHECK (length(session_id) = 16),
    first_seq INTEGER NOT NULL CHECK (first_seq >= 1),
    last_seq INTEGER NOT NULL CHECK (last_seq >= first_seq),
    reason TEXT NOT NULL DEFAULT '',
    recorded_at_ms INTEGER NOT NULL,
    UNIQUE (node_id, session_id, first_seq, last_seq)
);

CREATE INDEX IF NOT EXISTS idx_sequence_gaps_node_time
    ON sequence_gaps (node_id, recorded_at_ms);

CREATE TABLE IF NOT EXISTS metrics_10s (
    node_id TEXT NOT NULL,
    metric_id TEXT NOT NULL,
    labels_json TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    unit INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    sample_count INTEGER NOT NULL DEFAULT 0,
    covered_duration_ms INTEGER NOT NULL DEFAULT 0,
    min_val REAL,
    max_val REAL,
    weighted_sum REAL NOT NULL DEFAULT 0.0,
    delta_sum INTEGER NOT NULL DEFAULT 0,
    peak_rate REAL,
    ratio_num INTEGER NOT NULL DEFAULT 0,
    ratio_den INTEGER NOT NULL DEFAULT 0,
    last_state TEXT,
    last_state_ts_ms INTEGER,
    last_restart_count INTEGER,
    state_durations_json TEXT,
    quality_flags INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (node_id, metric_id, labels_json, bucket_start_ms)
);

CREATE INDEX IF NOT EXISTS idx_metrics_10s_bucket_start
    ON metrics_10s (bucket_start_ms);

CREATE INDEX IF NOT EXISTS idx_metrics_10s_node_metric_bucket
    ON metrics_10s (node_id, metric_id, bucket_start_ms);
