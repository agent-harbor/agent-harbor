-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Task-Resource-Management M17: persisted per-command consent records for
-- untrusted `[branch]` lifecycle hooks (Configuration.md §"[branch] Section"
-- security trust-tiering). A hook introduced by repo/repo-user scope is
-- untrusted arbitrary-code-execution; on first encounter the running user must
-- consent. The consent is persisted here keyed by the hook command text
-- (hashed) plus the introducing config scope, so a once-consented hook is not
-- re-prompted, and a CHANGED command text (new hash) re-prompts — fail-closed
-- until re-consented.
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS hook_consents (
    -- Unique consent record id (UUID).
    id                 TEXT NOT NULL PRIMARY KEY,
    -- The lifecycle hook this consent covers: 'branch.pre-create' /
    -- 'branch.post-create'.
    hook_key           TEXT NOT NULL,
    -- SHA-256 (hex) of the consented command text. A changed command text
    -- produces a different hash, so prior consent no longer matches and the
    -- user is re-prompted (fail-closed).
    command_hash       TEXT NOT NULL,
    -- The config scope that introduced the hook (e.g. 'repo', 'repo-user'), as
    -- a stable string tag.
    introducing_scope  TEXT NOT NULL,
    -- RFC-3339 UTC timestamp the consent was granted.
    consented_at       TEXT NOT NULL,
    -- One consent per (hook, command text, introducing scope).
    UNIQUE (hook_key, command_hash, introducing_scope)
);

CREATE INDEX IF NOT EXISTS idx_hook_consents_lookup
    ON hook_consents(hook_key, command_hash, introducing_scope);
