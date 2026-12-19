-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261206000100_session_wait_state_commands.

DROP INDEX IF EXISTS idx_session_wait_state_commanded;
ALTER TABLE session_wait_state DROP COLUMN commands;
