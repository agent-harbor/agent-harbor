-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The VCS activity metrics author registry and the signing-key feature of
-- the commit cache (specs/VCS-Activity-Metrics.md "The registry"; milestone
-- VAM-M3).
--
-- * `vcs_authors` holds the authors the registry's stored sources declared:
--   `ah vcs-activity authors add` (source `cli`) and, from VAM-M4, the forge
--   import (`forge`). An author's key is its `author` label.
-- * `vcs_author_features` holds the features those sources linked to an
--   author: an email, an OpenPGP or SSH signing key, a forge account. A
--   feature belongs to at most one author, so `(kind, value)` is the key.
--   `display` keeps display data of a feature (a forge login), never
--   exported.
--
-- The configuration source (`[vcs-activity-metrics.authors.<key>]`, host
-- files) and the self source (the daemon user's global `user.email` and
-- `user.signingkey`) are read from where they live at every pass, not
-- copied here, so an edit there takes effect without a stale row; the
-- `source` checks name all four sources the spec defines.
--
-- `vcs_activity_commits` gains the signing-key feature parsed from each
-- commit's own signature header (never verified): its kind (`ssh_key` or
-- `openpgp_key`) and value. Rows read before this migration have none and
-- were read under counting rules 1; the consumer rereads them under the
-- current version.
--
-- All of it is private data of the local daemon. Every key leads with
-- `org_id`: the registry spans the daemon's organizations, so its rows are
-- kept under the default tenant.
--
-- PostgreSQL twin of the SQLite migration of the same version. A
-- multi-tenant server never runs the consumer (it refuses to start with
-- `vcs-activity-metrics.enabled = true`), so on hosted PostgreSQL both new
-- tables take the forced tenant floor with no serving authority at all
-- (UNSERVED_TENANT_TABLES in crates/ah-migrate/src/lib.rs), as the commit
-- cache does.

ALTER TABLE vcs_activity_commits ADD COLUMN signing_key_kind text;

ALTER TABLE vcs_activity_commits ADD COLUMN signing_key text;

ALTER TABLE vcs_activity_commits ADD CONSTRAINT vcs_activity_commits_signing_key_kind_check
    CHECK (signing_key_kind IS NULL OR signing_key_kind = ANY (ARRAY['ssh_key', 'openpgp_key']));

CREATE TABLE vcs_authors (
    org_id       text NOT NULL,
    author_key   text NOT NULL,
    display_name text,
    source       text NOT NULL,
    created_at   bigint NOT NULL,
    CONSTRAINT vcs_authors_pkey PRIMARY KEY (org_id, author_key),
    CONSTRAINT vcs_authors_author_key_check
        CHECK (length(author_key) >= 1 AND length(author_key) <= 64),
    CONSTRAINT vcs_authors_source_check
        CHECK (source = ANY (ARRAY['config', 'self', 'cli', 'forge']))
);

CREATE TABLE vcs_author_features (
    org_id      text NOT NULL,
    kind        text NOT NULL,
    value       text NOT NULL,
    author_key  text NOT NULL,
    source      text NOT NULL,
    observed_at bigint NOT NULL,
    display     text,
    CONSTRAINT vcs_author_features_pkey PRIMARY KEY (org_id, kind, value),
    CONSTRAINT vcs_author_features_kind_check
        CHECK (kind = ANY (ARRAY['ssh_key', 'openpgp_key', 'forge_account', 'email'])),
    CONSTRAINT vcs_author_features_value_check
        CHECK (length(value) >= 1 AND length(value) <= 320),
    CONSTRAINT vcs_author_features_author_key_check
        CHECK (length(author_key) >= 1 AND length(author_key) <= 64),
    CONSTRAINT vcs_author_features_source_check
        CHECK (source = ANY (ARRAY['config', 'self', 'cli', 'forge']))
);

CREATE INDEX idx_vcs_author_features_author
    ON vcs_author_features USING btree (org_id, author_key);
