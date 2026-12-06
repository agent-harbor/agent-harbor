-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Which executor each executor-resident session runs on
-- (specs/Durable-Execution-State-and-HA.md § 4, "Route rows name a session's
-- executor"; milestone FHA-M9 of
-- milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org, gap G2).
--
-- The replica that terminates an executor's connection routes its sessions in
-- memory; this row records the route so another replica can reach the
-- executor. It names only the executor: the executor's own live
-- executor_gateways row decides which replica holds it. Upserted by session
-- whenever the session is routed (a reconnected executor's routes overwrite
-- rows a dead replica left), deleted when the route is dropped, the session
-- ends or the reconciler reaps its lease. org_id is the route's tenant
-- binding, absent for a route registered without one (a single-user hub).
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE executor_session_routes (
    session_id TEXT PRIMARY KEY,
    org_id TEXT,
    executor_id TEXT NOT NULL,
    executor_session_id TEXT NOT NULL,
    routed_at TEXT NOT NULL
);

CREATE INDEX executor_session_routes_executor ON executor_session_routes (executor_id);
