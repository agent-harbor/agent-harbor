-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Configuration-System Reform CFG3: the database configuration source
-- (Configuration.md §"Database Configuration Source"). A database configuration
-- layer does not store one monolithic document — it stores NAMED FRAGMENTS, and
-- each subsystem owns its fragment (the org-chart editor owns the `org` fragment
-- at the org/team layer, a future billing editor owns `billing`, and so on). A
-- projection reads and writes only its own fragment instead of round-tripping
-- the whole configuration.
--
-- Fragments are keyed by `(org_id, scope, scope_key, fragment_name)`:
--   * scope      ∈ 'org' | 'team' | 'workspace' | 'repo' — the database layer.
--   * scope_key  selects the entity within the scope (team_id, workspace_id, or
--                repository key). Empty string for the 'org' scope (which has no
--                sub-entity) so the identity is always a total key.
--   * fragment_name is the owning subsystem's fragment (e.g. 'org', 'billing').
--
-- The `document` is the fragment's configuration as JSON (TEXT on SQLite, JSONB
-- on Postgres) so it merges with the existing JSON-value merge engine with no
-- new merge logic. `enforced` is the fragment's non-overridable pins (a JSON
-- array of dotted key paths). `version`/`updated_by`/`updated_at` are
-- optimistic-concurrency + audit metadata.
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy (JSONB + RLS) is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS config_fragments (
    -- Owning tenant/organization. On the hosted plane this column keys the
    -- Postgres Row-Level Security policy; locally it is the default tenant zero.
    org_id         TEXT NOT NULL,
    -- The database configuration layer this fragment belongs to.
    scope          TEXT NOT NULL CHECK (scope IN ('org', 'team', 'workspace', 'repo')),
    -- The entity within the scope (team/workspace/repository key). Empty string
    -- for the 'org' scope, which has no sub-entity, so the identity is total.
    scope_key      TEXT NOT NULL DEFAULT '',
    -- The owning subsystem's fragment name.
    fragment_name  TEXT NOT NULL,
    -- The fragment's configuration document as JSON.
    document       TEXT NOT NULL DEFAULT '{}',
    -- The fragment's non-overridable pins: a JSON array of dotted key paths.
    enforced       TEXT NOT NULL DEFAULT '[]',
    -- Optimistic-concurrency version, bumped on every upsert.
    version        INTEGER NOT NULL DEFAULT 1,
    -- Audit: the principal (user id) that last wrote this fragment.
    updated_by     TEXT,
    -- Audit: RFC-3339 UTC timestamp of the last write.
    updated_at     TEXT NOT NULL,
    -- One fragment per (tenant, scope, scope entity, fragment name).
    PRIMARY KEY (org_id, scope, scope_key, fragment_name)
);

-- Assembling a layer reads every fragment for one (org, scope, scope_key), so
-- index that prefix for the disjoint-union assembly path.
CREATE INDEX IF NOT EXISTS idx_config_fragments_layer
    ON config_fragments(org_id, scope, scope_key);
