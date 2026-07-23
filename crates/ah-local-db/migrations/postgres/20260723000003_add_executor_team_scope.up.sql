-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Org/Team separation OT5 (PostgreSQL twin). See the SQLite sibling in
-- `migrations/` for the full rationale. `team_id` on the enrollment record is a
-- nullable app-layer sub-scope (NULL ⇒ org-enrolled = available to every team);
-- `executor_team_authorizations` lets a team-enrolled executor serve several
-- teams. Org stays the RLS isolation boundary (denormalized `org_id`).
--
-- Type mapping vs the SQLite source (matching the OT1 twin): `orgs.id` is UUID,
-- so `org_id` FKs are UUID; `teams.id` is TEXT; timestamps are TEXT (ISO-8601).

ALTER TABLE issued_svids ADD COLUMN IF NOT EXISTS team_id TEXT;

CREATE INDEX IF NOT EXISTS idx_issued_svids_team ON issued_svids(tenant, team_id);

CREATE TABLE IF NOT EXISTS executor_team_authorizations (
    id          TEXT PRIMARY KEY,
    executor_id TEXT NOT NULL,
    org_id      UUID NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,  -- denormalized RLS key
    team_id     TEXT NOT NULL REFERENCES teams(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    UNIQUE (executor_id, org_id, team_id)
);
CREATE INDEX IF NOT EXISTS idx_executor_team_auth_org_team
    ON executor_team_authorizations(org_id, team_id);
CREATE INDEX IF NOT EXISTS idx_executor_team_auth_executor
    ON executor_team_authorizations(executor_id);
