-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Workspace references by identity (specs/Workspace-Repositories.md
-- "Identity" → Migration; campaign milestone WA1).
--
-- Workspaces used to be referenced three incompatible ways: by a filesystem
-- path (`tasks.workspace_path`, `sessions.workspace_path`,
-- `channels.workspace_path`, and the `workspace_path` of a scheduled task's
-- task payload), by the integer `workspaces.id` (`sessions.workspace_id`), and
-- by free-form user-supplied strings (`chat_project_bindings`,
-- `chat_rbac_mappings`, `chat_room_bindings` and `delegated_agents`
-- `workspace_id`). Each of those tables gains a nullable `workspace_uid`: the
-- workspace's `ws_<ULID>` catalog identity.
--
-- * The original columns are kept unchanged, so every row stays readable and
--   the history a deletion or a reconciliation leaves behind is intact.
-- * `workspace_uid` deliberately has no foreign key: a task or session keeps
--   naming its workspace after the catalog row is deleted
--   (specs/Workspaces.md "ah workspace delete").
-- * New rows are written with it (a task created for a named workspace); rows
--   that predate it are filled by `ah workspace migrate`, which maps each
--   family exactly and reports, rather than guesses, what it cannot map.
--   This migration fills nothing: the path family needs the workspace detected
--   on disk, which SQL cannot do, and a mapping written here could not be
--   previewed by `ah workspace migrate --dry-run`.
-- * `delegated_agent_sessions.workspace_path` is not a workspace reference: it
--   is the working directory a delegated agent session's sandbox was
--   materialized into from its template.
--
-- The workspaces id high-water mark. Migration 20261011000001_workspace_catalog
-- rebuilt `workspaces`; dropping an AUTOINCREMENT table deletes its
-- `sqlite_sequence` row, and re-inserting the rows sets the counter to the
-- largest surviving id, so an id deleted before that rebuild could be issued
-- again. Workspaces can now be deleted, and an integer id is still how
-- `sessions.workspace_id` and legacy DB-workspace configuration keys name a
-- workspace, so a reused id would attach that history and configuration to a
-- different workspace. The counter is raised to the largest id anything still
-- holds: a surviving row, a session reference, a numeric DB-workspace
-- configuration key, or a numeric free-form reference. An id that nothing
-- holds any more cannot be confused with anything, so skipping it is all
-- that is needed. (https://www.sqlite.org/autoinc.html: the sequence table
-- may be modified with ordinary INSERT and UPDATE statements.)

ALTER TABLE tasks ADD COLUMN workspace_uid TEXT;
ALTER TABLE sessions ADD COLUMN workspace_uid TEXT;
ALTER TABLE channels ADD COLUMN workspace_uid TEXT;
ALTER TABLE scheduled_tasks ADD COLUMN workspace_uid TEXT;
ALTER TABLE chat_project_bindings ADD COLUMN workspace_uid TEXT;
ALTER TABLE chat_rbac_mappings ADD COLUMN workspace_uid TEXT;
ALTER TABLE chat_room_bindings ADD COLUMN workspace_uid TEXT;
ALTER TABLE delegated_agents ADD COLUMN workspace_uid TEXT;

CREATE INDEX idx_tasks_workspace_uid ON tasks(org_id, workspace_uid)
    WHERE workspace_uid IS NOT NULL;
CREATE INDEX idx_sessions_workspace_uid ON sessions(org_id, workspace_uid)
    WHERE workspace_uid IS NOT NULL;

INSERT INTO sqlite_sequence (name, seq)
SELECT 'workspaces', 0
 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'workspaces');

UPDATE sqlite_sequence
   SET seq = MAX(
        seq,
        (SELECT COALESCE(MAX(id), 0) FROM workspaces),
        (SELECT COALESCE(MAX(workspace_id), 0) FROM sessions),
        (SELECT COALESCE(MAX(CAST(scope_key AS INTEGER)), 0) FROM config_fragments
          WHERE scope = 'workspace' AND scope_key <> '' AND scope_key NOT GLOB '*[^0-9]*'
            AND length(scope_key) <= 18),
        (SELECT COALESCE(MAX(CAST(scope_key AS INTEGER)), 0) FROM config_files
          WHERE scope = 'workspace' AND scope_key <> '' AND scope_key NOT GLOB '*[^0-9]*'
            AND length(scope_key) <= 18),
        (SELECT COALESCE(MAX(CAST(workspace_id AS INTEGER)), 0) FROM chat_project_bindings
          WHERE workspace_id <> '' AND workspace_id NOT GLOB '*[^0-9]*'
            AND length(workspace_id) <= 18),
        (SELECT COALESCE(MAX(CAST(workspace_id AS INTEGER)), 0) FROM chat_rbac_mappings
          WHERE workspace_id <> '' AND workspace_id NOT GLOB '*[^0-9]*'
            AND length(workspace_id) <= 18),
        (SELECT COALESCE(MAX(CAST(workspace_id AS INTEGER)), 0) FROM chat_room_bindings
          WHERE workspace_id <> '' AND workspace_id NOT GLOB '*[^0-9]*'
            AND length(workspace_id) <= 18),
        (SELECT COALESCE(MAX(CAST(workspace_id AS INTEGER)), 0) FROM delegated_agents
          WHERE workspace_id <> '' AND workspace_id NOT GLOB '*[^0-9]*'
            AND length(workspace_id) <= 18)
       )
 WHERE name = 'workspaces';
