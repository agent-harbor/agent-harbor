-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback OT5 (PostgreSQL twin). Destructive; development-only.

DROP INDEX IF EXISTS idx_executor_team_auth_executor;
DROP INDEX IF EXISTS idx_executor_team_auth_org_team;
DROP TABLE IF EXISTS executor_team_authorizations;

DROP INDEX IF EXISTS idx_issued_svids_team;
ALTER TABLE issued_svids DROP COLUMN IF EXISTS team_id;
