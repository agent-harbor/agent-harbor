-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The evaluation scheduler's record of each waiting item
-- (specs/Manager-Agent.md § The evaluation scheduler, "How it is built",
-- "Across a restart").
--
-- One row per inbox item the Manager's evaluation scheduler has evaluated or
-- held, keyed by the item's id, which names the wait (a session's next wait
-- has another id). A restarted scheduler resumes each item from its row, so
-- a point on the schedule already evaluated is not evaluated again, a
-- deadline already evaluated is not evaluated a second time, and an item a
-- decision was delivered to is not decided again. The scheduler deletes a
-- row when its item leaves the inbox.
--
-- * `held_total_ms`: how long the operator has held the item, which the
--   elapsed schedule does not count; `held_since_ms` (Unix ms): when the
--   hold under way began, NULL when the item is not held.
-- * `evaluated_position_ms`: where on the elapsed schedule (time since
--   entry, without the time held) the last evaluation fired; NULL before the
--   first.
-- * `evaluated_deadlines`: the JSON array of the cache deadlines (Unix ms)
--   the item was evaluated at.
-- * `delivered`: 1 once an evaluation delivered a decision to the wait.
--
-- No foreign key to `sessions`: an item of a recording-only session has no
-- store row.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table. A build before this migration does not know it and
-- keeps its timers in memory, as it always did.

CREATE TABLE manager_item_evaluations (
    item_id               TEXT PRIMARY KEY NOT NULL,
    org_id                TEXT NOT NULL,
    session_id            TEXT NOT NULL,
    held_total_ms         INTEGER NOT NULL DEFAULT 0,
    held_since_ms         INTEGER,
    evaluated_position_ms INTEGER,
    evaluated_deadlines   TEXT NOT NULL DEFAULT '[]',
    delivered             INTEGER NOT NULL DEFAULT 0,
    updated_at            TEXT NOT NULL
);
