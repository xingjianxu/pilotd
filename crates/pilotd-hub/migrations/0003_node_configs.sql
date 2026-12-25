CREATE TABLE IF NOT EXISTS node_configs (
    node_id TEXT PRIMARY KEY,
    desired_version INTEGER NOT NULL DEFAULT 0 CHECK (desired_version >= 0),
    desired_modules_json TEXT NOT NULL DEFAULT '[]',
    effective_version INTEGER NOT NULL DEFAULT 0 CHECK (effective_version >= 0),
    effective_modules_json TEXT NOT NULL DEFAULT '[]',
    last_ack_status TEXT NOT NULL DEFAULT 'pending',
    last_ack_reason TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL DEFAULT 0
);
