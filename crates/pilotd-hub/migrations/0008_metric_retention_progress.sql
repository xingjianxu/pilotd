CREATE TABLE metric_retention_progress (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    raw_floor_ms INTEGER NOT NULL
);
