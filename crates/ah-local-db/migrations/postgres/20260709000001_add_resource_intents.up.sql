-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Task-Resource-Management M1: the local resource-intent ledger (R1/R2
-- write-ahead). PostgreSQL-flavoured copy of the SQLite migration; see the
-- `migrations/` sibling and specs/Public/Task-Resource-Management.md §1/§2.

CREATE TABLE IF NOT EXISTS resource_branches (
    id          TEXT NOT NULL PRIMARY KEY,
    created_at  TEXT NOT NULL,
    last_seen   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS resource_intents (
    id                 TEXT NOT NULL PRIMARY KEY,
    branch_id          TEXT NOT NULL,
    provider           TEXT NOT NULL,
    resource_kind      TEXT NOT NULL,
    planned_name       TEXT NOT NULL,
    idempotency_token  TEXT NOT NULL,
    state              TEXT NOT NULL DEFAULT 'creating'
        CHECK (state IN ('creating', 'running', 'terminating', 'terminated', 'failed')),
    resource_identity  TEXT,
    created_at         TEXT NOT NULL,
    last_seen          TEXT NOT NULL,
    UNIQUE (idempotency_token),
    FOREIGN KEY (branch_id) REFERENCES resource_branches(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_resource_intents_branch
    ON resource_intents(branch_id);
CREATE INDEX IF NOT EXISTS idx_resource_intents_state
    ON resource_intents(state);
CREATE INDEX IF NOT EXISTS idx_resource_intents_provider
    ON resource_intents(provider);
