CREATE TABLE metric_series (
    series_id INTEGER PRIMARY KEY,
    node_id TEXT NOT NULL,
    metric_id TEXT NOT NULL,
    labels_json TEXT NOT NULL,
    UNIQUE (node_id, metric_id, labels_json)
);

INSERT INTO metric_series (node_id, metric_id, labels_json)
SELECT node_id, metric_id, labels_json FROM metrics_10s
UNION SELECT node_id, metric_id, labels_json FROM metrics_5m
UNION SELECT node_id, metric_id, labels_json FROM metrics_1h
UNION SELECT node_id, metric_id, labels_json FROM rollup_dirty_buckets;

ALTER TABLE metrics_10s RENAME TO metrics_10s_legacy;

CREATE TABLE metrics_10s (
    bucket_start_ms INTEGER NOT NULL,
    series_id INTEGER NOT NULL REFERENCES metric_series(series_id),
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
    PRIMARY KEY (bucket_start_ms, series_id)
) WITHOUT ROWID;

INSERT INTO metrics_10s
    (bucket_start_ms, series_id, unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
     delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
     last_restart_count, state_durations_json, quality_flags)
SELECT legacy.bucket_start_ms, series.series_id, unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
     delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
     last_restart_count, state_durations_json, quality_flags
FROM metrics_10s_legacy AS legacy
JOIN metric_series AS series USING (node_id, metric_id, labels_json)
ORDER BY legacy.bucket_start_ms, series.series_id;

CREATE INDEX idx_metrics_10s_series_bucket ON metrics_10s (series_id, bucket_start_ms);

ALTER TABLE metrics_5m RENAME TO metrics_5m_legacy;

CREATE TABLE metrics_5m (
    bucket_start_ms INTEGER NOT NULL,
    series_id INTEGER NOT NULL REFERENCES metric_series(series_id),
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
    PRIMARY KEY (bucket_start_ms, series_id)
) WITHOUT ROWID;

INSERT INTO metrics_5m
    (bucket_start_ms, series_id, unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
     delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
     last_restart_count, state_durations_json, quality_flags)
SELECT legacy.bucket_start_ms, series.series_id, unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
     delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
     last_restart_count, state_durations_json, quality_flags
FROM metrics_5m_legacy AS legacy
JOIN metric_series AS series USING (node_id, metric_id, labels_json)
ORDER BY legacy.bucket_start_ms, series.series_id;

CREATE INDEX idx_metrics_5m_series_bucket ON metrics_5m (series_id, bucket_start_ms);

ALTER TABLE metrics_1h RENAME TO metrics_1h_legacy;

CREATE TABLE metrics_1h (
    bucket_start_ms INTEGER NOT NULL,
    series_id INTEGER NOT NULL REFERENCES metric_series(series_id),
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
    PRIMARY KEY (bucket_start_ms, series_id)
) WITHOUT ROWID;

INSERT INTO metrics_1h
    (bucket_start_ms, series_id, unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
     delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
     last_restart_count, state_durations_json, quality_flags)
SELECT legacy.bucket_start_ms, series.series_id, unit, kind, sample_count, covered_duration_ms, min_val, max_val, weighted_sum,
     delta_sum, peak_rate, ratio_num, ratio_den, last_state, last_state_ts_ms,
     last_restart_count, state_durations_json, quality_flags
FROM metrics_1h_legacy AS legacy
JOIN metric_series AS series USING (node_id, metric_id, labels_json)
ORDER BY legacy.bucket_start_ms, series.series_id;

CREATE INDEX idx_metrics_1h_series_bucket ON metrics_1h (series_id, bucket_start_ms);

ALTER TABLE rollup_dirty_buckets RENAME TO rollup_dirty_buckets_legacy;

CREATE TABLE rollup_dirty_buckets (
    tier TEXT NOT NULL CHECK (tier IN ('5m', '1h')),
    bucket_start_ms INTEGER NOT NULL,
    series_id INTEGER NOT NULL REFERENCES metric_series(series_id),
    marked_at_ms INTEGER NOT NULL,
    PRIMARY KEY (tier, bucket_start_ms, series_id)
) WITHOUT ROWID;

INSERT INTO rollup_dirty_buckets (tier, bucket_start_ms, series_id, marked_at_ms)
SELECT legacy.tier, legacy.bucket_start_ms, series.series_id, legacy.marked_at_ms
FROM rollup_dirty_buckets_legacy AS legacy
JOIN metric_series AS series USING (node_id, metric_id, labels_json);

CREATE INDEX idx_rollup_dirty_series ON rollup_dirty_buckets (series_id);
