-- Starting points table for session workspace persistence (M7 milestone).
-- This is a secondary index over filesystem snapshot providers (ZFS/Btrfs/AgentHarborFS/Git).
-- The provider owns the actual snapshot data; the database stores metadata for fast queries.
-- All read paths should verify the backing snapshot still exists and tombstone the record
-- if not (self-healing). The tombstone/purge lifecycle enables graceful cleanup without
-- losing track of orphaned records.
CREATE TABLE IF NOT EXISTS starting_points (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    kind TEXT NOT NULL CHECK(kind IN ('clean-clone', 'clean-build', 'dirty')),
    repo_url TEXT NOT NULL,
    base_commit TEXT NOT NULL,
    working_copy_patch BLOB,
    storage_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    disk_usage_bytes INTEGER NOT NULL DEFAULT 0,
    creation_duration_ms INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'tombstone')),
    tombstoned_at TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
);

-- Indexes for efficient lookup patterns
CREATE INDEX IF NOT EXISTS idx_starting_points_tenant ON starting_points(tenant_id);
CREATE INDEX IF NOT EXISTS idx_starting_points_repo_url ON starting_points(tenant_id, repo_url);
CREATE INDEX IF NOT EXISTS idx_starting_points_commit ON starting_points(tenant_id, repo_url, base_commit);
CREATE INDEX IF NOT EXISTS idx_starting_points_status ON starting_points(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_starting_points_kind ON starting_points(tenant_id, kind);
-- Composite index for tombstone GC: find expired tombstones efficiently
CREATE INDEX IF NOT EXISTS idx_starting_points_tombstoned ON starting_points(status, tombstoned_at);
