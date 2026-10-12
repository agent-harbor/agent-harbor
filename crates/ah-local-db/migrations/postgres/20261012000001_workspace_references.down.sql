-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_sessions_workspace_uid;
DROP INDEX IF EXISTS idx_tasks_workspace_uid;

ALTER TABLE chat_room_bindings DROP COLUMN workspace_uid;
ALTER TABLE chat_rbac_mappings DROP COLUMN workspace_uid;
ALTER TABLE scheduled_tasks DROP COLUMN workspace_uid;
ALTER TABLE channels DROP COLUMN workspace_uid;
ALTER TABLE sessions DROP COLUMN workspace_uid;
ALTER TABLE tasks DROP COLUMN workspace_uid;
