-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback OT5: drop executor_team_authorizations and the issued_svids team
-- sub-scope. Destructive; development-only.

PRAGMA foreign_keys = OFF;

DROP INDEX IF EXISTS idx_executor_team_auth_executor;
DROP INDEX IF EXISTS idx_executor_team_auth_org_team;
DROP TABLE IF EXISTS executor_team_authorizations;

DROP INDEX IF EXISTS idx_issued_svids_team;
ALTER TABLE issued_svids DROP COLUMN team_id;
