-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Configuration-System Reform CFG7: the database VIRTUAL-FILES store
-- (Configuration.md §"File references and virtual files"). PostgreSQL-flavoured
-- copy of the SQLite migration; see the `migrations/` sibling for the full
-- rationale.
--
-- Differences from the SQLite twin:
--   * On the hosted plane this table is tenant-scoped with PostgreSQL Row-Level
--     Security. The RLS ENABLE/FORCE + `ah_tenant_isolation` policy is applied by
--     the platform schema runner (platform/crates/ah-platform-api/src/schema/
--     rls.sql), which iterates its `tenant_tables[]` array and attaches the
--     `org_id = current_org_id()` policy to every listed table carrying an
--     `org_id` column. `config_files` MUST be registered in that array (a
--     one-line addition alongside `config_fragments`) so it inherits the same
--     forced-RLS tenant isolation as the other org-scoped commercial tables.
--     `org_id` is TEXT here (matching the Any-driver string binding used by the
--     other durable ah-local-db tables); the RLS policy casts
--     `org_id::text = current_org_id()`, which is valid for TEXT and UUID alike.
--
-- `content` is TEXT (human-authored markdown/prose), matching the SQLite twin —
-- virtual files are not JSON, so no JSONB. Credentials/secrets are never stored
-- here (they stay on the encrypted vault credential-sync path).

CREATE TABLE IF NOT EXISTS config_files (
    org_id        TEXT NOT NULL,
    scope         TEXT NOT NULL CHECK (scope IN ('org', 'team', 'workspace', 'repo')),
    scope_key     TEXT NOT NULL DEFAULT '',
    name          TEXT NOT NULL,
    content       TEXT NOT NULL DEFAULT '',
    content_type  TEXT NOT NULL DEFAULT 'text/markdown',
    version       INTEGER NOT NULL DEFAULT 1,
    updated_by    TEXT,
    updated_at    TEXT NOT NULL,
    PRIMARY KEY (org_id, scope, scope_key, name)
);

CREATE INDEX IF NOT EXISTS idx_config_files_scope
    ON config_files(org_id, scope, scope_key);
