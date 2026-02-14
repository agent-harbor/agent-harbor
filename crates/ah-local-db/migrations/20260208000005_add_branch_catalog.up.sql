-- Branch catalog for multi-repository support
-- Tracks all branches across repositories in the catalog
CREATE TABLE IF NOT EXISTS branch_catalog (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    name TEXT NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0,
    is_protected INTEGER NOT NULL DEFAULT 0,
    tip_commit TEXT,
    tip_commit_message TEXT,
    tip_commit_time INTEGER,
    ahead_count INTEGER,
    behind_count INTEGER,
    is_remote INTEGER NOT NULL DEFAULT 0,
    remote TEXT,
    upstream TEXT,
    state TEXT NOT NULL DEFAULT 'unknown' CHECK(state IN ('active', 'merged', 'stale', 'unknown')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    FOREIGN KEY (repo_id) REFERENCES repository_catalog(id) ON DELETE CASCADE,
    UNIQUE (repo_id, name, is_remote)
);

-- Indexes for efficient queries
CREATE INDEX IF NOT EXISTS idx_branch_catalog_repo ON branch_catalog(repo_id);
CREATE INDEX IF NOT EXISTS idx_branch_catalog_state ON branch_catalog(state);
CREATE INDEX IF NOT EXISTS idx_branch_catalog_default ON branch_catalog(is_default);
CREATE INDEX IF NOT EXISTS idx_branch_catalog_repo_state ON branch_catalog(repo_id, state);
CREATE INDEX IF NOT EXISTS idx_branch_catalog_tip_time ON branch_catalog(tip_commit_time);
