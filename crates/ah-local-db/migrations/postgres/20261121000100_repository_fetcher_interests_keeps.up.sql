-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The repository state fetcher's consumer interests and retained commits
-- (specs/Repository-State-Fetcher.md "Which repositories" item 4 and
-- "Reading and subscribing"; milestone RSF-M1 stage 2).
--
-- * `repository_fetcher_interests` is a consumer's registered need that a
--   remote be kept current even when no checkout of it is active (badges
--   registers the remote of every open request), until `expires_at`. A live
--   interest keeps the remote in the fetcher's set and makes it active.
-- * `repository_fetcher_keeps` is a commit a consumer retains in the
--   remote's mirror, under the consumer's own key (a request, a recorded
--   tip). The mirror pins it at `<N>/keep/<consumer>/<commit>` while any key
--   of that consumer holds it.
--
-- Both are keyed by the remote they belong to and go with it when the
-- remote is retired. Every key leads with `org_id`.
--
-- PostgreSQL twin of the SQLite migration of the same version. On hosted
-- PostgreSQL both tables take the forced tenant floor with the product
-- background login's privileges only (REPOSITORY_FETCHER_PRIVILEGES in
-- crates/ah-migrate/src/lib.rs), like the fetcher's model tables.

CREATE TABLE repository_fetcher_interests (
    org_id       text NOT NULL,
    remote_id    text NOT NULL,
    consumer     text NOT NULL,
    interest_key text NOT NULL,
    expires_at   text NOT NULL,
    created_at   text NOT NULL,
    updated_at   text NOT NULL,
    CONSTRAINT repository_fetcher_interests_pkey
        PRIMARY KEY (org_id, remote_id, consumer, interest_key),
    CONSTRAINT repository_fetcher_interests_consumer_check CHECK (length(consumer) > 0),
    CONSTRAINT repository_fetcher_interests_key_check CHECK (length(interest_key) > 0),
    CONSTRAINT repository_fetcher_interests_remote_fkey FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE INDEX idx_repository_fetcher_interests_expiry
    ON repository_fetcher_interests USING btree (expires_at);

CREATE TABLE repository_fetcher_keeps (
    org_id     text NOT NULL,
    remote_id  text NOT NULL,
    consumer   text NOT NULL,
    keep_key   text NOT NULL,
    commit_id  text NOT NULL,
    created_at text NOT NULL,
    CONSTRAINT repository_fetcher_keeps_pkey
        PRIMARY KEY (org_id, remote_id, consumer, keep_key, commit_id),
    CONSTRAINT repository_fetcher_keeps_consumer_check CHECK (length(consumer) > 0),
    CONSTRAINT repository_fetcher_keeps_key_check CHECK (length(keep_key) > 0),
    CONSTRAINT repository_fetcher_keeps_commit_check
        CHECK (length(commit_id) = ANY (ARRAY[40, 64])),
    CONSTRAINT repository_fetcher_keeps_remote_fkey FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE INDEX idx_repository_fetcher_keeps_commit
    ON repository_fetcher_keeps USING btree (org_id, remote_id, consumer, commit_id);
