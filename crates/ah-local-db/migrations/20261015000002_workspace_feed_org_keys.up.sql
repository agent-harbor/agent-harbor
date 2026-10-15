-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The workspace event feed's keys include the organization
-- (specs/Hosted-Tenant-Isolation.md, defense in depth; campaign milestone
-- EP17).
--
-- `20261014000001_workspace_feed` keyed every feed table by the workspace
-- identity alone (`workspace_uid`, with `seq`, `dedup_key`, the subscriber,
-- the repository or the branch). On hosted PostgreSQL the tables are under
-- the forced tenant floor, which binds `org_id` to the signed organization,
-- but a key without `org_id` still spans organizations: a signed request of
-- one organization could insert a row naming another organization's
-- `workspace_uid` under its own `org_id`, and so take a log position that
-- organization's next event needs (its append then fails on the primary key),
-- record a dedup key first (its event is then dropped as a duplicate), or
-- learn whether a key exists from whether its own insert conflicted. With
-- `org_id` leading every primary and unique key, each organization's rows live
-- in their own key space: a row another organization writes can neither
-- collide with nor reveal this organization's rows.
--
-- SQLite cannot change a primary key in place, so each table is rebuilt in
-- the migration runner's transaction. The old tables are renamed away first
-- (SQLite rewrites the foreign key of `workspace_feed_refs` to follow its
-- parent's new name), the new ones are created under the final names with
-- the final foreign key text, the rows are copied, and the old tables are
-- dropped child first, so the cascade of the old foreign key deletes nothing
-- that is kept. `idx_workspace_feed_events_org` is not recreated: the new
-- primary key's leading `(org_id, workspace_uid)` serves the same lookups.

ALTER TABLE workspace_feed_refs RENAME TO workspace_feed_refs_before_org_keys;
ALTER TABLE workspace_feed_repositories RENAME TO workspace_feed_repositories_before_org_keys;
ALTER TABLE workspace_feed_checkpoints RENAME TO workspace_feed_checkpoints_before_org_keys;
DROP INDEX idx_workspace_feed_events_org;
ALTER TABLE workspace_feed_events RENAME TO workspace_feed_events_before_org_keys;

CREATE TABLE workspace_feed_events (
    workspace_uid TEXT NOT NULL,
    seq INTEGER NOT NULL CHECK (seq >= 1),
    org_id TEXT NOT NULL,
    class TEXT NOT NULL
        CHECK (class IN ('session', 'version-control', 'issue', 'plan', 'decision')),
    kind TEXT NOT NULL CHECK (length(kind) > 0),
    session_id TEXT,
    repository TEXT,
    ref_name TEXT,
    commit_sha TEXT,
    path TEXT,
    milestone_id TEXT,
    payload TEXT,
    dedup_key TEXT NOT NULL CHECK (length(dedup_key) > 0),
    observed_at TEXT NOT NULL,
    PRIMARY KEY (org_id, workspace_uid, seq),
    UNIQUE (org_id, workspace_uid, dedup_key)
);

CREATE TABLE workspace_feed_checkpoints (
    workspace_uid TEXT NOT NULL,
    subscriber_id TEXT NOT NULL CHECK (length(subscriber_id) > 0),
    org_id TEXT NOT NULL,
    acked_seq INTEGER NOT NULL CHECK (acked_seq >= 0),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, workspace_uid, subscriber_id)
);

CREATE TABLE workspace_feed_repositories (
    workspace_uid TEXT NOT NULL,
    repository TEXT NOT NULL CHECK (length(repository) > 0),
    org_id TEXT NOT NULL,
    url TEXT NOT NULL,
    baselined_at TEXT NOT NULL,
    PRIMARY KEY (org_id, workspace_uid, repository)
);

CREATE TABLE workspace_feed_refs (
    workspace_uid TEXT NOT NULL,
    repository TEXT NOT NULL,
    ref_name TEXT NOT NULL CHECK (length(ref_name) > 0),
    org_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, workspace_uid, repository, ref_name),
    FOREIGN KEY (org_id, workspace_uid, repository)
        REFERENCES workspace_feed_repositories(org_id, workspace_uid, repository)
        ON DELETE CASCADE
);

INSERT INTO workspace_feed_events
    (workspace_uid, seq, org_id, class, kind, session_id, repository, ref_name, commit_sha,
     path, milestone_id, payload, dedup_key, observed_at)
SELECT workspace_uid, seq, org_id, class, kind, session_id, repository, ref_name, commit_sha,
       path, milestone_id, payload, dedup_key, observed_at
  FROM workspace_feed_events_before_org_keys;

INSERT INTO workspace_feed_checkpoints
    (workspace_uid, subscriber_id, org_id, acked_seq, updated_at)
SELECT workspace_uid, subscriber_id, org_id, acked_seq, updated_at
  FROM workspace_feed_checkpoints_before_org_keys;

INSERT INTO workspace_feed_repositories (workspace_uid, repository, org_id, url, baselined_at)
SELECT workspace_uid, repository, org_id, url, baselined_at
  FROM workspace_feed_repositories_before_org_keys;

INSERT INTO workspace_feed_refs
    (workspace_uid, repository, ref_name, org_id, commit_sha, updated_at)
SELECT workspace_uid, repository, ref_name, org_id, commit_sha, updated_at
  FROM workspace_feed_refs_before_org_keys;

DROP TABLE workspace_feed_refs_before_org_keys;
DROP TABLE workspace_feed_repositories_before_org_keys;
DROP TABLE workspace_feed_checkpoints_before_org_keys;
DROP TABLE workspace_feed_events_before_org_keys;
