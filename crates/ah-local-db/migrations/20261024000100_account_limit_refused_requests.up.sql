-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Requests a collection refused locally (specs/Account-Limits-Dashboard.md
-- § Collectors, "Rank 3, active: the agents' own usage screens", "No model
-- quota"; milestone AL19 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
--
-- The agent-screen collector runs an agent behind the capture proxy in
-- collection mode, which forwards only that agent's allow-list of
-- non-inference requests and answers every other one locally.
-- `refused_requests` is what the collector's last run had refused: a JSON
-- array of `{"host", "path", "count"}`, the path a template without a query
-- string. Never a body, a header or a query. NULL for a collector that
-- reports none (every other collector).
ALTER TABLE account_limit_collector_state ADD COLUMN refused_requests TEXT;
