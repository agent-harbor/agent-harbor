-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261208130000_session_recovery_replacement_stop.

ALTER TABLE session_recovery_attempts DROP COLUMN replacement_stopped_at;
ALTER TABLE session_recovery_attempts DROP COLUMN replacement_stop_json;
