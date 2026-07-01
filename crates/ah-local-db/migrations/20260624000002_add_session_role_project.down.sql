-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverses `20260624000002_add_session_role_project.up.sql`.

DROP INDEX IF EXISTS idx_sessions_role;
DROP INDEX IF EXISTS idx_sessions_project_id;
ALTER TABLE sessions DROP COLUMN project_id;
ALTER TABLE sessions DROP COLUMN role;
