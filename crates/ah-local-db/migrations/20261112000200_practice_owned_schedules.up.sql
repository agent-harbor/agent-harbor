-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Practice-owned scheduled tasks (specs/Scheduled-Tasks.md "Planned
-- Changes: Extension-Owned Schedules"; specs/Enabled-Practices.md
-- "Practice-owned server resources"; milestone EP5 of
-- milestones/2026-10-06-Enabled-Practices.milestones.org).
--
-- An Extension's `[[schedules]]` part is materialized by the server as one
-- scheduled task per instantiation scope in which the Extension is
-- effectively enabled, and retired by reconciliation when it no longer is.
--
-- * The owner key `(tenant, extension, part kind, part id, instantiation
--   scope)` is `org_id` plus the four `owner_*` columns; all four are NULL on
--   a manual task, which reconciliation never touches. `owner_scope` is the
--   scope's canonical text (`workspace:<ws>` or `repository:<ws>/<repo id>`).
-- * `owner_json` holds what the surfaces show and enforce about the owner:
--   the Extension's title, `on_retire`, the option each managed field comes
--   from, and the part's latest reconciliation error.
-- * `repository_id` is the catalog repository (`repos.id`) of a
--   repository-scope task; `workspace_uid` (migration
--   20261012000001_workspace_references) is now written for owned tasks.
-- * `retired_at` marks a task reconciliation retired: it never fires and
--   keeps its run history, and is revived with the same id. It is not the
--   `Disabled` soft-delete status.
--
-- One owned row per key: an owned task's name is derived from its whole key
-- (`practice:<extension>/<part kind>/<part id>@<scope>`), so the existing
-- UNIQUE (org_id, name) makes the key unique without a new unique index, and
-- two servers materializing the same key concurrently collide on it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): nullable columns and a non-unique partial index only. A build
-- before this migration reads the table without the new columns, so it sees
-- an owned row as a manual task (and would fire a retired one, whose
-- `next_fire_at` reconciliation clears).

ALTER TABLE scheduled_tasks ADD COLUMN owner_extension TEXT;
ALTER TABLE scheduled_tasks ADD COLUMN owner_part_kind TEXT;
ALTER TABLE scheduled_tasks ADD COLUMN owner_part_id TEXT;
ALTER TABLE scheduled_tasks ADD COLUMN owner_scope TEXT;
ALTER TABLE scheduled_tasks ADD COLUMN owner_json TEXT;
ALTER TABLE scheduled_tasks ADD COLUMN repository_id INTEGER;
ALTER TABLE scheduled_tasks ADD COLUMN retired_at TEXT;

CREATE INDEX ix_scheduled_tasks_owner
    ON scheduled_tasks (org_id, owner_extension, owner_part_kind, owner_part_id, owner_scope)
    WHERE owner_extension IS NOT NULL;
