-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Task-Resource-Management M8: the per-session execution epoch (fencing token).
-- See specs/Public/Task-Resource-Management.md §8.2 (fence before replace) and
-- the M8 section of specs/Public/Task-Resource-Management.milestones.org.
--
-- The session execution epoch is the AGENT-LEVEL analogue of the shard epoch in
-- Durable-Execution-State-and-HA.md §4 (which is realized by the
-- `executor_accepted_epochs` table). Restarting a session begins by BUMPING this
-- epoch; every authoritative side effect an agent performs through AH (result /
-- commit publish, branch snapshot, canonical git push, durable session outputs)
-- flows through an AH-mediated sink that rejects any effect carrying an epoch
-- BELOW the highest accepted for that session. The old instance, even if alive,
-- becomes a no-op at every sink.
--
-- This table gives the fence its DURABILITY across a server process restart —
-- an in-memory "highest epoch bumped" would not fence a stale agent whose
-- buffered output lands after the server that bumped restarts. It is the exact
-- structural twin of `executor_accepted_epochs`, keyed by `session_id` instead
-- of `(cell_id, shard_id)`, NEVER a single global value.
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS session_execution_epochs (
    -- The session whose execution epoch this row fences. The fencing key is the
    -- session id ALONE — an epoch is meaningful only within the same session,
    -- never globally and never keyed by team.
    session_id     TEXT NOT NULL PRIMARY KEY,
    -- Highest execution epoch ever granted for the session. A restart bumps it;
    -- the sink rejects any authoritative effect carrying an epoch below it.
    accepted_epoch INTEGER NOT NULL,
    -- RFC-3339 UTC timestamp of the most recent bump (DB-evaluated).
    updated_at     TEXT NOT NULL
);
