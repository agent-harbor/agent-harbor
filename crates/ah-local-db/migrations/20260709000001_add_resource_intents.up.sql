-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Task-Resource-Management M1: the local resource-intent ledger (R1/R2
-- write-ahead). See specs/Public/Task-Resource-Management.md §1 (model:
-- branch -> session -> resource -> provider) and §2 (R1 persist-intent-before-
-- allocation, R2 record-association + confirm-before-terminal), and the M1
-- section of specs/Public/Task-Resource-Management.milestones.org.
--
-- `resource_branches` is the ownership root: every resource intent is created
-- FOR a branch, and the branch row MUST be committed before its first intent
-- (branch-before-resource). `resource_intents` is the per-resource
-- write-ahead record committed with state='creating' BEFORE any provider
-- create side effect runs (R1), then updated with the resolved identity and
-- state='running' as soon as it is known (R2). A transition to 'terminated'
-- is only written after the provider confirms the resource is gone
-- (confirm-before-terminal).
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS resource_branches (
    -- Stable branch id (the ownership root a user/AH creates with `ah branch`).
    id          TEXT NOT NULL PRIMARY KEY,
    -- RFC-3339 UTC timestamp the branch row was first committed.
    created_at  TEXT NOT NULL,
    -- RFC-3339 UTC timestamp of the most recent reconcile/touch.
    last_seen   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS resource_intents (
    -- Unique intent id (UUID).
    id                 TEXT NOT NULL PRIMARY KEY,
    -- The owning branch (ownership root); FK enforces branch-before-resource.
    branch_id          TEXT NOT NULL,
    -- The provider that owns this resource class: 'agentharborfs-fskit', 'zfs',
    -- 'agentharborfs-fuse', 'devcontainer', 'cloud'.
    provider           TEXT NOT NULL,
    -- The substrate resource kind (e.g. 'clone', 'snapshot', 'mount',
    -- 'attachment', 'devcontainer', 'instance').
    resource_kind      TEXT NOT NULL,
    -- The planned name/path chosen BEFORE creation (R1 corollary) so a crash
    -- leaves a durable trace of exactly what to look for.
    planned_name       TEXT NOT NULL,
    -- The stable per-resource idempotency token; create is idempotent keyed by
    -- this token so a retry after an uncertain outcome never double-allocates.
    idempotency_token  TEXT NOT NULL,
    -- Lifecycle state.
    state              TEXT NOT NULL DEFAULT 'creating'
        CHECK (state IN ('creating', 'running', 'terminating', 'terminated', 'failed')),
    -- The resolved substrate identity, written back once known (R2); NULL until
    -- the create call returns.
    resource_identity  TEXT,
    -- RFC-3339 UTC timestamp the intent row was committed (before allocation).
    created_at         TEXT NOT NULL,
    -- RFC-3339 UTC timestamp of the most recent state update / reconcile touch.
    last_seen          TEXT NOT NULL,
    -- Idempotency: one intent per token.
    UNIQUE (idempotency_token),
    FOREIGN KEY (branch_id) REFERENCES resource_branches(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_resource_intents_branch
    ON resource_intents(branch_id);
CREATE INDEX IF NOT EXISTS idx_resource_intents_state
    ON resource_intents(state);
CREATE INDEX IF NOT EXISTS idx_resource_intents_provider
    ON resource_intents(provider);
