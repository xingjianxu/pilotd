CREATE TABLE IF NOT EXISTS domain_hourly (
    node_id TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    scope TEXT NOT NULL,
    observation_point TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('upload', 'download', 'ingress', 'egress')),
    source TEXT NOT NULL,
    domain TEXT NOT NULL,
    evidence TEXT NOT NULL,
    metering_coverage TEXT NOT NULL,
    bytes_delta INTEGER NOT NULL DEFAULT 0 CHECK (bytes_delta >= 0),
    sample_count INTEGER NOT NULL DEFAULT 0 CHECK (sample_count >= 0),
    covered_duration_ms INTEGER NOT NULL DEFAULT 0 CHECK (covered_duration_ms >= 0),
    quality_flags INTEGER NOT NULL DEFAULT 0,
    is_estimated INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (
        node_id, bucket_start_ms, scope, observation_point, direction,
        source, domain, evidence, metering_coverage
    )
);

CREATE INDEX IF NOT EXISTS idx_domain_hourly_bucket_start
    ON domain_hourly (bucket_start_ms);

CREATE INDEX IF NOT EXISTS idx_domain_hourly_node_bucket
    ON domain_hourly (node_id, bucket_start_ms);

CREATE TABLE IF NOT EXISTS domain_hourly_meta (
    node_id TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    merged_rows INTEGER NOT NULL DEFAULT 0,
    merged_bytes INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (node_id, bucket_start_ms)
);
