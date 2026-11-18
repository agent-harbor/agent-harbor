-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261118000200_session_wait_state_version.

ALTER TABLE session_wait_state DROP COLUMN version;
