-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Workspace references by identity (specs/Workspace-Repositories.md
-- "Identity" → Migration; campaign milestone WA1). The PostgreSQL twin of the
-- SQLite migration of the same version, which explains the columns: each table
-- that references a workspace by path, integer id or free-form string gains a
-- nullable `workspace_uid` holding the `ws_<ULID>` catalog identity, with no
-- foreign key so history keeps naming a deleted workspace. The original
-- columns stay unchanged.
--
-- `chat_project_bindings` and `delegated_agents` exist only in the SQLite
-- schema, so their columns have no twin here.
--
-- PostgreSQL needs no counterpart of the SQLite high-water-mark repair: a
-- sequence is never reset by the `ALTER TABLE` that added the catalog columns,
-- so `workspaces_id_seq` never issues an id twice.

ALTER TABLE tasks ADD COLUMN workspace_uid text;
ALTER TABLE sessions ADD COLUMN workspace_uid text;
ALTER TABLE channels ADD COLUMN workspace_uid text;
ALTER TABLE scheduled_tasks ADD COLUMN workspace_uid text;
ALTER TABLE chat_rbac_mappings ADD COLUMN workspace_uid text;
ALTER TABLE chat_room_bindings ADD COLUMN workspace_uid text;

CREATE INDEX idx_tasks_workspace_uid ON tasks USING btree (org_id, workspace_uid)
    WHERE (workspace_uid IS NOT NULL);
CREATE INDEX idx_sessions_workspace_uid ON sessions USING btree (org_id, workspace_uid)
    WHERE (workspace_uid IS NOT NULL);
