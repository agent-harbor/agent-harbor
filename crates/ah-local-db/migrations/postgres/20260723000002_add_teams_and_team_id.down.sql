-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback OT1 (PostgreSQL twin). Destructive; development-only.

DROP INDEX IF EXISTS idx_starting_points_team;
DROP INDEX IF EXISTS idx_drafts_team;
DROP INDEX IF EXISTS idx_tasks_team;
DROP INDEX IF EXISTS idx_sessions_team;
DROP INDEX IF EXISTS idx_repos_team;
DROP INDEX IF EXISTS idx_workspaces_team;

ALTER TABLE hosted_executor_assignments  DROP COLUMN IF EXISTS team_id;
ALTER TABLE executor_gateways            DROP COLUMN IF EXISTS team_id;
ALTER TABLE session_suggestions DROP COLUMN IF EXISTS team_id;
ALTER TABLE feedback_requests   DROP COLUMN IF EXISTS team_id;
ALTER TABLE fs_snapshots        DROP COLUMN IF EXISTS team_id;
ALTER TABLE events              DROP COLUMN IF EXISTS team_id;
ALTER TABLE task_launch_params  DROP COLUMN IF EXISTS team_id;
ALTER TABLE starting_points     DROP COLUMN IF EXISTS team_id;
ALTER TABLE drafts              DROP COLUMN IF EXISTS team_id;
ALTER TABLE tasks               DROP COLUMN IF EXISTS team_id;
ALTER TABLE sessions            DROP COLUMN IF EXISTS team_id;
ALTER TABLE repos               DROP COLUMN IF EXISTS team_id;
ALTER TABLE workspaces          DROP COLUMN IF EXISTS team_id;

DROP TABLE IF EXISTS team_members;
DROP TABLE IF EXISTS teams;
