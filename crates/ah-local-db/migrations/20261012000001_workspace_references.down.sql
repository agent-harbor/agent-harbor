-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The raised `sqlite_sequence` high-water mark is kept: lowering it again
-- would let a deleted workspace id be issued twice.

DROP INDEX IF EXISTS idx_sessions_workspace_uid;
DROP INDEX IF EXISTS idx_tasks_workspace_uid;

ALTER TABLE delegated_agents DROP COLUMN workspace_uid;
ALTER TABLE chat_room_bindings DROP COLUMN workspace_uid;
ALTER TABLE chat_rbac_mappings DROP COLUMN workspace_uid;
ALTER TABLE chat_project_bindings DROP COLUMN workspace_uid;
ALTER TABLE scheduled_tasks DROP COLUMN workspace_uid;
ALTER TABLE channels DROP COLUMN workspace_uid;
ALTER TABLE sessions DROP COLUMN workspace_uid;
ALTER TABLE tasks DROP COLUMN workspace_uid;
