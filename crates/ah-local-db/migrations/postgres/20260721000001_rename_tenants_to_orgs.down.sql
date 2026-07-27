-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Restore the pre-rename PostgreSQL schema and generated constraint names.

ALTER TABLE agents RENAME COLUMN org_id TO tenant_id;
ALTER TABLE audit_events RENAME COLUMN org_id TO tenant_id;
ALTER TABLE cloud_image_intents RENAME COLUMN org_id TO tenant_id;
ALTER TABLE drafts RENAME COLUMN org_id TO tenant_id;
ALTER TABLE events RENAME COLUMN org_id TO tenant_id;
ALTER TABLE executor_gateways RENAME COLUMN org_id TO tenant_id;
ALTER TABLE feedback_requests RENAME COLUMN org_id TO tenant_id;
ALTER TABLE fs_snapshots RENAME COLUMN org_id TO tenant_id;
ALTER TABLE hosted_executor_assignments RENAME COLUMN org_id TO tenant_id;
ALTER TABLE image_gc_reconciliation_runs RENAME COLUMN org_id TO tenant_id;
ALTER TABLE instance_leases RENAME COLUMN org_id TO tenant_id;
ALTER TABLE login_requests RENAME COLUMN org_id TO tenant_id;
ALTER TABLE repos RENAME COLUMN org_id TO tenant_id;
ALTER TABLE runtimes RENAME COLUMN org_id TO tenant_id;
ALTER TABLE session_suggestions RENAME COLUMN org_id TO tenant_id;
ALTER TABLE sessions RENAME COLUMN org_id TO tenant_id;
ALTER TABLE share_grants RENAME COLUMN org_id TO tenant_id;
ALTER TABLE starting_points RENAME COLUMN org_id TO tenant_id;
ALTER TABLE task_launch_params RENAME COLUMN org_id TO tenant_id;
ALTER TABLE tasks RENAME COLUMN org_id TO tenant_id;
ALTER TABLE vault_devices RENAME COLUMN org_id TO tenant_id;
ALTER TABLE vault_objects RENAME COLUMN org_id TO tenant_id;
ALTER TABLE vault_team_members RENAME COLUMN org_id TO tenant_id;
ALTER TABLE workspaces RENAME COLUMN org_id TO tenant_id;

ALTER TABLE orgs RENAME CONSTRAINT orgs_pkey TO tenants_pkey;
ALTER TABLE orgs RENAME CONSTRAINT orgs_slug_key TO tenants_slug_key;
ALTER TABLE agents RENAME CONSTRAINT agents_org_id_fkey TO agents_tenant_id_fkey;
ALTER TABLE audit_events RENAME CONSTRAINT audit_events_org_id_fkey TO audit_events_tenant_id_fkey;
ALTER TABLE cloud_image_intents RENAME CONSTRAINT cloud_image_intents_org_id_fkey TO cloud_image_intents_tenant_id_fkey;
ALTER TABLE drafts RENAME CONSTRAINT drafts_org_id_fkey TO drafts_tenant_id_fkey;
ALTER TABLE events RENAME CONSTRAINT events_org_id_fkey TO events_tenant_id_fkey;
ALTER TABLE feedback_requests RENAME CONSTRAINT feedback_requests_org_id_fkey TO feedback_requests_tenant_id_fkey;
ALTER TABLE fs_snapshots RENAME CONSTRAINT fs_snapshots_org_id_fkey TO fs_snapshots_tenant_id_fkey;
ALTER TABLE image_gc_reconciliation_runs RENAME CONSTRAINT image_gc_reconciliation_runs_org_id_fkey TO image_gc_reconciliation_runs_tenant_id_fkey;
ALTER TABLE repos RENAME CONSTRAINT repos_org_id_fkey TO repos_tenant_id_fkey;
ALTER TABLE runtimes RENAME CONSTRAINT runtimes_org_id_fkey TO runtimes_tenant_id_fkey;
ALTER TABLE sessions RENAME CONSTRAINT sessions_org_id_fkey TO sessions_tenant_id_fkey;
ALTER TABLE starting_points RENAME CONSTRAINT starting_points_org_id_fkey TO starting_points_tenant_id_fkey;
ALTER TABLE task_launch_params RENAME CONSTRAINT task_launch_params_org_id_fkey TO task_launch_params_tenant_id_fkey;
ALTER TABLE tasks RENAME CONSTRAINT tasks_org_id_fkey TO tasks_tenant_id_fkey;
ALTER TABLE workspaces RENAME CONSTRAINT workspaces_org_id_fkey TO workspaces_tenant_id_fkey;

ALTER TABLE orgs RENAME TO tenants;
