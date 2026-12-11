-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261208130100_session_pause_mechanism.

ALTER TABLE session_obligations DROP COLUMN pause_mechanism;
