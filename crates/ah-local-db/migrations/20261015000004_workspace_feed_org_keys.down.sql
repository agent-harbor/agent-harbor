-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261015000004_workspace_feed_org_keys: the feed tables are keyed
-- by the workspace identity alone again (the shape of
-- 20261014000001_workspace_feed). The rows are kept. Two organizations' rows
-- that share a workspace identity and a position, dedup key, subscriber,
-- repository or branch cannot both exist under the old keys, so the copy
-- then fails on the old primary or unique key and the revert is refused
-- rather than silently dropping either organization's row.

ALTER TABLE workspace_feed_refs RENAME TO workspace_feed_refs_with_org_keys;
ALTER TABLE workspace_feed_repositories RENAME TO workspace_feed_repositories_with_org_keys;
ALTER TABLE workspace_feed_checkpoints RENAME TO workspace_feed_checkpoints_with_org_keys;
ALTER TABLE workspace_feed_events RENAME TO workspace_feed_events_with_org_keys;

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
    PRIMARY KEY (workspace_uid, seq),
    UNIQUE (workspace_uid, dedup_key)
);

CREATE INDEX idx_workspace_feed_events_org ON workspace_feed_events(org_id, workspace_uid);

CREATE TABLE workspace_feed_checkpoints (
    workspace_uid TEXT NOT NULL,
    subscriber_id TEXT NOT NULL CHECK (length(subscriber_id) > 0),
    org_id TEXT NOT NULL,
    acked_seq INTEGER NOT NULL CHECK (acked_seq >= 0),
    updated_at TEXT NOT NULL,
    PRIMARY KEY (workspace_uid, subscriber_id)
);

CREATE TABLE workspace_feed_repositories (
    workspace_uid TEXT NOT NULL,
    repository TEXT NOT NULL CHECK (length(repository) > 0),
    org_id TEXT NOT NULL,
    url TEXT NOT NULL,
    baselined_at TEXT NOT NULL,
    PRIMARY KEY (workspace_uid, repository)
);

CREATE TABLE workspace_feed_refs (
    workspace_uid TEXT NOT NULL,
    repository TEXT NOT NULL,
    ref_name TEXT NOT NULL CHECK (length(ref_name) > 0),
    org_id TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (workspace_uid, repository, ref_name),
    FOREIGN KEY (workspace_uid, repository)
        REFERENCES workspace_feed_repositories(workspace_uid, repository) ON DELETE CASCADE
);

INSERT INTO workspace_feed_events
    (workspace_uid, seq, org_id, class, kind, session_id, repository, ref_name, commit_sha,
     path, milestone_id, payload, dedup_key, observed_at)
SELECT workspace_uid, seq, org_id, class, kind, session_id, repository, ref_name, commit_sha,
       path, milestone_id, payload, dedup_key, observed_at
  FROM workspace_feed_events_with_org_keys;

INSERT INTO workspace_feed_checkpoints
    (workspace_uid, subscriber_id, org_id, acked_seq, updated_at)
SELECT workspace_uid, subscriber_id, org_id, acked_seq, updated_at
  FROM workspace_feed_checkpoints_with_org_keys;

INSERT INTO workspace_feed_repositories (workspace_uid, repository, org_id, url, baselined_at)
SELECT workspace_uid, repository, org_id, url, baselined_at
  FROM workspace_feed_repositories_with_org_keys;

INSERT INTO workspace_feed_refs
    (workspace_uid, repository, ref_name, org_id, commit_sha, updated_at)
SELECT workspace_uid, repository, ref_name, org_id, commit_sha, updated_at
  FROM workspace_feed_refs_with_org_keys;

DROP TABLE workspace_feed_refs_with_org_keys;
DROP TABLE workspace_feed_repositories_with_org_keys;
DROP TABLE workspace_feed_checkpoints_with_org_keys;
DROP TABLE workspace_feed_events_with_org_keys;
