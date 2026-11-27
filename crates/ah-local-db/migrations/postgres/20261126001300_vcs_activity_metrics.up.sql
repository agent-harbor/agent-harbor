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
--
-- PostgreSQL twin of the SQLite migration of the same version. A
-- multi-tenant server never runs the consumer (it refuses to start with
-- `vcs-activity-metrics.enabled = true`), so on hosted PostgreSQL both
-- tables take the forced tenant floor with no serving authority at all
-- (UNSERVED_TENANT_TABLES in crates/ah-migrate/src/lib.rs).

CREATE TABLE vcs_activity_commits (
    org_id                text NOT NULL,
    commit_id             text NOT NULL,
    file_type_map         bigint NOT NULL,
    counting_rules        bigint NOT NULL,
    author_name           text NOT NULL,
    author_email          text NOT NULL,
    author_date           bigint NOT NULL,
    parents               bigint NOT NULL,
    patch_id_sha256       text,
    message_digest_sha256 text,
    lines                 text NOT NULL,
    skipped               text,
    cached_at             bigint NOT NULL,
    last_reached_at       bigint NOT NULL,
    CONSTRAINT vcs_activity_commits_pkey PRIMARY KEY (org_id, commit_id),
    CONSTRAINT vcs_activity_commits_commit_check
        CHECK (length(commit_id) = ANY (ARRAY[40, 64])),
    CONSTRAINT vcs_activity_commits_parents_check CHECK (parents >= 0)
);

CREATE INDEX idx_vcs_activity_commits_horizon
    ON vcs_activity_commits USING btree (author_date);

CREATE TABLE vcs_activity_reports (
    org_id      text NOT NULL,
    computed_at bigint NOT NULL,
    report      text NOT NULL,
    CONSTRAINT vcs_activity_reports_pkey PRIMARY KEY (org_id)
);
