CREATE TABLE IF NOT EXISTS node_tokens (
    token_id TEXT PRIMARY KEY,
    node_id TEXT NOT NULL,
    token_hash BLOB NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    fingerprint_prefix TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER,
    revoked_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_node_tokens_node_active
    ON node_tokens (node_id, revoked_at_ms);
