-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The recorded state of each workspace's spend circuit breaker
-- (specs/Spend-Circuit-Breakers.md § "Workspace-Template Circuit Breaker";
-- milestone M6 of milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org).
--
-- A workspace configured by a Workspace Template has a breaker over two UTC
-- calendar windows, `daily` and `monthly`, measured from the spend ledger
-- (`spend_window_rollups`) whenever the server weighs work for the workspace.
-- One row per window instance (a window epoch, keyed by `window_start_ms`,
-- as in `spend_window_rollups`) holds the state of its last transition:
-- `unlimited` (no ceiling), `armed` or `tripped`, with the ceiling in force
-- (NULL when unlimited), the spend measured and when the transition was
-- recorded. Only a transition writes
-- (`ah_local_db::WorkspaceBreakerStore::record`), so a trip is recorded once
-- per epoch and the next epoch gets a row of its own.
--
-- `workspace_uid` is the workspace's catalog identity (`ws_<ULID>`).
-- Amounts are microdollars; times are Unix milliseconds.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table that no earlier build reads or writes.
CREATE TABLE workspace_breaker_states (
    org_id                TEXT NOT NULL CHECK (length(org_id) >= 1),
    workspace_uid         TEXT NOT NULL CHECK (length(workspace_uid) >= 1),
    window_kind           TEXT NOT NULL CHECK (window_kind IN ('daily', 'monthly')),
    window_start_ms       INTEGER NOT NULL,
    state                 TEXT NOT NULL CHECK (state IN ('unlimited', 'armed', 'tripped')),
    ceiling_microdollars  INTEGER
        CHECK (ceiling_microdollars IS NULL OR ceiling_microdollars >= 0),
    spent_microdollars    INTEGER NOT NULL CHECK (spent_microdollars >= 0),
    transitioned_at_ms    INTEGER NOT NULL,
    PRIMARY KEY (org_id, workspace_uid, window_kind, window_start_ms)
);
