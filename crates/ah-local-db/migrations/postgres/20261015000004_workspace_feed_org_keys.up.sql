-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The workspace event feed's keys include the organization (PostgreSQL). See
-- the SQLite migration of the same version for why: with `org_id` leading
-- every primary and unique key, a row a signed request of one organization
-- writes under another organization's `workspace_uid` lives in its own key
-- space and can neither collide with nor reveal that organization's rows.
--
-- The constraints are replaced in place, under the names they had, so the
-- forced row-level security, the policies and the grants ah-migrate converged
-- on these tables are untouched. The foreign key of `workspace_feed_refs` is
-- dropped first, because it depends on the parent's primary key, and is
-- recreated over the new key. `idx_workspace_feed_events_org` is dropped:
-- the new primary key's leading `(org_id, workspace_uid)` serves the same
-- lookups.

ALTER TABLE workspace_feed_refs DROP CONSTRAINT workspace_feed_refs_repository_fkey;

ALTER TABLE workspace_feed_events
    DROP CONSTRAINT workspace_feed_events_pkey,
    DROP CONSTRAINT workspace_feed_events_dedup_key,
    ADD CONSTRAINT workspace_feed_events_pkey PRIMARY KEY (org_id, workspace_uid, seq),
    ADD CONSTRAINT workspace_feed_events_dedup_key UNIQUE (org_id, workspace_uid, dedup_key);

DROP INDEX idx_workspace_feed_events_org;

ALTER TABLE workspace_feed_checkpoints
    DROP CONSTRAINT workspace_feed_checkpoints_pkey,
    ADD CONSTRAINT workspace_feed_checkpoints_pkey
        PRIMARY KEY (org_id, workspace_uid, subscriber_id);

ALTER TABLE workspace_feed_repositories
    DROP CONSTRAINT workspace_feed_repositories_pkey,
    ADD CONSTRAINT workspace_feed_repositories_pkey
        PRIMARY KEY (org_id, workspace_uid, repository);

ALTER TABLE workspace_feed_refs
    DROP CONSTRAINT workspace_feed_refs_pkey,
    ADD CONSTRAINT workspace_feed_refs_pkey
        PRIMARY KEY (org_id, workspace_uid, repository, ref_name),
    ADD CONSTRAINT workspace_feed_refs_repository_fkey
        FOREIGN KEY (org_id, workspace_uid, repository)
        REFERENCES workspace_feed_repositories(org_id, workspace_uid, repository)
        ON DELETE CASCADE;
