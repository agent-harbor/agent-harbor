-- Genesis migration (SQLite). THIS FILE IS IMMUTABLE except for comments.
--
-- Generated from the retired 2026-02-08 .. 2026-09-19 migration chain.

CREATE TABLE orgs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active',  -- active, suspended, deleted
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

INSERT INTO orgs (id, name) VALUES ('default', 'Default Org'); -- seed row
CREATE INDEX idx_orgs_status ON orgs(status);
