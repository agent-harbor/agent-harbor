-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Org/Team separation OT5: org- and team-enrolled executors.
-- See specs/Public/Organizations-and-Teams.md (§Implementation Scope →
-- Executors) and Org-Team.milestones.org (OT5).
--
-- Two enrollment subsystems carry an executor's team scope:
--   * BYO / self-hosted — `issued_svids` (this file adds a nullable `team_id`).
--   * Managed — `managed_executors` (platform schema; the team_id column is
--     added there in platform/crates/ah-platform-api/src/schema/{sqlite,postgres}.sql).
--
-- Model (from the design spec):
--   * `team_id` on the enrollment record is a NULLABLE app-layer sub-scope.
--     NULL ⇒ ORG-ENROLLED: the executor is part of the org-wide shared pool and
--     is available to EVERY team in the org. A non-NULL `team_id` ⇒ the executor
--     is enrolled for that one team.
--   * `executor_team_authorizations (executor_id, org_id, team_id)` additionally
--     lets a team-enrolled executor serve SEVERAL teams: a row grants the
--     executor to one more team within its org. The denormalized `org_id` pins
--     the grant to the executor's org (org stays the RLS isolation boundary) and
--     lets the hosted twin inherit the same forced-RLS org policy.
--
-- Selection predicate (capability matcher + hosted gateway): an executor serves
-- the active team T iff org matches AND (enrollment team_id IS NULL  [org-enrolled]
-- OR enrollment team_id = T  [team-enrolled for T]  OR a row
-- executor_team_authorizations(executor_id, org, T) exists [authorized-for-T]).

PRAGMA foreign_keys = ON;

-- Nullable team scope on the BYO enrollment record. NULL ⇒ org-enrolled.
ALTER TABLE issued_svids ADD COLUMN team_id TEXT;

CREATE INDEX IF NOT EXISTS idx_issued_svids_team ON issued_svids(tenant, team_id);

-- =============================================================================
-- executor_team_authorizations — a team-enrolled executor may serve several
-- teams. One row = "this executor is authorized to serve this team within this
-- org". Modeled on OT1's team_members join table: carries a denormalized
-- `org_id` (the RLS isolation key on the hosted twin) so a team-enrolled
-- executor can be granted to additional teams without re-enrolling.
-- =============================================================================
CREATE TABLE IF NOT EXISTS executor_team_authorizations (
    id          TEXT PRIMARY KEY,                       -- UUID
    executor_id TEXT NOT NULL,                          -- logical executor id (issued_svids.vm_id / managed_executors.id)
    -- Owning org. Denormalized RLS isolation key (mirrors team_members.org_id).
    org_id      TEXT NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    -- The team this executor is additionally authorized to serve.
    team_id     TEXT NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- At most one authorization row per (executor, org, team).
    UNIQUE (executor_id, org_id, team_id)
);
CREATE INDEX IF NOT EXISTS idx_executor_team_auth_org_team
    ON executor_team_authorizations(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_executor_team_auth_executor
    ON executor_team_authorizations(executor_id);
