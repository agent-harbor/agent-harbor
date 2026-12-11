-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Effects a hub takes at most once, whichever replica gets to them first
-- (specs/Durable-Execution-State-and-HA.md § 10, FHA-AREQ8; milestone FHA-M8 of
-- milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org, gap G5).
--
-- One row per (kind, key): the replica whose insert created the row takes the
-- effect; any later attempt, on any replica, finds the row and skips it. The
-- first kind is `campaign-span`, keyed by the campaign's root session id: the
-- `ah.campaign` span is emitted once even when one replica stops the root and
-- another observes its end. Before this table that guard was a set in each
-- process's memory, which two replicas do not share.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE effect_claims (
    kind TEXT NOT NULL,
    claim_key TEXT NOT NULL,
    claimed_at TEXT NOT NULL,
    PRIMARY KEY (kind, claim_key)
);
