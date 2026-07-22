-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Org/Team separation OT1 (PostgreSQL twin). See the SQLite sibling in
-- `migrations/` for the full rationale. The `orgs` entity is the RLS isolation
-- boundary; a team belongs to exactly one org (no re-parenting); `team_id` is a
-- nullable application-layer sub-scope, never an isolation key.
--
-- Type mapping vs the SQLite source (chosen so the sqlx `Any`-driver binds
-- values identically on both backends, matching the platform_schema/
-- vault_team_members precedent):
--   * `orgs.id` is UUID in this set, so `org_id` FKs are UUID (mirrors repos/
--     workspaces in the multi-tenant migration and org_members in the platform
--     schema). Surrogate/user ids stay TEXT (UUID strings).
--   * Timestamps are TEXT (ISO-8601) — the stores bind `db_now()` as a string.
--
-- NOTE: the Postgres twin is a strict subset of the product tables — only the
-- tables that already exist in this `migrations/postgres/` set gain `team_id`
-- here (SQLite-only tables get it in the SQLite migration alone).

CREATE TABLE IF NOT EXISTS teams (
    id          TEXT PRIMARY KEY,
    org_id      UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    slug        TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'active',
    settings    JSONB,
    created_at  TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    updated_at  TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    UNIQUE (org_id, slug)
);
CREATE INDEX IF NOT EXISTS idx_teams_org ON teams(org_id);
CREATE INDEX IF NOT EXISTS idx_teams_status ON teams(org_id, status);

CREATE TABLE IF NOT EXISTS team_members (
    id          TEXT PRIMARY KEY,
    team_id     TEXT NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    org_id      UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,  -- denormalized RLS key
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role        TEXT NOT NULL DEFAULT 'member',        -- team_admin | member | viewer
    status      TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'removed')),
    invited_by  TEXT REFERENCES users(id),
    joined_at   TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z'
);

CREATE UNIQUE INDEX IF NOT EXISTS one_live_membership_per_team_user
    ON team_members (team_id, user_id) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS idx_team_members_team_id ON team_members(team_id);
CREATE INDEX IF NOT EXISTS idx_team_members_user_id ON team_members(user_id);
CREATE INDEX IF NOT EXISTS idx_team_members_org_id ON team_members(org_id);

-- Nullable team_id sub-scope on the team-owned tables present in this Postgres
-- set (NULL ⇒ org-level). Plain nullable column (app-layer sub-scope).
ALTER TABLE workspaces          ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE repos               ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE sessions            ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE tasks               ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE drafts              ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE starting_points     ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE task_launch_params  ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE events              ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE fs_snapshots        ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE feedback_requests   ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE session_suggestions ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE executor_gateways            ADD COLUMN IF NOT EXISTS team_id TEXT;
ALTER TABLE hosted_executor_assignments  ADD COLUMN IF NOT EXISTS team_id TEXT;

CREATE INDEX IF NOT EXISTS idx_workspaces_team      ON workspaces(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_repos_team           ON repos(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_sessions_team        ON sessions(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_tasks_team           ON tasks(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_drafts_team          ON drafts(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_starting_points_team ON starting_points(org_id, team_id);
