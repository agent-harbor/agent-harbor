-- Additive product-column compatibility required by the current hosted binary
-- while the exact pre-rename migration manifest must remain restartable.
--
-- The current migrations also create teams, team_members, and
-- executor_team_authorizations. Those relations are platform-owned during the
-- hosted rollout and are deliberately excluded here; platform preparation runs
-- immediately after this product transaction. The nullable team_id columns are
-- product-owned application sub-scopes and do not require those relations to
-- exist because they intentionally carry no foreign keys.

ALTER TABLE workspaces                   ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE repos                        ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE sessions                     ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE tasks                        ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE drafts                       ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE starting_points              ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE task_launch_params           ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE events                       ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE fs_snapshots                 ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE feedback_requests            ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE session_suggestions          ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE executor_gateways            ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE hosted_executor_assignments  ADD COLUMN IF NOT EXISTS team_id TEXT;

CREATE INDEX IF NOT EXISTS idx_workspaces_team
    ON workspaces(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_repos_team
    ON repos(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_sessions_team
    ON sessions(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_tasks_team
    ON tasks(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_drafts_team
    ON drafts(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_starting_points_team
    ON starting_points(org_id, team_id);

ALTER TABLE issued_svids ADD COLUMN IF NOT EXISTS team_id TEXT;
CREATE INDEX IF NOT EXISTS idx_issued_svids_team
    ON issued_svids(tenant, team_id);

ALTER TABLE instance_leases ALTER COLUMN team_id DROP NOT NULL;
