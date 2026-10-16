-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The workspace event feed (specs/Coordinator-Agent.md "What it is fed";
-- campaign milestone EP17).
--
-- * `workspace_feed_events` is one workspace-ordered log. `seq` is
--   allocated per workspace as MAX(seq)+1 inside the appending transaction,
--   so a committed event never appears behind one a reader already passed
--   (a gap-free order, which a global sequence would not give under
--   concurrent PostgreSQL writers). Each row carries its class, its kind,
--   the artifact it names (a session ID, a repository with a ref and a
--   commit SHA, a path, a milestone ID) and the time the substrate observed
--   it. `dedup_key` names the fact the event records (one session event,
--   one commit, one derived change of one commit), and its uniqueness per
--   workspace is what makes every producer record each fact exactly once,
--   across restarts and racing replicas.
-- * `workspace_feed_checkpoints` is each subscriber's durable consumption
--   checkpoint: the highest `seq` it acknowledged. Delivery replays every
--   event above it.
-- * `workspace_feed_repositories` and `workspace_feed_refs` are the commit
--   producer's own state: the repositories it has taken a baseline of, and
--   the last tip it recorded for each tracked branch. A ref update is
--   recorded in the same transaction that moves the stored tip, guarded by
--   the tip it expected, so a sweep that crashes, restarts or races another
--   replica records it once.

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
