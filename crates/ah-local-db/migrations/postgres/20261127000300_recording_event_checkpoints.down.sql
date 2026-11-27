-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261127000300_recording_event_checkpoints. Readers decode the
-- recordings from their start again.

DROP INDEX IF EXISTS idx_recording_event_checkpoints_max;

DROP TABLE IF EXISTS recording_event_checkpoints;
