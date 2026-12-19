-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261205000400_session_wait_state_gates.

DROP INDEX IF EXISTS idx_session_wait_state_gated;
ALTER TABLE session_wait_state DROP COLUMN gates;
