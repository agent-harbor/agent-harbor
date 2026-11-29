-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261127000100_session_runner_heartbeat.

ALTER TABLE session_obligations DROP COLUMN latest_heartbeat_json;
