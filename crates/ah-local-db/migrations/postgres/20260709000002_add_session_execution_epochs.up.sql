-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Task-Resource-Management M8: the per-session execution epoch (fencing token).
-- PostgreSQL-flavoured twin of the SQLite migration of the same name. See
-- specs/Public/Task-Resource-Management.md §8.2 and the M8 section of
-- specs/Public/Task-Resource-Management.milestones.org.
--
-- The session execution epoch is the agent-level analogue of the shard epoch
-- (Durable-Execution-State-and-HA.md §4 / `executor_accepted_epochs`), keyed by
-- `session_id` instead of `(cell_id, shard_id)`. It durably fences a stale
-- agent's authoritative outputs across a server process restart.

CREATE TABLE IF NOT EXISTS session_execution_epochs (
    session_id     TEXT NOT NULL PRIMARY KEY,
    accepted_epoch BIGINT NOT NULL,
    updated_at     TEXT NOT NULL
);
