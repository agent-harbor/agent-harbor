-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback OT5 follow-up: restore `instance_leases.team_id` to NOT NULL.
-- Destructive / development-only. Any org-level (NULL team_id) lease is back-
-- filled with its `org_id` (the pre-change placeholder) so the NOT NULL rebuild
-- cannot fail on existing NULL rows.

CREATE TABLE instance_leases_old (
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
    team_id             TEXT NOT NULL,
    shard_id            TEXT,
    cost_estimate_usd_per_hr REAL,
    last_seen_at        TEXT,
    attributes          TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

INSERT INTO instance_leases_old
    (lease_id, org_id, session_id, session_group_id, orchestrator, lease_kind,
     state, desired, cloud_resource_uri, vm_id, executor_id, region, team_id,
     shard_id, cost_estimate_usd_per_hr, last_seen_at, attributes,
     created_at, updated_at)
SELECT
    lease_id, org_id, session_id, session_group_id, orchestrator, lease_kind,
    state, desired, cloud_resource_uri, vm_id, executor_id, region,
    COALESCE(team_id, org_id), shard_id, cost_estimate_usd_per_hr,
    last_seen_at, attributes, created_at, updated_at
FROM instance_leases;

DROP TABLE instance_leases;
ALTER TABLE instance_leases_old RENAME TO instance_leases;

CREATE INDEX IF NOT EXISTS idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX IF NOT EXISTS idx_leases_team ON instance_leases(team_id);
CREATE INDEX IF NOT EXISTS idx_leases_shard ON instance_leases(shard_id);
CREATE INDEX IF NOT EXISTS idx_leases_session ON instance_leases(session_id);
