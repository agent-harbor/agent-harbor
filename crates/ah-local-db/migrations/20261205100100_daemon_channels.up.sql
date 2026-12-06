-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Which hub replica holds each daemon's reverse stream
-- (specs/Durable-Execution-State-and-HA.md § 4, "Requests for a connection
-- another hub replica holds"; milestone FHA-M9 of
-- milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org, gap G2).
--
-- One row per (org_id, device_id): the replica whose stream is newest. It is
-- written when a stream opens (replacing an older stream's row), renewed at the
-- node lease's cadence while the stream stays open, and deleted when the stream
-- closes if the row is still that stream's (owner_node, generation). A row
-- whose lease_deadline has passed in database time names no connection. A
-- replica that is asked for a daemon it does not hold reads the row to find the
-- one that does.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE daemon_channels (
    org_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    owner_node TEXT NOT NULL,
    generation INTEGER NOT NULL,
    lease_deadline TEXT NOT NULL,
    PRIMARY KEY (org_id, device_id)
);

CREATE INDEX daemon_channels_owner ON daemon_channels (owner_node);
