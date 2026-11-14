-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. `repository_id` is `bigint` so both backends decode it
-- as i64. The table's tenant posture (row-level security and the worker and
-- request grants on `scheduled_tasks`) is unchanged: the new columns are read
-- and written by the statements that already reach the table.

ALTER TABLE scheduled_tasks ADD COLUMN owner_extension text;
ALTER TABLE scheduled_tasks ADD COLUMN owner_part_kind text;
ALTER TABLE scheduled_tasks ADD COLUMN owner_part_id text;
ALTER TABLE scheduled_tasks ADD COLUMN owner_scope text;
ALTER TABLE scheduled_tasks ADD COLUMN owner_json text;
ALTER TABLE scheduled_tasks ADD COLUMN repository_id bigint;
ALTER TABLE scheduled_tasks ADD COLUMN retired_at text;

CREATE INDEX ix_scheduled_tasks_owner
    ON scheduled_tasks USING btree (org_id, owner_extension, owner_part_kind, owner_part_id, owner_scope)
    WHERE (owner_extension IS NOT NULL);
