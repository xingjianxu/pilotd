-- IP pairs are intentionally separate from general metric labels and connection snapshots.
CREATE TABLE lan_peer_keys (
    id INTEGER PRIMARY KEY, node TEXT NOT NULL, scope TEXT NOT NULL,
    ip TEXT NOT NULL, mac TEXT NOT NULL, peer TEXT NOT NULL,
    UNIQUE(node,scope,ip,mac,peer)
);
CREATE TABLE lan_peer_buckets (
    step INTEGER NOT NULL, ts INTEGER NOT NULL, pair INTEGER NOT NULL REFERENCES lan_peer_keys(id),
    hostname TEXT NOT NULL, last_ms INTEGER NOT NULL,
    up INTEGER NOT NULL, down INTEGER NOT NULL, peak_up REAL NOT NULL, peak_down REAL NOT NULL,
    merged INTEGER NOT NULL,
    PRIMARY KEY(step,ts,pair)
) WITHOUT ROWID;
CREATE INDEX lan_peer_history ON lan_peer_buckets(pair,step,ts);
-- One denominator per interface, including intervals with no traffic.
CREATE TABLE lan_peer_coverage (
    step INTEGER NOT NULL, ts INTEGER NOT NULL, node TEXT NOT NULL, scope TEXT NOT NULL,
    duration INTEGER NOT NULL, partial INTEGER NOT NULL, missing INTEGER NOT NULL,
    PRIMARY KEY(step,ts,node,scope)
) WITHOUT ROWID;
CREATE INDEX lan_peer_scope ON lan_peer_coverage(node,step,ts);
