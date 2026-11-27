-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The VCS activity metrics consumer's commit cache and its last report
-- (specs/VCS-Activity-Metrics.md "Computation and cost"; milestone VAM-M1).
--
-- * `vcs_activity_commits` holds what the consumer read of one commit in a
--   repository state fetcher mirror, so a commit is diffed once over its
--   life in the cache: author name, email and date, parent count, blinded patch
--   id, message digest, and the lines per file type and change kind (a JSON
--   object). A row is valid only for the file-type map and counting rules
--   versions it records; a changed version recounts the commit. Rows whose
--   author date left the 91-day horizon, or that no counted branch tip
--   reached for 7 days (`last_reached_at`), are deleted.
-- * `vcs_activity_reports` holds the last completed pass's counts (a JSON
--   document), which `ah vcs-activity show` and `status` print.
--
-- Both are private data of the local daemon (author emails, repository
-- names) and feed nothing public. Every key leads with `org_id`: a cached
-- commit is keyed by the organization whose mirror it was read in; the
-- report, which spans the daemon's organizations, by the default tenant.

CREATE TABLE vcs_activity_commits (
    org_id TEXT NOT NULL,
    commit_id TEXT NOT NULL CHECK (length(commit_id) IN (40, 64)),
    file_type_map INTEGER NOT NULL,
    counting_rules INTEGER NOT NULL,
    author_name TEXT NOT NULL,
    author_email TEXT NOT NULL,
    author_date INTEGER NOT NULL,
    parents INTEGER NOT NULL CHECK (parents >= 0),
    patch_id_sha256 TEXT,
    message_digest_sha256 TEXT,
    lines TEXT NOT NULL,
    skipped TEXT,
    cached_at INTEGER NOT NULL,
    last_reached_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, commit_id)
);

CREATE INDEX idx_vcs_activity_commits_horizon
    ON vcs_activity_commits(author_date);

CREATE TABLE vcs_activity_reports (
    org_id TEXT NOT NULL PRIMARY KEY,
    computed_at INTEGER NOT NULL,
    report TEXT NOT NULL
);
