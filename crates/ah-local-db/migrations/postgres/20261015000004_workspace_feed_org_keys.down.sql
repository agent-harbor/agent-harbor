-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261015000004_workspace_feed_org_keys (PostgreSQL). See the SQLite
-- file: rows two organizations share under the old keys make the revert fail
-- instead of dropping either.

ALTER TABLE workspace_feed_refs DROP CONSTRAINT workspace_feed_refs_repository_fkey;

ALTER TABLE workspace_feed_refs
    DROP CONSTRAINT workspace_feed_refs_pkey,
    ADD CONSTRAINT workspace_feed_refs_pkey PRIMARY KEY (workspace_uid, repository, ref_name);

ALTER TABLE workspace_feed_repositories
    DROP CONSTRAINT workspace_feed_repositories_pkey,
    ADD CONSTRAINT workspace_feed_repositories_pkey PRIMARY KEY (workspace_uid, repository);

ALTER TABLE workspace_feed_refs
    ADD CONSTRAINT workspace_feed_refs_repository_fkey FOREIGN KEY (workspace_uid, repository)
        REFERENCES workspace_feed_repositories(workspace_uid, repository) ON DELETE CASCADE;

ALTER TABLE workspace_feed_checkpoints
    DROP CONSTRAINT workspace_feed_checkpoints_pkey,
    ADD CONSTRAINT workspace_feed_checkpoints_pkey PRIMARY KEY (workspace_uid, subscriber_id);

ALTER TABLE workspace_feed_events
    DROP CONSTRAINT workspace_feed_events_pkey,
    DROP CONSTRAINT workspace_feed_events_dedup_key,
    ADD CONSTRAINT workspace_feed_events_pkey PRIMARY KEY (workspace_uid, seq),
    ADD CONSTRAINT workspace_feed_events_dedup_key UNIQUE (workspace_uid, dedup_key);

CREATE INDEX idx_workspace_feed_events_org
    ON workspace_feed_events USING btree (org_id, workspace_uid);
