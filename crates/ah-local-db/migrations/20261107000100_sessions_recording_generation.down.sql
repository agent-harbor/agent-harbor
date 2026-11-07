-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261107000100_sessions_recording_generation.

DROP TRIGGER sessions_imported_marker_from_recording_generation;
DROP TRIGGER sessions_recording_generation_from_imported_marker;
ALTER TABLE sessions DROP COLUMN recording_generation;
