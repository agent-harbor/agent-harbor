-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The physical stop of a fenced recovery replacement on the recovery attempt
-- ledger (specs/Agent-Session-Supervision.md §8 SS-14 and §3.4 rule 3;
-- milestone M4, "Stop a fenced recovery replacement physically before
-- terminal state is published").
--
-- * `replacement_stop_json` is the `ReplacementStopConfirmation` that
--   confirmed the replacement's runner and its exact agent tree gone after
--   its fence (`replacement_fence_id`) was recorded: the fence it acted on,
--   the epoch, the runner's identity and how it was retired, and the
--   boundary that proved the agent's tree absent. A terminal commit whose
--   record names that fence requires it for every launched replacement of
--   the current epoch.
-- * `replacement_stopped_at` is when it was recorded (database time).
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): nullable columns. An older build neither reads nor writes them.

ALTER TABLE session_recovery_attempts ADD COLUMN replacement_stop_json text;
ALTER TABLE session_recovery_attempts ADD COLUMN replacement_stopped_at text;
