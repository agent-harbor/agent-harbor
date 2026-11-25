-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261124000200_session_wait_state_source.

ALTER TABLE session_wait_state DROP COLUMN wait_source;
