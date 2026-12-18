-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Database leases with fencing terms for the jobs one replica of a hub runs
-- at a time (specs/Durable-Execution-State-and-HA.md § 10, FHA-AREQ8;
-- milestone FHA-M8 of milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org,
-- gap G5), and Durable-HA M17's per-cloud-account inventory ownership.
--
-- `singleton_leases`: one row per (deployment, job). A replica runs the job
-- only while it holds the row: claimed when unowned or expired in database
-- time, with `term` bumped on every claim; renewed and released fenced on
-- (owner_node, term). Every external effect of the job carries the term.
--
-- `inventory_leases`: one row per (provider, account, region, deployment):
-- the holder is the only process that lists that account's cloud resources,
-- and a peer reclaims the row when the holder's lease expires. `epoch` is its
-- fencing term; `rate_budget_per_min` is the account's shared list budget.
--
-- `prewarm_claims`: one row per warm key (a scheduled task's fire). The
-- pre-warmer inserts it before asking the cloud for warm capacity and warms
-- only when its insert created the row, so two pre-warmers (a lease handover
-- overlap) never warm one fire twice. A failed warm deletes its row so a
-- later tick retries.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- new tables no earlier build reads.
CREATE TABLE singleton_leases (
    deployment_id TEXT NOT NULL,
    job TEXT NOT NULL,
    owner_node TEXT,
    term INTEGER NOT NULL DEFAULT 0,
    lease_deadline TEXT,
    PRIMARY KEY (deployment_id, job)
);

CREATE TABLE inventory_leases (
    provider TEXT NOT NULL,
    account TEXT NOT NULL,
    region TEXT NOT NULL,
    deployment_id TEXT NOT NULL,
    owner_node TEXT,
    epoch INTEGER NOT NULL DEFAULT 0,
    lease_deadline TEXT,
    rate_budget_per_min INTEGER NOT NULL DEFAULT 60,
    PRIMARY KEY (provider, account, region, deployment_id)
);

CREATE TABLE prewarm_claims (
    warm_key TEXT PRIMARY KEY,
    org_id TEXT NOT NULL,
    claimed_at TEXT NOT NULL
);
