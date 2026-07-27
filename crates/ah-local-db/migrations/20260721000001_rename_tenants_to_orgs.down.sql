-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Restore the pre-rename tenants/tenant_id schema. SQLx reverts later
-- org-aware migrations before this file, so every listed table is present in
-- the same shape the forward migration transformed.

ALTER TABLE agents RENAME COLUMN org_id TO tenant_id;
ALTER TABLE audit_events RENAME COLUMN org_id TO tenant_id;
ALTER TABLE channel_messages RENAME COLUMN org_id TO tenant_id;
ALTER TABLE channel_secrets RENAME COLUMN org_id TO tenant_id;
ALTER TABLE channels RENAME COLUMN org_id TO tenant_id;
ALTER TABLE chat_org_installs RENAME COLUMN org_id TO tenant_id;
ALTER TABLE chat_project_bindings RENAME COLUMN org_id TO tenant_id;
ALTER TABLE chat_rbac_mappings RENAME COLUMN org_id TO tenant_id;
ALTER TABLE chat_room_bindings RENAME COLUMN org_id TO tenant_id;
ALTER TABLE chat_user_bindings RENAME COLUMN org_id TO tenant_id;
ALTER TABLE cloud_image_intents RENAME COLUMN org_id TO tenant_id;
ALTER TABLE delegated_agent_cost_ledger RENAME COLUMN org_id TO tenant_id;
ALTER TABLE delegated_agent_outbound_counters RENAME COLUMN org_id TO tenant_id;
ALTER TABLE delegated_agent_workspace_templates RENAME COLUMN org_id TO tenant_id;
ALTER TABLE delegated_agents RENAME COLUMN org_id TO tenant_id;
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
ALTER TABLE repository_catalog RENAME COLUMN org_id TO tenant_id;
ALTER TABLE runtimes RENAME COLUMN org_id TO tenant_id;
ALTER TABLE scheduled_task_run_extras RENAME COLUMN org_id TO tenant_id;
ALTER TABLE scheduled_task_runs RENAME COLUMN org_id TO tenant_id;
ALTER TABLE scheduled_tasks RENAME COLUMN org_id TO tenant_id;
ALTER TABLE scheduled_tasks_wakeup_signals RENAME COLUMN org_id TO tenant_id;
ALTER TABLE session_suggestions RENAME COLUMN org_id TO tenant_id;
ALTER TABLE sessions RENAME COLUMN org_id TO tenant_id;
ALTER TABLE share_grants RENAME COLUMN org_id TO tenant_id;
ALTER TABLE start_token_uses RENAME COLUMN org_id TO tenant_id;
ALTER TABLE starting_points RENAME COLUMN org_id TO tenant_id;
ALTER TABLE task_launch_params RENAME COLUMN org_id TO tenant_id;
ALTER TABLE tasks RENAME COLUMN org_id TO tenant_id;
ALTER TABLE tenant_data_keys RENAME COLUMN org_id TO tenant_id;
ALTER TABLE vault_devices RENAME COLUMN org_id TO tenant_id;
ALTER TABLE vault_objects RENAME COLUMN org_id TO tenant_id;
ALTER TABLE vault_team_members RENAME COLUMN org_id TO tenant_id;
ALTER TABLE workspaces RENAME COLUMN org_id TO tenant_id;

ALTER TABLE orgs RENAME TO tenants;
