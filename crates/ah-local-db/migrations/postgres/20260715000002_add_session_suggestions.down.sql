-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Revert Session-Sharing M9 `session_suggestions` table (PostgreSQL).

DROP INDEX IF EXISTS idx_session_suggestions_status;
DROP INDEX IF EXISTS idx_session_suggestions_tenant;
DROP INDEX IF EXISTS idx_session_suggestions_session;
DROP TABLE IF EXISTS session_suggestions;
