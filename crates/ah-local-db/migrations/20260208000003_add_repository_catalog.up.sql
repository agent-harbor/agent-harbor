-- Migration: Add repository catalog for multi-repository support
-- Related spec: specs/Public/Multi-Repository-Support.md

-- Repository catalog table
-- Stores discovered repositories from various sources (filesystem, config, etc.)
CREATE TABLE IF NOT EXISTS repository_catalog (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    remote_url TEXT,
    current_branch TEXT,
    vcs_type TEXT NOT NULL CHECK(vcs_type IN ('git', 'hg', 'bzr', 'fossil')),
    last_accessed INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('healthy', 'dirty', 'inaccessible', 'unknown')) DEFAULT 'unknown',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(tenant_id, path),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
);

-- Repository metadata table for extensible key-value storage
-- Allows arbitrary metadata without schema changes
CREATE TABLE IF NOT EXISTS repository_metadata (
    repo_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (repo_id, key),
    FOREIGN KEY (repo_id) REFERENCES repository_catalog(id) ON DELETE CASCADE
);

-- Indexes for common query patterns
CREATE INDEX IF NOT EXISTS idx_repository_catalog_tenant
    ON repository_catalog(tenant_id);

CREATE INDEX IF NOT EXISTS idx_repository_catalog_path
    ON repository_catalog(path);

CREATE INDEX IF NOT EXISTS idx_repository_catalog_last_accessed
    ON repository_catalog(last_accessed DESC);

CREATE INDEX IF NOT EXISTS idx_repository_catalog_remote_url
    ON repository_catalog(remote_url)
    WHERE remote_url IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_repository_catalog_state
    ON repository_catalog(state);

CREATE INDEX IF NOT EXISTS idx_repository_catalog_vcs_type
    ON repository_catalog(vcs_type);

CREATE INDEX IF NOT EXISTS idx_repository_metadata_repo_id
    ON repository_metadata(repo_id);
