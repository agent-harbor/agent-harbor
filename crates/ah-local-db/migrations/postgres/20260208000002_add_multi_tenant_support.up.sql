-- M2: Add multi-tenant support (PostgreSQL)
-- Add org_id to all tables and bootstrap default tenant for single-user mode
--
-- PostgreSQL supports native UUID type for efficient org_id storage.
-- Using UUID extension for native UUID generation.

-- Create tenants table (root table for multi-tenancy)
CREATE TABLE IF NOT EXISTS orgs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'active',
    settings JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_tenants_slug ON orgs(slug);
CREATE INDEX IF NOT EXISTS idx_tenants_status ON orgs(status);

-- Bootstrap default tenant (tenant zero) for single-user deployments
-- This row is always present and used when deployment_mode = "single_user"
INSERT INTO orgs (id, name, slug, status) VALUES
    ('00000000-0000-0000-0000-000000000000'::UUID, 'Default', 'default', 'active')
ON CONFLICT (id) DO NOTHING;

-- Add org_id to repos table with foreign key constraint
ALTER TABLE repos ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_repos_tenant ON repos(org_id);
CREATE INDEX IF NOT EXISTS idx_repos_tenant_root_path ON repos(org_id, root_path);

-- Update repos UNIQUE constraints to be tenant-scoped
-- PostgreSQL supports partial unique indexes natively
CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_tenant_unique_root_path ON repos(org_id, root_path)
    WHERE root_path IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_tenant_unique_remote_url ON repos(org_id, remote_url)
    WHERE remote_url IS NOT NULL;

-- Add org_id to workspaces table
ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_workspaces_tenant ON workspaces(org_id);
CREATE INDEX IF NOT EXISTS idx_workspaces_tenant_name ON workspaces(org_id, name);
CREATE UNIQUE INDEX IF NOT EXISTS idx_workspaces_tenant_unique_name ON workspaces(org_id, name);
CREATE INDEX IF NOT EXISTS idx_workspaces_external_id ON workspaces(org_id, external_id)
    WHERE external_id IS NOT NULL;

-- Add org_id to agents table
ALTER TABLE agents ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_agents_tenant ON agents(org_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_agents_tenant_unique_name_version ON agents(org_id, name, version);

-- Add org_id to runtimes table
ALTER TABLE runtimes ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_runtimes_tenant ON runtimes(org_id);
CREATE INDEX IF NOT EXISTS idx_runtimes_tenant_type ON runtimes(org_id, type);

-- Add org_id to tasks table
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_tasks_tenant ON tasks(org_id);
-- Update existing indexes to be tenant-scoped (PostgreSQL High-Traffic Query Indexes per M6 spec)
DROP INDEX IF EXISTS idx_tasks_status;
DROP INDEX IF EXISTS idx_tasks_workspace_path;
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_status ON tasks(org_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_created ON tasks(org_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_workspace_path ON tasks(org_id, workspace_path)
    WHERE workspace_path IS NOT NULL;

-- Add org_id to sessions table
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_sessions_tenant ON sessions(org_id);
-- Update existing indexes to be tenant-scoped (PostgreSQL High-Traffic Query Indexes per M6 spec)
DROP INDEX IF EXISTS idx_sessions_task_id;
CREATE INDEX IF NOT EXISTS idx_sessions_task ON sessions(task_id);
CREATE INDEX IF NOT EXISTS idx_sessions_tenant_status ON sessions(org_id, status);
CREATE INDEX IF NOT EXISTS idx_sessions_tenant_started ON sessions(org_id, started_at DESC);

-- Add org_id to task_launch_params table
ALTER TABLE task_launch_params ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_task_launch_params_tenant ON task_launch_params(org_id);
CREATE INDEX IF NOT EXISTS idx_task_launch_params_tenant_session ON task_launch_params(org_id, session_id);

-- Add org_id to drafts table
ALTER TABLE drafts ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_drafts_tenant ON drafts(org_id);
CREATE INDEX IF NOT EXISTS idx_drafts_tenant_created ON drafts(org_id, created_at);

-- Add org_id to events table
ALTER TABLE events ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_events_tenant ON events(org_id);
CREATE INDEX IF NOT EXISTS idx_events_tenant_session_ts ON events(org_id, session_id, ts);
-- Update existing index to be tenant-scoped
DROP INDEX IF EXISTS idx_events_session_ts;
CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);

-- Add org_id to fs_snapshots table
ALTER TABLE fs_snapshots ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_tenant ON fs_snapshots(org_id);
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_tenant_session_ts ON fs_snapshots(org_id, session_id, ts);
-- Update existing index to be tenant-scoped
DROP INDEX IF EXISTS idx_fs_snapshots_session_ts;
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts);

-- Add org_id to feedback_requests table
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant ON feedback_requests(org_id);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant_status ON feedback_requests(org_id, status);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant_created ON feedback_requests(org_id, created_at);

-- Add org_id to audit_events table (PostgreSQL High-Traffic Query Indexes per M6 spec)
ALTER TABLE audit_events ADD COLUMN IF NOT EXISTS org_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES orgs(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant ON audit_events(org_id);
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant_timestamp ON audit_events(org_id, timestamp DESC);

-- Note: kv table is not tenant-scoped as it's for global system state
