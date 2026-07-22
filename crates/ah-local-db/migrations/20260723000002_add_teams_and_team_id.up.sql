-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Org/Team separation OT1: the `teams` + `team_members` entities and the
-- nullable `team_id` sub-scope on the team-owned tables.
-- See specs/Public/Organizations-and-Teams.md (§Entity Model, §Implementation
-- Scope → Database schema and migrations) and Org-Team.milestones.org (OT1).
--
-- Model (from the design spec):
--   * The ORGANIZATION (`orgs`, carried in code by the unchanged `TenantContext`
--     isolation primitive) stays the hard Row-Level-Security isolation boundary.
--   * A TEAM is a first-class intra-org owner of workspaces/dashboards/sessions.
--     It belongs to EXACTLY ONE org and cannot be re-parented (the `org_id` FK +
--     the org-scoped `UNIQUE (org_id, slug)` identity pin it to its org).
--   * `team_id` is a NULLABLE application-layer SUB-SCOPE on team-owned tables
--     (NULL ⇒ org-level, visible to org operators). It is NEVER an isolation
--     key: team filtering is `WHERE team_id = …` in application queries only;
--     there is no `team_id` RLS predicate and no `current_team_id()` GUC.
--
-- No data migration: there are no deployments, so the schema is authored in its
-- target shape — no default-team backfill and no reconciliation. `team_members`
-- is modeled on the platform `org_members` table (id, org_id, user_id, role,
-- status, partial-unique on the live membership row).
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!`; the
-- PostgreSQL-flavoured twin lives in `migrations/postgres/`. The authoritative
-- hosted definition of `teams`/`team_members` also lives in the platform schema
-- (platform/crates/ah-platform-api/src/schema/{sqlite,postgres}.sql) alongside
-- `org_members`, and both tables are registered in that schema's RLS
-- `tenant_tables[]` array (rls.sql) so they inherit the org_id isolation policy
-- via their denormalized `org_id`.

PRAGMA foreign_keys = ON;

-- =============================================================================
-- teams — a first-class sub-unit of an org. Belongs to exactly one org.
-- =============================================================================
CREATE TABLE IF NOT EXISTS teams (
    id          TEXT PRIMARY KEY,                       -- UUID
    -- Owning org. FK + no re-parenting: a team is bound to its org for life.
    org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,                          -- Display name
    slug        TEXT NOT NULL,                          -- URL-safe id, unique per org
    status      TEXT NOT NULL DEFAULT 'active',         -- active | suspended | deleted
    settings    TEXT,                                   -- Team-specific settings (JSON)
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- Org-scoped identity: a slug is unique within an org, and the org half of
    -- the key makes it structurally impossible to re-home a slug to another org.
    UNIQUE (org_id, slug)
);
CREATE INDEX IF NOT EXISTS idx_teams_org ON teams(org_id);
CREATE INDEX IF NOT EXISTS idx_teams_status ON teams(org_id, status);

-- =============================================================================
-- team_members — a global user's membership in a team, with a team role.
-- Modeled on `org_members`. DISTINCT from the crypto-only `vault_team_members`
-- (a published-public-key directory whose `team_id` is a free-form logical id).
-- The denormalized `org_id` lets this table inherit the org RLS policy and lets
-- membership be filtered per-org without a join.
-- =============================================================================
CREATE TABLE IF NOT EXISTS team_members (
    id          TEXT PRIMARY KEY,                       -- UUID
    team_id     TEXT NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    -- Denormalized owning org (== teams.org_id). Carries the RLS isolation key.
    org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role        TEXT NOT NULL DEFAULT 'member',         -- team_admin | member | viewer
    status      TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'removed')),
    invited_by  TEXT REFERENCES users(id),
    joined_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- At most one LIVE membership per (team, user); removed rows are retained as
-- history so a re-add does not collide (mirrors org_members' partial-unique).
CREATE UNIQUE INDEX IF NOT EXISTS one_live_membership_per_team_user
    ON team_members (team_id, user_id) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS idx_team_members_team_id ON team_members(team_id);
CREATE INDEX IF NOT EXISTS idx_team_members_user_id ON team_members(user_id);
CREATE INDEX IF NOT EXISTS idx_team_members_org_id ON team_members(org_id);

-- =============================================================================
-- Nullable `team_id` sub-scope on the team-owned tables (NULL ⇒ org-level).
-- Added as a plain nullable column (no FK): SQLite cannot add a REFERENCES
-- clause to a NOT-NULL/enforced column via ALTER, and team_id is an app-layer
-- sub-scope, not a DB-enforced boundary. `teams(id)` is the logical referent.
-- Org/billing/isolation tables (orgs, subscriptions, invoices, audit_events,
-- vault_*, share_grants, org_cell_*, commands, config_*) deliberately get NO
-- team_id.
-- =============================================================================

-- Core team-owned resources -------------------------------------------------
ALTER TABLE workspaces          ADD COLUMN team_id TEXT;
ALTER TABLE repos               ADD COLUMN team_id TEXT;
ALTER TABLE repository_catalog  ADD COLUMN team_id TEXT;
ALTER TABLE sessions            ADD COLUMN team_id TEXT;
ALTER TABLE tasks               ADD COLUMN team_id TEXT;
ALTER TABLE drafts              ADD COLUMN team_id TEXT;
ALTER TABLE starting_points     ADD COLUMN team_id TEXT;

-- Session/task satellite tables ---------------------------------------------
ALTER TABLE task_launch_params  ADD COLUMN team_id TEXT;
ALTER TABLE events              ADD COLUMN team_id TEXT;
ALTER TABLE fs_snapshots        ADD COLUMN team_id TEXT;
ALTER TABLE feedback_requests   ADD COLUMN team_id TEXT;
ALTER TABLE session_suggestions ADD COLUMN team_id TEXT;

-- Scheduling tables ---------------------------------------------------------
ALTER TABLE scheduled_tasks                ADD COLUMN team_id TEXT;
ALTER TABLE scheduled_task_runs            ADD COLUMN team_id TEXT;
ALTER TABLE scheduled_task_run_extras      ADD COLUMN team_id TEXT;
ALTER TABLE scheduled_tasks_wakeup_signals ADD COLUMN team_id TEXT;

-- Delegated-agent ownership tables ------------------------------------------
ALTER TABLE delegated_agents                     ADD COLUMN team_id TEXT;
ALTER TABLE delegated_agent_workspace_templates  ADD COLUMN team_id TEXT;

-- Executor tables (org-scoped placement/assignment) -------------------------
ALTER TABLE executor_gateways            ADD COLUMN team_id TEXT;
ALTER TABLE hosted_executor_assignments  ADD COLUMN team_id TEXT;

-- Composite (org_id, team_id) indexes on the primary resource tables to back
-- the OT4 `AND (team_id = ? OR team_id IS NULL)` active-team list filter.
CREATE INDEX IF NOT EXISTS idx_workspaces_team          ON workspaces(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_repos_team               ON repos(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_repository_catalog_team  ON repository_catalog(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_sessions_team            ON sessions(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_tasks_team               ON tasks(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_drafts_team              ON drafts(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_starting_points_team     ON starting_points(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_team     ON scheduled_tasks(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_delegated_agents_team    ON delegated_agents(org_id, team_id);
