-- Rollback M2: Remove multi-tenant support
-- This migration is destructive and should only be used in development

-- Note: SQLite does not support DROP COLUMN, so we cannot easily remove tenant_id columns
-- This rollback migration drops and recreates tables without tenant_id
-- All data will be lost when rolling back

PRAGMA foreign_keys = OFF;

-- Drop new indexes
DROP INDEX IF EXISTS idx_audit_events_tenant_timestamp;
DROP INDEX IF EXISTS idx_audit_events_tenant;
DROP INDEX IF EXISTS idx_feedback_requests_tenant_created;
DROP INDEX IF EXISTS idx_feedback_requests_tenant_status;
DROP INDEX IF EXISTS idx_feedback_requests_tenant;
DROP INDEX IF EXISTS idx_fs_snapshots_session_ts;
DROP INDEX IF EXISTS idx_fs_snapshots_tenant_session_ts;
DROP INDEX IF EXISTS idx_fs_snapshots_tenant;
DROP INDEX IF EXISTS idx_events_session_ts;
DROP INDEX IF EXISTS idx_events_tenant_session_ts;
DROP INDEX IF EXISTS idx_events_tenant;
DROP INDEX IF EXISTS idx_drafts_tenant_created;
DROP INDEX IF EXISTS idx_drafts_tenant;
DROP INDEX IF EXISTS idx_sessions_tenant_started;
DROP INDEX IF EXISTS idx_sessions_tenant_status;
DROP INDEX IF EXISTS idx_sessions_task;
DROP INDEX IF EXISTS idx_sessions_tenant;
DROP INDEX IF EXISTS idx_task_launch_params_tenant_session;
DROP INDEX IF EXISTS idx_task_launch_params_tenant;
DROP INDEX IF EXISTS idx_tasks_tenant_workspace_path;
DROP INDEX IF EXISTS idx_tasks_tenant_created;
DROP INDEX IF EXISTS idx_tasks_tenant_status;
DROP INDEX IF EXISTS idx_tasks_tenant;
DROP INDEX IF EXISTS idx_runtimes_tenant_type;
DROP INDEX IF EXISTS idx_runtimes_tenant;
DROP INDEX IF EXISTS idx_agents_tenant_unique_name_version;
DROP INDEX IF EXISTS idx_agents_tenant;
DROP INDEX IF EXISTS idx_workspaces_external_id;
DROP INDEX IF EXISTS idx_workspaces_tenant_unique_name;
DROP INDEX IF EXISTS idx_workspaces_tenant_name;
DROP INDEX IF EXISTS idx_workspaces_tenant;
DROP INDEX IF EXISTS idx_repos_tenant_unique_remote_url;
DROP INDEX IF EXISTS idx_repos_tenant_unique_root_path;
DROP INDEX IF EXISTS idx_repos_tenant_root_path;
DROP INDEX IF EXISTS idx_repos_tenant;
DROP INDEX IF EXISTS idx_tenants_status;
DROP INDEX IF EXISTS idx_tenants_slug;

-- Recreate original indexes
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_workspace_path ON tasks(workspace_path);
CREATE INDEX IF NOT EXISTS idx_sessions_task_id ON sessions(task_id);
CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts);

-- Drop tenants table
DROP TABLE IF EXISTS tenants;

PRAGMA foreign_keys = ON;

-- Note: tenant_id columns remain on tables due to SQLite limitations
-- A full rollback requires recreating all tables from the previous migration
-- For development, it's easier to drop the entire database and re-run migrations from scratch
