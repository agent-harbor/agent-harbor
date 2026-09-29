-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- `executor_gateways` becomes the pure control-plane relation
-- Durable-Execution-State-and-HA.md §4 specifies: connection ownership keyed
-- by `executor_id`. This mirrors the PostgreSQL migration of the same
-- version, which drops the two denormalized tenant hints (`org_id`, the
-- organization of the bound SVID, now derived from `issued_svids.tenant` of
-- the row's `svid_serial`; and `team_id`, which nothing ever wrote).
--
-- SQLite (3.35+) drops a column only once no index names it.

DROP INDEX IF EXISTS idx_executor_gateways_tenant;

ALTER TABLE executor_gateways DROP COLUMN org_id;

ALTER TABLE executor_gateways DROP COLUMN team_id;
