-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Org/Team separation OT5 follow-up: make `instance_leases.team_id` fully
-- NULLABLE so a lease can record the REAL active team (from the request's OT2
-- `TeamContext`) or NULL for an org-level handoff — instead of overloading the
-- column with the org id as an "org-level" placeholder.
--
-- Model (matches every other team-owned table, OT1): `team_id` is a NULLABLE
-- app-layer sub-scope. NULL ⇒ org-level / unattributed. A non-NULL value ⇒ the
-- lease belongs to that one team. `org_id` remains the NOT NULL isolation key;
-- `shard_id` remains the fencing key (§4). team_id is never an isolation/fencing
-- key — only a scoping/attribution dimension.
--
-- SQLite cannot DROP a column's NOT NULL constraint in place, so this rebuilds
-- the table (the standard "12-step ALTER" recreate) preserving every column and
-- row, then recreates the indexes. `instance_leases` has no foreign keys and no
-- table references it by FK (verified against the quarantine/store schema), so
-- the rebuild is safe. A PostgreSQL twin (`migrations/postgres/…`) does the same
-- with a single `ALTER COLUMN … DROP NOT NULL`.

CREATE TABLE instance_leases_new (
    lease_id            TEXT PRIMARY KEY,
    org_id           TEXT NOT NULL,
    session_id          TEXT,
    session_group_id    TEXT,
    orchestrator        TEXT NOT NULL,
    lease_kind          TEXT NOT NULL,
    state               TEXT NOT NULL,
    desired             TEXT NOT NULL,
    cloud_resource_uri  TEXT,
    vm_id               TEXT,
    executor_id         TEXT,
    region              TEXT,
    -- OT5 follow-up: NULLABLE (NULL ⇒ org-level). Was NOT NULL.
    team_id             TEXT,
    shard_id            TEXT,
    cost_estimate_usd_per_hr REAL,
    last_seen_at        TEXT,
    attributes          TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

INSERT INTO instance_leases_new
    (lease_id, org_id, session_id, session_group_id, orchestrator, lease_kind,
     state, desired, cloud_resource_uri, vm_id, executor_id, region, team_id,
     shard_id, cost_estimate_usd_per_hr, last_seen_at, attributes,
     created_at, updated_at)
SELECT
    lease_id, org_id, session_id, session_group_id, orchestrator, lease_kind,
    state, desired, cloud_resource_uri, vm_id, executor_id, region, team_id,
    shard_id, cost_estimate_usd_per_hr, last_seen_at, attributes,
    created_at, updated_at
FROM instance_leases;

DROP TABLE instance_leases;
ALTER TABLE instance_leases_new RENAME TO instance_leases;

CREATE INDEX IF NOT EXISTS idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX IF NOT EXISTS idx_leases_team ON instance_leases(team_id);
CREATE INDEX IF NOT EXISTS idx_leases_shard ON instance_leases(shard_id);
CREATE INDEX IF NOT EXISTS idx_leases_session ON instance_leases(session_id);
