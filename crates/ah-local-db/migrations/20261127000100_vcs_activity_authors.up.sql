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

ALTER TABLE vcs_activity_commits ADD COLUMN signing_key_kind TEXT
    CHECK (signing_key_kind IS NULL OR signing_key_kind IN ('ssh_key', 'openpgp_key'));

ALTER TABLE vcs_activity_commits ADD COLUMN signing_key TEXT;

CREATE TABLE vcs_authors (
    org_id TEXT NOT NULL,
    author_key TEXT NOT NULL CHECK (length(author_key) BETWEEN 1 AND 64),
    display_name TEXT,
    source TEXT NOT NULL CHECK (source IN ('config', 'self', 'cli', 'forge')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, author_key)
);

CREATE TABLE vcs_author_features (
    org_id TEXT NOT NULL,
    kind TEXT NOT NULL
        CHECK (kind IN ('ssh_key', 'openpgp_key', 'forge_account', 'email')),
    value TEXT NOT NULL CHECK (length(value) BETWEEN 1 AND 320),
    author_key TEXT NOT NULL CHECK (length(author_key) BETWEEN 1 AND 64),
    source TEXT NOT NULL CHECK (source IN ('config', 'self', 'cli', 'forge')),
    observed_at INTEGER NOT NULL,
    display TEXT,
    PRIMARY KEY (org_id, kind, value)
);

CREATE INDEX idx_vcs_author_features_author
    ON vcs_author_features(org_id, author_key);
