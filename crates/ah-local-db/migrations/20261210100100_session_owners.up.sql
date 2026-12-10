-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Which hub replica owns each session (specs/Durable-Execution-State-and-HA.md
-- § 10, FHA-AREQ1; milestone FHA-M8 of
-- milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org, gap G1).
--
-- With two replicas on one database, a replica's startup reconciliation may
-- touch only the sessions it owns, plus those it adopts because their owner's
-- node lease (`server_nodes.heartbeat_at`, database time) has expired. A row is
-- written by the replica that inserts the session, in the same transaction,
-- and changes owner only through an adoption fenced on the previous owner
-- (`ah_local_db::SessionOwnerStore`). A single-node server writes no rows: it
-- owns every session.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE session_owners (
    session_id TEXT PRIMARY KEY,
    owner_node TEXT NOT NULL,
    claimed_at TEXT NOT NULL
);

CREATE INDEX session_owners_owner_node ON session_owners (owner_node);
