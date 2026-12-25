CREATE TABLE IF NOT EXISTS lan_client_hourly (
    node_id TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    scope TEXT NOT NULL,
    observation_point TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('upload', 'download')),
    source TEXT NOT NULL,
    ip TEXT NOT NULL,
    mac TEXT NOT NULL,
    hostname TEXT NOT NULL,
    evidence TEXT NOT NULL,
    policy TEXT NOT NULL,
    bytes_delta INTEGER NOT NULL DEFAULT 0 CHECK (bytes_delta >= 0),
    sample_count INTEGER NOT NULL DEFAULT 0 CHECK (sample_count >= 0),
    covered_duration_ms INTEGER NOT NULL DEFAULT 0 CHECK (covered_duration_ms >= 0),
    quality_flags INTEGER NOT NULL DEFAULT 0,
    is_overflow INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (
        node_id, bucket_start_ms, scope, observation_point, direction,
        source, ip, mac, hostname, evidence, policy
    )
);

CREATE INDEX IF NOT EXISTS idx_lan_client_hourly_bucket_start
    ON lan_client_hourly (bucket_start_ms);

CREATE INDEX IF NOT EXISTS idx_lan_client_hourly_node_bucket
    ON lan_client_hourly (node_id, bucket_start_ms);

CREATE TABLE IF NOT EXISTS lan_client_hourly_meta (
    node_id TEXT NOT NULL,
    bucket_start_ms INTEGER NOT NULL,
    merged_rows INTEGER NOT NULL DEFAULT 0,
    merged_bytes INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (node_id, bucket_start_ms)
);
