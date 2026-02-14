-- M2: Add multi-tenant support (PostgreSQL)
-- Add tenant_id to all tables and bootstrap default tenant for single-user mode
--
-- PostgreSQL supports native UUID type for efficient tenant_id storage.
-- Using UUID extension for native UUID generation.

-- Create tenants table (root table for multi-tenancy)
CREATE TABLE IF NOT EXISTS tenants (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'active',
    settings JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_tenants_slug ON tenants(slug);
CREATE INDEX IF NOT EXISTS idx_tenants_status ON tenants(status);

-- Bootstrap default tenant (tenant zero) for single-user deployments
-- This row is always present and used when deployment_mode = "single_user"
INSERT INTO tenants (id, name, slug, status) VALUES
    ('00000000-0000-0000-0000-000000000000'::UUID, 'Default', 'default', 'active')
ON CONFLICT (id) DO NOTHING;

-- Add tenant_id to repos table with foreign key constraint
ALTER TABLE repos ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_repos_tenant ON repos(tenant_id);
CREATE INDEX IF NOT EXISTS idx_repos_tenant_root_path ON repos(tenant_id, root_path);

-- Update repos UNIQUE constraints to be tenant-scoped
-- PostgreSQL supports partial unique indexes natively
CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_tenant_unique_root_path ON repos(tenant_id, root_path)
    WHERE root_path IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_repos_tenant_unique_remote_url ON repos(tenant_id, remote_url)
    WHERE remote_url IS NOT NULL;

-- Add tenant_id to workspaces table
ALTER TABLE workspaces ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_workspaces_tenant ON workspaces(tenant_id);
CREATE INDEX IF NOT EXISTS idx_workspaces_tenant_name ON workspaces(tenant_id, name);
CREATE UNIQUE INDEX IF NOT EXISTS idx_workspaces_tenant_unique_name ON workspaces(tenant_id, name);
CREATE INDEX IF NOT EXISTS idx_workspaces_external_id ON workspaces(tenant_id, external_id)
    WHERE external_id IS NOT NULL;

-- Add tenant_id to agents table
ALTER TABLE agents ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_agents_tenant ON agents(tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_agents_tenant_unique_name_version ON agents(tenant_id, name, version);

-- Add tenant_id to runtimes table
ALTER TABLE runtimes ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_runtimes_tenant ON runtimes(tenant_id);
CREATE INDEX IF NOT EXISTS idx_runtimes_tenant_type ON runtimes(tenant_id, type);

-- Add tenant_id to tasks table
ALTER TABLE tasks ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_tasks_tenant ON tasks(tenant_id);
-- Update existing indexes to be tenant-scoped (PostgreSQL High-Traffic Query Indexes per M6 spec)
DROP INDEX IF EXISTS idx_tasks_status;
DROP INDEX IF EXISTS idx_tasks_workspace_path;
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_status ON tasks(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_created ON tasks(tenant_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_workspace_path ON tasks(tenant_id, workspace_path)
    WHERE workspace_path IS NOT NULL;

-- Add tenant_id to sessions table
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_sessions_tenant ON sessions(tenant_id);
-- Update existing indexes to be tenant-scoped (PostgreSQL High-Traffic Query Indexes per M6 spec)
DROP INDEX IF EXISTS idx_sessions_task_id;
CREATE INDEX IF NOT EXISTS idx_sessions_task ON sessions(task_id);
CREATE INDEX IF NOT EXISTS idx_sessions_tenant_status ON sessions(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_sessions_tenant_started ON sessions(tenant_id, started_at DESC);

-- Add tenant_id to task_launch_params table
ALTER TABLE task_launch_params ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_task_launch_params_tenant ON task_launch_params(tenant_id);
CREATE INDEX IF NOT EXISTS idx_task_launch_params_tenant_session ON task_launch_params(tenant_id, session_id);

-- Add tenant_id to drafts table
ALTER TABLE drafts ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_drafts_tenant ON drafts(tenant_id);
CREATE INDEX IF NOT EXISTS idx_drafts_tenant_created ON drafts(tenant_id, created_at);

-- Add tenant_id to events table
ALTER TABLE events ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_events_tenant ON events(tenant_id);
CREATE INDEX IF NOT EXISTS idx_events_tenant_session_ts ON events(tenant_id, session_id, ts);
-- Update existing index to be tenant-scoped
DROP INDEX IF EXISTS idx_events_session_ts;
CREATE INDEX IF NOT EXISTS idx_events_session_ts ON events(session_id, ts);

-- Add tenant_id to fs_snapshots table
ALTER TABLE fs_snapshots ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_tenant ON fs_snapshots(tenant_id);
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_tenant_session_ts ON fs_snapshots(tenant_id, session_id, ts);
-- Update existing index to be tenant-scoped
DROP INDEX IF EXISTS idx_fs_snapshots_session_ts;
CREATE INDEX IF NOT EXISTS idx_fs_snapshots_session_ts ON fs_snapshots(session_id, ts);

-- Add tenant_id to feedback_requests table
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant ON feedback_requests(tenant_id);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant_status ON feedback_requests(tenant_id, status);
CREATE INDEX IF NOT EXISTS idx_feedback_requests_tenant_created ON feedback_requests(tenant_id, created_at);

-- Add tenant_id to audit_events table (PostgreSQL High-Traffic Query Indexes per M6 spec)
ALTER TABLE audit_events ADD COLUMN IF NOT EXISTS tenant_id UUID NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'::UUID
    REFERENCES tenants(id) ON DELETE RESTRICT;
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant ON audit_events(tenant_id);
CREATE INDEX IF NOT EXISTS idx_audit_events_tenant_timestamp ON audit_events(tenant_id, timestamp DESC);

-- Note: kv table is not tenant-scoped as it's for global system state
