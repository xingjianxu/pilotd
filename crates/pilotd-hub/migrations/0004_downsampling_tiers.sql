CREATE TABLE IF NOT EXISTS metrics_5m (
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

CREATE INDEX IF NOT EXISTS idx_metrics_5m_bucket_start
    ON metrics_5m (bucket_start_ms);

CREATE INDEX IF NOT EXISTS idx_metrics_5m_node_metric_bucket
    ON metrics_5m (node_id, metric_id, bucket_start_ms);

CREATE TABLE IF NOT EXISTS metrics_1h (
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

CREATE INDEX IF NOT EXISTS idx_metrics_1h_bucket_start
    ON metrics_1h (bucket_start_ms);

CREATE INDEX IF NOT EXISTS idx_metrics_1h_node_metric_bucket
    ON metrics_1h (node_id, metric_id, bucket_start_ms);

CREATE TABLE IF NOT EXISTS rollup_dirty_buckets (
    tier TEXT NOT NULL CHECK (tier IN ('5m', '1h')),
    node_id TEXT NOT NULL,
    metric_id TEXT NOT NULL,
    labels_json TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    marked_at_ms INTEGER NOT NULL,
    PRIMARY KEY (tier, node_id, metric_id, labels_json, bucket_start_ms)
);

CREATE INDEX IF NOT EXISTS idx_rollup_dirty_tier_bucket
    ON rollup_dirty_buckets (tier, bucket_start_ms);
