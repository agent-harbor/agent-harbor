-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The repository state fetcher's model (specs/Repository-State-Fetcher.md
-- "The published model"; milestone RSF-M1).
--
-- * `repository_remotes` is one row per (organization, remote): its canonical
--   form (NULL for a local path), the URLs it is fetched from with user info
--   removed, which mirror location holds it, its default branch and that
--   branch's tip, a `generation` that increments on every change of a tip
--   or of the default branch, and the state of its last round (with when it
--   was last attempted, last confirmed and last changed, its consecutive
--   failures and when it is next due).
-- * `repository_remote_branches` is each branch of a remote with its tip; a
--   branch deleted on the remote loses its row.
-- * `repository_checkout_remotes` maps a checkout's named remote to the
--   remote it fetches.
--
-- A round's changes to one remote commit in one transaction, so a reader
-- never sees half a round. Every key leads with `org_id`: two organizations
-- never share a remote row, as they never share a mirror.

CREATE TABLE repository_remotes (
    org_id TEXT NOT NULL,
    remote_id TEXT NOT NULL CHECK (length(remote_id) > 0),
    canonical_remote TEXT,
    display_url TEXT NOT NULL,
    fetch_urls TEXT NOT NULL,
    last_fetch_url TEXT,
    mirror_kind TEXT NOT NULL CHECK (mirror_kind IN ('daemon', 'reprobuild_pool')),
    default_branch TEXT,
    default_tip TEXT,
    generation INTEGER NOT NULL DEFAULT 0 CHECK (generation >= 0),
    state TEXT NOT NULL CHECK (state IN ('pending', 'ok', 'auth_required', 'not_found',
        'unreachable', 'timed_out', 'offline', 'error')),
    last_error TEXT,
    last_attempt_at TEXT,
    confirmed_at TEXT,
    changed_at TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    next_due_at TEXT,
    tier TEXT NOT NULL CHECK (tier IN ('active', 'dormant')),
    created_at TEXT NOT NULL,
    PRIMARY KEY (org_id, remote_id)
);

CREATE INDEX idx_repository_remotes_canonical
    ON repository_remotes(org_id, canonical_remote);

CREATE INDEX idx_repository_remotes_due ON repository_remotes(next_due_at);

CREATE TABLE repository_remote_branches (
    org_id TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    branch TEXT NOT NULL CHECK (length(branch) > 0),
    tip TEXT NOT NULL,
    first_seen_at TEXT NOT NULL,
    changed_at TEXT NOT NULL,
    PRIMARY KEY (org_id, remote_id, branch),
    FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE TABLE repository_checkout_remotes (
    org_id TEXT NOT NULL,
    checkout_path TEXT NOT NULL CHECK (length(checkout_path) > 0),
    remote_name TEXT NOT NULL CHECK (length(remote_name) > 0),
    remote_id TEXT NOT NULL,
    workspace_root TEXT,
    workspace_id TEXT,
    last_seen_at TEXT NOT NULL,
    PRIMARY KEY (org_id, checkout_path, remote_name),
    FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE INDEX idx_repository_checkout_remotes_remote
    ON repository_checkout_remotes(org_id, remote_id);
