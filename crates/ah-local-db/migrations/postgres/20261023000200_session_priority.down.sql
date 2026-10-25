-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261023000200_session_priority.

ALTER TABLE sessions DROP COLUMN priority;
