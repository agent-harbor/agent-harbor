-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_session_handles_name;
DROP INDEX IF EXISTS idx_session_handles_current_session;
DROP INDEX IF EXISTS idx_session_handles_current_name;
DROP TABLE IF EXISTS session_handles;
