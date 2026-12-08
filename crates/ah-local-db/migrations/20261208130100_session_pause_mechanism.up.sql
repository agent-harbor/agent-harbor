-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The mechanism that paused a supervised session, on its obligation
-- (specs/Agent-Session-Supervision.md §4, "Pausing and resuming a
-- daemon-launched session"; milestone M4, "Rehydrate RunningAgent/TaskExecutor
-- projections from an adopted runner").
--
-- * `pause_mechanism` is `cgroup-freeze` (the session cgroup was frozen)
--   or `signal-stop` (the session's process tree was stopped with signals)
--   while the session is paused, and NULL otherwise. A resume, also one by a
--   daemon that restarted after the pause, undoes the mechanism it names and
--   clears it. A paused session with no value was paused by a build that
--   froze the session cgroup only.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a nullable column. An older build neither reads nor writes it.

ALTER TABLE session_obligations ADD COLUMN pause_mechanism TEXT;
