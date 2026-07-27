-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL counterpart to the SQLite tenants/tenant_id -> orgs/org_id
-- migration. PostgreSQL rewrites dependent indexes, constraints, views, and
-- trigger relation dependencies to use renamed relations and columns. No
-- released migration at this boundary defines a trigger-function body that
-- names tenant_id (PostgreSQL does not rewrite procedural function source).
-- Explicit historical index names remain stable; generated constraint names
-- are renamed to match the schema produced by a fresh install.
-- https://www.postgresql.org/docs/current/sql-altertable.html

ALTER TABLE tenants RENAME TO orgs;

ALTER TABLE agents RENAME COLUMN tenant_id TO org_id;
ALTER TABLE audit_events RENAME COLUMN tenant_id TO org_id;
ALTER TABLE cloud_image_intents RENAME COLUMN tenant_id TO org_id;
ALTER TABLE drafts RENAME COLUMN tenant_id TO org_id;
ALTER TABLE events RENAME COLUMN tenant_id TO org_id;
ALTER TABLE executor_gateways RENAME COLUMN tenant_id TO org_id;
ALTER TABLE feedback_requests RENAME COLUMN tenant_id TO org_id;
ALTER TABLE fs_snapshots RENAME COLUMN tenant_id TO org_id;
ALTER TABLE hosted_executor_assignments RENAME COLUMN tenant_id TO org_id;
ALTER TABLE image_gc_reconciliation_runs RENAME COLUMN tenant_id TO org_id;
ALTER TABLE instance_leases RENAME COLUMN tenant_id TO org_id;
ALTER TABLE login_requests RENAME COLUMN tenant_id TO org_id;
ALTER TABLE repos RENAME COLUMN tenant_id TO org_id;
ALTER TABLE runtimes RENAME COLUMN tenant_id TO org_id;
ALTER TABLE session_suggestions RENAME COLUMN tenant_id TO org_id;
ALTER TABLE sessions RENAME COLUMN tenant_id TO org_id;
ALTER TABLE share_grants RENAME COLUMN tenant_id TO org_id;
ALTER TABLE starting_points RENAME COLUMN tenant_id TO org_id;
ALTER TABLE task_launch_params RENAME COLUMN tenant_id TO org_id;
ALTER TABLE tasks RENAME COLUMN tenant_id TO org_id;
ALTER TABLE vault_devices RENAME COLUMN tenant_id TO org_id;
ALTER TABLE vault_objects RENAME COLUMN tenant_id TO org_id;
ALTER TABLE vault_team_members RENAME COLUMN tenant_id TO org_id;
ALTER TABLE workspaces RENAME COLUMN tenant_id TO org_id;

ALTER TABLE orgs RENAME CONSTRAINT tenants_pkey TO orgs_pkey;
ALTER TABLE orgs RENAME CONSTRAINT tenants_slug_key TO orgs_slug_key;
ALTER TABLE agents RENAME CONSTRAINT agents_tenant_id_fkey TO agents_org_id_fkey;
ALTER TABLE audit_events RENAME CONSTRAINT audit_events_tenant_id_fkey TO audit_events_org_id_fkey;
ALTER TABLE cloud_image_intents RENAME CONSTRAINT cloud_image_intents_tenant_id_fkey TO cloud_image_intents_org_id_fkey;
ALTER TABLE drafts RENAME CONSTRAINT drafts_tenant_id_fkey TO drafts_org_id_fkey;
ALTER TABLE events RENAME CONSTRAINT events_tenant_id_fkey TO events_org_id_fkey;
ALTER TABLE feedback_requests RENAME CONSTRAINT feedback_requests_tenant_id_fkey TO feedback_requests_org_id_fkey;
ALTER TABLE fs_snapshots RENAME CONSTRAINT fs_snapshots_tenant_id_fkey TO fs_snapshots_org_id_fkey;
ALTER TABLE image_gc_reconciliation_runs RENAME CONSTRAINT image_gc_reconciliation_runs_tenant_id_fkey TO image_gc_reconciliation_runs_org_id_fkey;
ALTER TABLE repos RENAME CONSTRAINT repos_tenant_id_fkey TO repos_org_id_fkey;
ALTER TABLE runtimes RENAME CONSTRAINT runtimes_tenant_id_fkey TO runtimes_org_id_fkey;
ALTER TABLE sessions RENAME CONSTRAINT sessions_tenant_id_fkey TO sessions_org_id_fkey;
ALTER TABLE starting_points RENAME CONSTRAINT starting_points_tenant_id_fkey TO starting_points_org_id_fkey;
ALTER TABLE task_launch_params RENAME CONSTRAINT task_launch_params_tenant_id_fkey TO task_launch_params_org_id_fkey;
ALTER TABLE tasks RENAME CONSTRAINT tasks_tenant_id_fkey TO tasks_org_id_fkey;
ALTER TABLE workspaces RENAME CONSTRAINT workspaces_tenant_id_fkey TO workspaces_org_id_fkey;
