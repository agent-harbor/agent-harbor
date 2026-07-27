-- M2: Add multi-tenant support
-- Add tenant_id to all tables and bootstrap default tenant for single-user mode

-- Enable foreign key enforcement
PRAGMA foreign_keys = ON;

-- Create tenants table (root table for multi-tenancy)
CREATE TABLE IF NOT EXISTS tenants (
    id TEXT PRIMARY KEY,                    -- UUID
    name TEXT NOT NULL,                     -- Display name
    slug TEXT NOT NULL UNIQUE,              -- URL-safe identifier
    status TEXT NOT NULL DEFAULT 'active',  -- active, suspended, deleted
    settings TEXT,                          -- Tenant-specific settings (JSON)
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_tenants_slug ON tenants(slug);
CREATE INDEX IF NOT EXISTS idx_tenants_status ON tenants(status);

-- Bootstrap default tenant (tenant zero) for single-user deployments
-- This row is always present and used when deployment_mode = "single_user"
INSERT INTO tenants (id, name, slug, status) VALUES
    ('00000000-0000-0000-0000-000000000000', 'Default', 'default', 'active');

-- Add tenant_id to repos table
-- Note: SQLite doesn't support adding REFERENCES with DEFAULT in ALTER TABLE
-- We add the column first, then rely on application-level constraint checking
ALTER TABLE repos ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_repos_tenant ON repos(tenant_id);
CREATE INDEX IF NOT EXISTS idx_repos_tenant_root_path ON repos(tenant_id, root_path);

-- Update repos UNIQUE constraints to be tenant-scoped
-- Note: SQLite doesn't support DROP CONSTRAINT, so we add new tenant-scoped indexes
CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_tenant_unique_root_path ON repos(tenant_id, root_path)
    WHERE root_path IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_tenant_unique_remote_url ON repos(tenant_id, remote_url)
    WHERE remote_url IS NOT NULL;

-- Add tenant_id to workspaces table
ALTER TABLE workspaces ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_workspaces_tenant ON workspaces(tenant_id);
CREATE INDEX IF NOT EXISTS idx_workspaces_tenant_name ON workspaces(tenant_id, name);
CREATE UNIQUE INDEX IF NOT EXISTS idx_workspaces_tenant_unique_name ON workspaces(tenant_id, name);
CREATE INDEX IF NOT EXISTS idx_workspaces_external_id ON workspaces(tenant_id, external_id)
    WHERE external_id IS NOT NULL;

-- Add tenant_id to agents table
ALTER TABLE agents ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_agents_tenant ON agents(tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_agents_tenant_unique_name_version ON agents(tenant_id, name, version);

-- Add tenant_id to runtimes table
ALTER TABLE runtimes ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_runtimes_tenant ON runtimes(tenant_id);
CREATE INDEX IF NOT EXISTS idx_runtimes_tenant_type ON runtimes(tenant_id, type);

-- Add tenant_id to tasks table
ALTER TABLE tasks ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_tasks_tenant ON tasks(tenant_id);
-- Update existing indexes to be tenant-scoped
DROP INDEX IF EXISTS idx_tasks_status;
DROP INDEX IF EXISTS idx_tasks_workspace_path;
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_status ON tasks(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_created ON tasks(tenant_id, created_at);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_workspace_path ON tasks(tenant_id, workspace_path)
    WHERE workspace_path IS NOT NULL;

-- Add tenant_id to sessions table
ALTER TABLE sessions ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_sessions_tenant ON sessions(tenant_id);
-- Update existing indexes to be tenant-scoped
DROP INDEX IF EXISTS idx_sessions_task_id;
CREATE INDEX IF NOT EXISTS idx_sessions_task ON sessions(task_id);
CREATE INDEX IF NOT EXISTS idx_sessions_tenant_status ON sessions(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_sessions_tenant_started ON sessions(tenant_id, started_at);

-- Add tenant_id to task_launch_params table
ALTER TABLE task_launch_params ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_task_launch_params_tenant ON task_launch_params(tenant_id);
CREATE INDEX IF NOT EXISTS idx_task_launch_params_tenant_session ON task_launch_params(tenant_id, session_id);

-- Add tenant_id to drafts table
ALTER TABLE drafts ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_drafts_tenant ON drafts(tenant_id);
CREATE INDEX IF NOT EXISTS idx_drafts_tenant_created ON drafts(tenant_id, created_at);

-- Add tenant_id to events table
ALTER TABLE events ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_events_tenant ON events(tenant_id);
CREATE INDEX IF NOT EXISTS idx_events_tenant_session_ts ON events(tenant_id, session_id, ts);
-- Update existing index to be tenant-scoped
DROP INDEX IF EXISTS idx_events_session_ts;
CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);

-- Add tenant_id to fs_snapshots table
ALTER TABLE fs_snapshots ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_tenant ON fs_snapshots(tenant_id);
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_tenant_session_ts ON fs_snapshots(tenant_id, session_id, ts);
-- Update existing index to be tenant-scoped
DROP INDEX IF EXISTS idx_fs_snapshots_session_ts;
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts);

-- Add tenant_id to feedback_requests table
ALTER TABLE feedback_requests ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant ON feedback_requests(tenant_id);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant_status ON feedback_requests(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant_created ON feedback_requests(tenant_id, created_at);
-- Keep existing indexes
-- idx_feedback_task_id, idx_feedback_status, idx_feedback_expires_at already exist

-- Add tenant_id to audit_events table
ALTER TABLE audit_events ADD COLUMN tenant_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000';
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant ON audit_events(tenant_id);
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant_timestamp ON audit_events(tenant_id, timestamp);
-- Keep existing indexes for backward compatibility
-- idx_audit_events_session_id, idx_audit_events_timestamp, idx_audit_events_path already exist

-- Note: kv table is not tenant-scoped as it's for global system state
-- We keep it as-is for backward compatibility

-- Note on foreign key constraints:
-- SQLite does not allow adding REFERENCES constraints via ALTER TABLE with DEFAULT values.
-- Foreign key constraints will be enforced when new tables are created (not in this migration).
-- For existing data, we rely on application-level validation.
-- The default tenant_id '00000000-0000-0000-0000-000000000000' has been inserted above.
