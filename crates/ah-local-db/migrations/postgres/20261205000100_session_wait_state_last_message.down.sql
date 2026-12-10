-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261205000100_session_wait_state_last_message.

ALTER TABLE session_wait_state DROP COLUMN last_message;
