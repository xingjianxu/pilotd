CREATE TABLE IF NOT EXISTS dae_selection_events (
    node_id TEXT NOT NULL,
    observed_at_ms INTEGER NOT NULL,
    group_id TEXT NOT NULL,
    protocol TEXT NOT NULL,
    group_name TEXT NOT NULL,
    from_node_id TEXT NOT NULL,
    to_node_id TEXT NOT NULL,
    from_node_name TEXT,
    to_node_name TEXT,
    PRIMARY KEY (node_id, observed_at_ms, group_id, protocol)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS dae_selection_events_retention
    ON dae_selection_events (observed_at_ms);
