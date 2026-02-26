-- Rollback: Remove launch context columns from tasks table
-- Note: SQLite doesn't support DROP COLUMN in older versions, so we use table recreation

-- Drop the index first
DROP INDEX IF EXISTS idx_tasks_repository_id;

-- Create backup table with original schema
CREATE TABLE tasks_backup AS SELECT id, tenant_id, prompt, workspace_path, status, created_at, updated_at FROM tasks;

-- Drop original table
DROP TABLE tasks;

-- Recreate original tasks table structure (matching migration 000002 schema)
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    prompt TEXT NOT NULL,
    workspace_path TEXT,
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
);

-- Restore data
INSERT INTO tasks (id, tenant_id, prompt, workspace_path, status, created_at, updated_at)
SELECT id, tenant_id, prompt, workspace_path, status, created_at, updated_at FROM tasks_backup;

-- Drop backup
DROP TABLE tasks_backup;

-- Recreate indexes
CREATE INDEX IF NOT EXISTS idx_tasks_tenant ON tasks(tenant_id);
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_workspace_path ON tasks(workspace_path);
