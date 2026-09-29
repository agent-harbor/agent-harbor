-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- `executor_gateways` becomes the pure control-plane relation
-- Durable-Execution-State-and-HA.md §4 specifies: connection ownership keyed
-- by `executor_id` (axis 2), independent of which organizations or teams the
-- executor serves. The genesis table also carried two denormalized tenant
-- hints the specification does not have:
--
--   * `org_id`, the organization of the SVID bound to the live connection.
--     That binding is already the row's `svid_serial`, and the organization
--     is the authoritative `issued_svids.tenant` of that serial; placement and
--     the executor inventory now derive it from there. No reader needs the
--     copy, and a nullable copy is exactly the tenant hint the hosted
--     forced-RLS rule cannot express.
--   * `team_id`, never written by any code path. The team scope of an
--     executor lives on its enrollment record (`issued_svids.team_id`) and in
--     `executor_team_authorizations` (Organizations-and-Teams.md
--     "Executors").
--
-- The relation is owned by the dedicated executor-gateway database role,
-- which `ah-migrate` converges; the request role holds no privilege on it
-- (see `crates/ah-migrate/src/lib.rs`). Dropping `org_id` also drops the
-- index that named it.

DROP INDEX IF EXISTS idx_executor_gateways_tenant;

ALTER TABLE executor_gateways DROP COLUMN org_id;

ALTER TABLE executor_gateways DROP COLUMN team_id;
