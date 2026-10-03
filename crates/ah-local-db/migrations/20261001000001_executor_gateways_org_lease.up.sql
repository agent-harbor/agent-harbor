-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The executor-gateway ownership lease is keyed by organization too. This
-- mirrors the PostgreSQL migration of the same version, which explains why:
-- an executor id is not unique across organizations, so each organization's
-- executor under one id has to hold its own lease and epoch.
--
-- SQLite cannot change a primary key in place, so the table is rebuilt, in
-- the migration runner's transaction, with the column order of the
-- PostgreSQL relation (`org_id` last). It is rebuilt empty. A workstation
-- database is migrated when it is opened, before its access point accepts a
-- connection, so no row it holds is a live lease; and a local lease is keyed
-- by the local fleet's tenant, which no row recorded (the local issuance
-- store's tenant is not that label), so no row could be keyed correctly. The
-- next claim for each executor creates its row.

CREATE TABLE executor_gateways_org_lease (
    -- Cell id rides on every fencing tuple (M9 topology needs no API change).
    cell_id        TEXT NOT NULL,
    -- The executor whose QUIC connection this gateway owns. Independent of
    -- the team(s) the executor serves.
    executor_id    TEXT NOT NULL,
    -- Owner replica/gateway node (NULL = claimable).
    owner_node     TEXT,
    -- Monotonic ownership epoch of this lease, bumped on each (re)claim.
    epoch          INTEGER NOT NULL DEFAULT 0,
    -- DB-time lease deadline (TEXT ISO-8601). Compared in DB time, never on a
    -- host clock. A peer treats the row as claimable when this is in the past.
    lease_deadline TEXT,
    -- Exact issued-SVID serial on the current connection.
    svid_serial    TEXT,
    -- The organization the connection's validated SVID authorizes (locally,
    -- the fleet's tenant). Part of the lease key.
    org_id         TEXT NOT NULL,
    PRIMARY KEY (cell_id, executor_id, org_id),
    FOREIGN KEY (owner_node) REFERENCES server_nodes(node_id)
);

DROP TABLE executor_gateways;

ALTER TABLE executor_gateways_org_lease RENAME TO executor_gateways;

CREATE INDEX idx_executor_gateways_owner ON executor_gateways(owner_node);
