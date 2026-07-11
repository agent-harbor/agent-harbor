-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Task-Resource-Management M17: persisted per-command consent records for
-- untrusted `[branch]` lifecycle hooks. PostgreSQL-flavoured copy of the SQLite
-- migration; see the `migrations/` sibling and Configuration.md.

CREATE TABLE IF NOT EXISTS hook_consents (
    id                 TEXT NOT NULL PRIMARY KEY,
    hook_key           TEXT NOT NULL,
    command_hash       TEXT NOT NULL,
    introducing_scope  TEXT NOT NULL,
    consented_at       TEXT NOT NULL,
    UNIQUE (hook_key, command_hash, introducing_scope)
);

CREATE INDEX IF NOT EXISTS idx_hook_consents_lookup
    ON hook_consents(hook_key, command_hash, introducing_scope);
