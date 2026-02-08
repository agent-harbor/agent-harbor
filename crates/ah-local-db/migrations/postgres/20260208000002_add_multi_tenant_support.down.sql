-- Rollback M2: Remove multi-tenant support (PostgreSQL)

-- Drop tenant-scoped indexes first
DROP INDEX IF EXISTS idx_audit_events_tenant_timestamp;
DROP INDEX IF EXISTS idx_audit_events_tenant;
DROP INDEX IF EXISTS idx_feedback_requests_tenant_created;
DROP INDEX IF EXISTS idx_feedback_requests_tenant_status;
DROP INDEX IF EXISTS idx_feedback_requests_tenant;
DROP INDEX IF EXISTS idx_fs_snapshots_tenant_session_ts;
DROP INDEX IF EXISTS idx_fs_snapshots_tenant;
DROP INDEX IF EXISTS idx_events_tenant_session_ts;
DROP INDEX IF EXISTS idx_events_tenant;
DROP INDEX IF EXISTS idx_drafts_tenant_created;
DROP INDEX IF EXISTS idx_drafts_tenant;
DROP INDEX IF EXISTS idx_task_launch_params_tenant_session;
DROP INDEX IF EXISTS idx_task_launch_params_tenant;
DROP INDEX IF EXISTS idx_sessions_tenant_started;
DROP INDEX IF EXISTS idx_sessions_tenant_status;
DROP INDEX IF EXISTS idx_sessions_tenant;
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

-- Drop tenant_id columns (this will fail if there are foreign key references)
ALTER TABLE audit_events DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE fs_snapshots DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE events DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE drafts DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE task_launch_params DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE tasks DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE runtimes DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE agents DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE workspaces DROP COLUMN IF EXISTS tenant_id;
ALTER TABLE repos DROP COLUMN IF EXISTS tenant_id;

-- Re-create original indexes
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_workspace_path ON tasks(workspace_path) WHERE workspace_path IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_sessions_task_id ON sessions(task_id);

-- Drop tenants table
DROP INDEX IF EXISTS idx_tenants_status;
DROP INDEX IF EXISTS idx_tenants_slug;
DROP TABLE IF EXISTS tenants;
