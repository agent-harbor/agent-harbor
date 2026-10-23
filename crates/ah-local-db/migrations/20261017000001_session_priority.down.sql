-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261017000001_session_priority.

ALTER TABLE sessions DROP COLUMN priority;
