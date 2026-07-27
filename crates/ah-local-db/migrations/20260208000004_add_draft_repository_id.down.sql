-- Rollback: Remove repository_id column from drafts table
-- Note: SQLite doesn't support DROP COLUMN directly
-- We need to recreate the table without the column
DROP INDEX IF EXISTS idx_drafts_repository_id;

-- SQLite workaround: create new table, copy data, drop old, rename
CREATE TABLE drafts_backup AS SELECT id, tenant_id, description, repository, branch, models, created_at, updated_at FROM drafts;
DROP TABLE drafts;
CREATE TABLE drafts (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL DEFAULT 'default',
    description TEXT NOT NULL,
    repository TEXT NOT NULL,
    branch TEXT,
    models TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
INSERT INTO drafts SELECT id, tenant_id, description, repository, branch, models, created_at, updated_at FROM drafts_backup;
DROP TABLE drafts_backup;
