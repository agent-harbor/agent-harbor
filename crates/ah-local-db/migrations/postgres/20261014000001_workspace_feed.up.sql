-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The workspace event feed (specs/Coordinator-Agent.md "What it is fed";
-- campaign milestone EP17). The PostgreSQL half of the SQLite migration of
-- the same version; see that file for the model.
--
-- Concurrent appenders to one workspace serialize on a transaction-scoped
-- advisory lock taken by the store before it allocates `seq`, so the
-- per-workspace order is also the commit order.

CREATE TABLE workspace_feed_events (
    workspace_uid text NOT NULL,
    seq           bigint NOT NULL,
    org_id        text NOT NULL,
    class         text NOT NULL,
    kind          text NOT NULL,
    session_id    text,
    repository    text,
    ref_name      text,
    commit_sha    text,
    path          text,
    milestone_id  text,
    payload       text,
    dedup_key     text NOT NULL,
    observed_at   text NOT NULL,
    CONSTRAINT workspace_feed_events_pkey PRIMARY KEY (workspace_uid, seq),
    CONSTRAINT workspace_feed_events_dedup_key UNIQUE (workspace_uid, dedup_key),
    CONSTRAINT workspace_feed_events_seq_check CHECK (seq >= 1),
    CONSTRAINT workspace_feed_events_class_check CHECK (class = ANY (ARRAY[
        'session'::text, 'version-control'::text, 'issue'::text, 'plan'::text,
        'decision'::text])),
    CONSTRAINT workspace_feed_events_kind_check CHECK (length(kind) > 0),
    CONSTRAINT workspace_feed_events_dedup_key_check CHECK (length(dedup_key) > 0)
);

CREATE INDEX idx_workspace_feed_events_org
    ON workspace_feed_events USING btree (org_id, workspace_uid);

CREATE TABLE workspace_feed_checkpoints (
    workspace_uid text NOT NULL,
    subscriber_id text NOT NULL,
    org_id        text NOT NULL,
    acked_seq     bigint NOT NULL,
    updated_at    text NOT NULL,
    CONSTRAINT workspace_feed_checkpoints_pkey PRIMARY KEY (workspace_uid, subscriber_id),
    CONSTRAINT workspace_feed_checkpoints_subscriber_check CHECK (length(subscriber_id) > 0),
    CONSTRAINT workspace_feed_checkpoints_acked_seq_check CHECK (acked_seq >= 0)
);

CREATE TABLE workspace_feed_repositories (
    workspace_uid text NOT NULL,
    repository    text NOT NULL,
    org_id        text NOT NULL,
    url           text NOT NULL,
    baselined_at  text NOT NULL,
    CONSTRAINT workspace_feed_repositories_pkey PRIMARY KEY (workspace_uid, repository),
    CONSTRAINT workspace_feed_repositories_repository_check CHECK (length(repository) > 0)
);

CREATE TABLE workspace_feed_refs (
    workspace_uid text NOT NULL,
    repository    text NOT NULL,
    ref_name      text NOT NULL,
    org_id        text NOT NULL,
    commit_sha    text NOT NULL,
    updated_at    text NOT NULL,
    CONSTRAINT workspace_feed_refs_pkey PRIMARY KEY (workspace_uid, repository, ref_name),
    CONSTRAINT workspace_feed_refs_ref_name_check CHECK (length(ref_name) > 0),
    CONSTRAINT workspace_feed_refs_repository_fkey FOREIGN KEY (workspace_uid, repository)
        REFERENCES workspace_feed_repositories(workspace_uid, repository) ON DELETE CASCADE
);
