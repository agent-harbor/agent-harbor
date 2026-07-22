-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Configuration-System Reform CFG3: the database configuration source
-- (Configuration.md §"Database Configuration Source"). PostgreSQL-flavoured copy
-- of the SQLite migration; see the `migrations/` sibling for the full rationale.
--
-- Differences from the SQLite twin:
--   * `document` and `enforced` are JSONB (native JSON) rather than TEXT, so the
--     hosted plane stores/queries them as first-class JSON.
--   * On the hosted plane this table is tenant-scoped with PostgreSQL Row-Level
--     Security. The RLS ENABLE/FORCE + `ah_tenant_isolation` policy is applied by
--     the platform schema runner (platform/crates/ah-platform-api/src/schema/
--     rls.sql), which iterates its `tenant_tables[]` array and attaches the
--     `org_id = current_org_id()` policy to every listed table that carries an
--     `org_id` column. `config_fragments` is registered in that array, so it
--     inherits the same forced-RLS tenant isolation as the other org-scoped
--     commercial tables. `org_id` is TEXT here (matching the Any-driver string
--     binding used by the other durable ah-local-db tables); the RLS policy casts
--     `org_id::text = current_org_id()`, which is valid for TEXT and UUID alike.
--
-- The Any-driver store binds identically across both backends: the JSONB columns
-- accept the same JSON text the SQLite TEXT columns store.

CREATE TABLE IF NOT EXISTS config_fragments (
    org_id         TEXT NOT NULL,
    scope          TEXT NOT NULL CHECK (scope IN ('org', 'team', 'workspace', 'repo')),
    scope_key      TEXT NOT NULL DEFAULT '',
    fragment_name  TEXT NOT NULL,
    document       JSONB NOT NULL DEFAULT '{}'::jsonb,
    enforced       JSONB NOT NULL DEFAULT '[]'::jsonb,
    version        INTEGER NOT NULL DEFAULT 1,
    updated_by     TEXT,
    updated_at     TEXT NOT NULL,
    PRIMARY KEY (org_id, scope, scope_key, fragment_name)
);

CREATE INDEX IF NOT EXISTS idx_config_fragments_layer
    ON config_fragments(org_id, scope, scope_key);
