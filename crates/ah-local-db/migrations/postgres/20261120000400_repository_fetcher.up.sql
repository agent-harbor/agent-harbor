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
--
-- PostgreSQL twin of the SQLite migration of the same version. On hosted
-- PostgreSQL the three tables take the forced tenant floor with the product
-- background login's privileges only (REPOSITORY_FETCHER_PRIVILEGES in
-- crates/ah-migrate/src/lib.rs), like the workspace feed's sweep tables.

CREATE TABLE repository_remotes (
    org_id               text NOT NULL,
    remote_id            text NOT NULL,
    canonical_remote     text,
    display_url          text NOT NULL,
    fetch_urls           text NOT NULL,
    last_fetch_url       text,
    mirror_kind          text NOT NULL,
    default_branch       text,
    default_tip          text,
    generation           bigint NOT NULL DEFAULT 0,
    state                text NOT NULL,
    last_error           text,
    last_attempt_at      text,
    confirmed_at         text,
    changed_at           text,
    consecutive_failures bigint NOT NULL DEFAULT 0,
    next_due_at          text,
    tier                 text NOT NULL,
    created_at           text NOT NULL,
    CONSTRAINT repository_remotes_pkey PRIMARY KEY (org_id, remote_id),
    CONSTRAINT repository_remotes_remote_id_check CHECK (length(remote_id) > 0),
    CONSTRAINT repository_remotes_mirror_kind_check
        CHECK (mirror_kind = ANY (ARRAY['daemon'::text, 'reprobuild_pool'::text])),
    CONSTRAINT repository_remotes_generation_check CHECK (generation >= 0),
    CONSTRAINT repository_remotes_state_check CHECK (state = ANY (ARRAY[
        'pending'::text, 'ok'::text, 'auth_required'::text, 'not_found'::text,
        'unreachable'::text, 'timed_out'::text, 'offline'::text, 'error'::text])),
    CONSTRAINT repository_remotes_failures_check CHECK (consecutive_failures >= 0),
    CONSTRAINT repository_remotes_tier_check
        CHECK (tier = ANY (ARRAY['active'::text, 'dormant'::text]))
);

CREATE INDEX idx_repository_remotes_canonical
    ON repository_remotes USING btree (org_id, canonical_remote);

CREATE INDEX idx_repository_remotes_due ON repository_remotes USING btree (next_due_at);

CREATE TABLE repository_remote_branches (
    org_id        text NOT NULL,
    remote_id     text NOT NULL,
    branch        text NOT NULL,
    tip           text NOT NULL,
    first_seen_at text NOT NULL,
    changed_at    text NOT NULL,
    CONSTRAINT repository_remote_branches_pkey PRIMARY KEY (org_id, remote_id, branch),
    CONSTRAINT repository_remote_branches_branch_check CHECK (length(branch) > 0),
    CONSTRAINT repository_remote_branches_remote_fkey FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE TABLE repository_checkout_remotes (
    org_id         text NOT NULL,
    checkout_path  text NOT NULL,
    remote_name    text NOT NULL,
    remote_id      text NOT NULL,
    workspace_root text,
    workspace_id   text,
    last_seen_at   text NOT NULL,
    CONSTRAINT repository_checkout_remotes_pkey
        PRIMARY KEY (org_id, checkout_path, remote_name),
    CONSTRAINT repository_checkout_remotes_path_check CHECK (length(checkout_path) > 0),
    CONSTRAINT repository_checkout_remotes_name_check CHECK (length(remote_name) > 0),
    CONSTRAINT repository_checkout_remotes_remote_fkey FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE INDEX idx_repository_checkout_remotes_remote
    ON repository_checkout_remotes USING btree (org_id, remote_id);
