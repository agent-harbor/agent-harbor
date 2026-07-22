-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback OT1: drop the team_id sub-scope columns/indexes and the
-- teams/team_members tables. Destructive; development-only.

PRAGMA foreign_keys = OFF;

-- Composite team indexes.
DROP INDEX IF EXISTS idx_delegated_agents_team;
DROP INDEX IF EXISTS idx_scheduled_tasks_team;
DROP INDEX IF EXISTS idx_starting_points_team;
DROP INDEX IF EXISTS idx_drafts_team;
DROP INDEX IF EXISTS idx_tasks_team;
DROP INDEX IF EXISTS idx_sessions_team;
DROP INDEX IF EXISTS idx_repository_catalog_team;
DROP INDEX IF EXISTS idx_repos_team;
DROP INDEX IF EXISTS idx_workspaces_team;

-- team_id sub-scope columns (SQLite 3.35+ supports DROP COLUMN).
ALTER TABLE hosted_executor_assignments  DROP COLUMN team_id;
ALTER TABLE executor_gateways            DROP COLUMN team_id;
ALTER TABLE delegated_agent_workspace_templates DROP COLUMN team_id;
ALTER TABLE delegated_agents             DROP COLUMN team_id;
ALTER TABLE scheduled_tasks_wakeup_signals DROP COLUMN team_id;
ALTER TABLE scheduled_task_run_extras    DROP COLUMN team_id;
ALTER TABLE scheduled_task_runs          DROP COLUMN team_id;
ALTER TABLE scheduled_tasks              DROP COLUMN team_id;
ALTER TABLE session_suggestions          DROP COLUMN team_id;
ALTER TABLE feedback_requests            DROP COLUMN team_id;
ALTER TABLE fs_snapshots                 DROP COLUMN team_id;
ALTER TABLE events                       DROP COLUMN team_id;
ALTER TABLE task_launch_params           DROP COLUMN team_id;
ALTER TABLE starting_points              DROP COLUMN team_id;
ALTER TABLE drafts                       DROP COLUMN team_id;
ALTER TABLE tasks                        DROP COLUMN team_id;
ALTER TABLE sessions                     DROP COLUMN team_id;
ALTER TABLE repository_catalog           DROP COLUMN team_id;
ALTER TABLE repos                        DROP COLUMN team_id;
ALTER TABLE workspaces                   DROP COLUMN team_id;

DROP INDEX IF EXISTS idx_team_members_org_id;
DROP INDEX IF EXISTS idx_team_members_user_id;
DROP INDEX IF EXISTS idx_team_members_team_id;
DROP INDEX IF EXISTS one_live_membership_per_team_user;
DROP TABLE IF EXISTS team_members;

DROP INDEX IF EXISTS idx_teams_status;
DROP INDEX IF EXISTS idx_teams_org;
DROP TABLE IF EXISTS teams;
