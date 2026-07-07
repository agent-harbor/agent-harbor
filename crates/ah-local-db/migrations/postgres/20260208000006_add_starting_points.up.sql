-- Starting points table for session workspace persistence (M7 milestone).
-- PostgreSQL companion to the SQLite migration with native tenant UUIDs and
-- BYTEA patch storage.
CREATE TABLE IF NOT EXISTS starting_points (
    id TEXT PRIMARY KEY,
    tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
        REFERENCES tenants(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('clean-clone', 'clean-build', 'dirty')),
    repo_url TEXT NOT NULL,
    base_commit TEXT NOT NULL,
    working_copy_patch BYTEA,
    storage_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    disk_usage_bytes BIGINT NOT NULL DEFAULT 0,
    creation_duration_ms BIGINT NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'tombstone')),
    tombstoned_at TEXT,
    updated_at TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE INDEX IF NOT EXISTS idx_starting_points_tenant ON starting_points(tenant_id);
CREATE INDEX IF NOT EXISTS idx_starting_points_repo_url ON starting_points(tenant_id, repo_url);
CREATE INDEX IF NOT EXISTS idx_starting_points_commit ON starting_points(tenant_id, repo_url, base_commit);
CREATE INDEX IF NOT EXISTS idx_starting_points_status ON starting_points(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_starting_points_kind ON starting_points(tenant_id, kind);
CREATE INDEX IF NOT EXISTS idx_starting_points_tombstoned ON starting_points(status, tombstoned_at);
