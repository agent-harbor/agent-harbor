-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Configuration-System Reform CFG7: the database VIRTUAL-FILES store
-- (Configuration.md §"File references and virtual files"). A companion table to
-- `config_fragments`: where a fragment carries structured configuration, a
-- virtual file carries the *content* a file-reference value points at — an
-- org-wide reviewer prompt, an operating-constraints document, a person's
-- profile prose. A config value such as `about-file = "ah-db://$org/people/zahary.md"`
-- names the file; the CFG7 file-reference resolver fetches its content here.
--
-- Files are keyed by `(org_id, scope, scope_key, name)` — mirroring the
-- `config_fragments` identity so the same tenant RLS discipline and the same
-- scope model (org/team/workspace/repo) apply:
--   * scope      ∈ 'org' | 'team' | 'workspace' | 'repo' — the resolved scope.
--                `ah-db://$org/<name>` reads scope='org'; `ah-db://$team/<name>`
--                reads scope='team' selected by the caller's team.
--   * scope_key  selects the entity within the scope (team_id, workspace_id, or
--                repository key). Empty string for the 'org' scope.
--   * name       the logical file name (e.g. 'people/zahary.md'). Validated
--                against path traversal by the resolver before it reaches here.
--
-- `content` is the file body as TEXT on both backends (virtual files carry
-- human-authored text — markdown prompts/specs — not JSON, so no JSONB). NOTE:
-- credentials/secrets are DELIBERATELY out of scope for this table
-- (Configuration.md): api-key files, cert/key paths, token-encryption keys, and
-- `[secret-shielding.secrets].from-files` bodies stay on the encrypted team
-- credential-sync (vault) path and are never stored here as plaintext.
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!`; the
-- PostgreSQL-flavoured twin (with hosted-plane RLS) lives in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS config_files (
    -- Owning tenant/organization. On the hosted plane this column keys the
    -- Postgres Row-Level Security policy; locally it is the default tenant zero.
    org_id        TEXT NOT NULL,
    -- The resolved scope the virtual file lives at.
    scope         TEXT NOT NULL CHECK (scope IN ('org', 'team', 'workspace', 'repo')),
    -- The entity within the scope. Empty string for the 'org' scope so the
    -- identity is always a total key.
    scope_key     TEXT NOT NULL DEFAULT '',
    -- The logical file name (may contain '/' as a logical separator). The
    -- resolver validates it against path traversal before any read/write.
    name          TEXT NOT NULL,
    -- The file body. Human-authored text (markdown prompt/spec/profile).
    content       TEXT NOT NULL DEFAULT '',
    -- The MIME-ish content type (default text/markdown), advisory for consumers.
    content_type  TEXT NOT NULL DEFAULT 'text/markdown',
    -- Optimistic-concurrency version, bumped on every upsert.
    version       INTEGER NOT NULL DEFAULT 1,
    -- Audit: the principal (user id) that last wrote this file.
    updated_by    TEXT,
    -- Audit: RFC-3339 UTC timestamp of the last write.
    updated_at    TEXT NOT NULL,
    -- One file per (tenant, scope, scope entity, name).
    PRIMARY KEY (org_id, scope, scope_key, name)
);

-- Reads resolve a single (org, scope, scope_key, name); index the scope prefix
-- so a projection listing a scope's files stays cheap.
CREATE INDEX IF NOT EXISTS idx_config_files_scope
    ON config_files(org_id, scope, scope_key);
