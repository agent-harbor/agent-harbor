-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261112000200_practice_owned_schedules.

DROP INDEX IF EXISTS ix_scheduled_tasks_owner;
ALTER TABLE scheduled_tasks DROP COLUMN retired_at;
ALTER TABLE scheduled_tasks DROP COLUMN repository_id;
ALTER TABLE scheduled_tasks DROP COLUMN owner_json;
ALTER TABLE scheduled_tasks DROP COLUMN owner_scope;
ALTER TABLE scheduled_tasks DROP COLUMN owner_part_id;
ALTER TABLE scheduled_tasks DROP COLUMN owner_part_kind;
ALTER TABLE scheduled_tasks DROP COLUMN owner_extension;
