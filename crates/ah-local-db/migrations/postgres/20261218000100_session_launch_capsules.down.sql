-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261218000100_session_launch_capsules.

ALTER TABLE session_obligations DROP COLUMN current_capsule_epoch;
ALTER TABLE session_obligations DROP COLUMN current_capsule_generation;
DROP TABLE session_launch_capsules;
