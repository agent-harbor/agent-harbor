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

CREATE TABLE repository_fetcher_interests (
    org_id TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    consumer TEXT NOT NULL CHECK (length(consumer) > 0),
    interest_key TEXT NOT NULL CHECK (length(interest_key) > 0),
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, remote_id, consumer, interest_key),
    FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE INDEX idx_repository_fetcher_interests_expiry
    ON repository_fetcher_interests(expires_at);

CREATE TABLE repository_fetcher_keeps (
    org_id TEXT NOT NULL,
    remote_id TEXT NOT NULL,
    consumer TEXT NOT NULL CHECK (length(consumer) > 0),
    keep_key TEXT NOT NULL CHECK (length(keep_key) > 0),
    commit_id TEXT NOT NULL CHECK (length(commit_id) IN (40, 64)),
    created_at TEXT NOT NULL,
    PRIMARY KEY (org_id, remote_id, consumer, keep_key, commit_id),
    FOREIGN KEY (org_id, remote_id)
        REFERENCES repository_remotes(org_id, remote_id) ON DELETE CASCADE
);

CREATE INDEX idx_repository_fetcher_keeps_commit
    ON repository_fetcher_keeps(org_id, remote_id, consumer, commit_id);
