-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rename the durable isolation entity from tenants/tenant_id to orgs/org_id.
--
-- This migration intentionally preserves the historical `tenant` terminology
-- in index names and in application isolation types. The schema contract
-- changes only the root table and isolation-key column names.
--
-- SQLite updates indexes, foreign keys, views, and triggers when a table or
-- column is renamed. A rename fails atomically if a dependent view or trigger
-- cannot be rewritten, rather than leaving an ambiguous schema.
-- https://sqlite.org/lang_altertable.html

ALTER TABLE tenants RENAME TO orgs;

ALTER TABLE agents RENAME COLUMN tenant_id TO org_id;
ALTER TABLE audit_events RENAME COLUMN tenant_id TO org_id;
ALTER TABLE channel_messages RENAME COLUMN tenant_id TO org_id;
ALTER TABLE channel_secrets RENAME COLUMN tenant_id TO org_id;
ALTER TABLE channels RENAME COLUMN tenant_id TO org_id;
ALTER TABLE chat_org_installs RENAME COLUMN tenant_id TO org_id;
ALTER TABLE chat_project_bindings RENAME COLUMN tenant_id TO org_id;
ALTER TABLE chat_rbac_mappings RENAME COLUMN tenant_id TO org_id;
ALTER TABLE chat_room_bindings RENAME COLUMN tenant_id TO org_id;
ALTER TABLE chat_user_bindings RENAME COLUMN tenant_id TO org_id;
ALTER TABLE cloud_image_intents RENAME COLUMN tenant_id TO org_id;
ALTER TABLE delegated_agent_cost_ledger RENAME COLUMN tenant_id TO org_id;
ALTER TABLE delegated_agent_outbound_counters RENAME COLUMN tenant_id TO org_id;
ALTER TABLE delegated_agent_workspace_templates RENAME COLUMN tenant_id TO org_id;
ALTER TABLE delegated_agents RENAME COLUMN tenant_id TO org_id;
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
ALTER TABLE repository_catalog RENAME COLUMN tenant_id TO org_id;
ALTER TABLE runtimes RENAME COLUMN tenant_id TO org_id;
ALTER TABLE scheduled_task_run_extras RENAME COLUMN tenant_id TO org_id;
ALTER TABLE scheduled_task_runs RENAME COLUMN tenant_id TO org_id;
ALTER TABLE scheduled_tasks RENAME COLUMN tenant_id TO org_id;
ALTER TABLE scheduled_tasks_wakeup_signals RENAME COLUMN tenant_id TO org_id;
ALTER TABLE session_suggestions RENAME COLUMN tenant_id TO org_id;
ALTER TABLE sessions RENAME COLUMN tenant_id TO org_id;
ALTER TABLE share_grants RENAME COLUMN tenant_id TO org_id;
ALTER TABLE start_token_uses RENAME COLUMN tenant_id TO org_id;
ALTER TABLE starting_points RENAME COLUMN tenant_id TO org_id;
ALTER TABLE task_launch_params RENAME COLUMN tenant_id TO org_id;
ALTER TABLE tasks RENAME COLUMN tenant_id TO org_id;
ALTER TABLE tenant_data_keys RENAME COLUMN tenant_id TO org_id;
ALTER TABLE vault_devices RENAME COLUMN tenant_id TO org_id;
ALTER TABLE vault_objects RENAME COLUMN tenant_id TO org_id;
ALTER TABLE vault_team_members RENAME COLUMN tenant_id TO org_id;
ALTER TABLE workspaces RENAME COLUMN tenant_id TO org_id;
