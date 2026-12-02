-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The latest runner report of a session obligation
-- (specs/Agent-Session-Supervision.md section 3.3; milestone M4,
-- deliverable 6; operator decision 2026-11-25).
--
-- A runner sends a heartbeat every 5 s carrying its execution epoch and the
-- state of its session cgroup, and an end record when its execution ends.
-- The daemon keeps the latest of them, as the runner's JSON report, in this
-- one column, and its arrival time in the existing `latest_heartbeat_at`.
-- Only a report of the obligation's current `execution_epoch` is stored, and
-- storing one changes neither `revision` nor the observed state.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. An older build neither reads nor writes it.

ALTER TABLE session_obligations ADD COLUMN latest_heartbeat_json text;
