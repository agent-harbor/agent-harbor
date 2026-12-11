-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model.
--
-- Hosted posture (specs/Hosted-Tenant-Isolation.md, class B): the relation
-- carries `org_id` and belongs to the badge service alone, like the ledger;
-- `ah-migrate` converges that posture (`converge_badge_service`, from
-- `ah_local_db::HOSTED_BADGE_RELATIONS`); this file only shapes it. On a
-- converged hosted database `sessions`, `tasks` and the ledger relations are
-- under forced row security, which the migration login matches no policy of,
-- so the seed below reads no row there. The badge service then records each
-- organization when it next reads the owner's sessions there while they are a
-- member, and keeps reading the organizations the owner's ledger rows name; a
-- member who left an organization before this migration, with no ledger row
-- there, is not recovered.

CREATE TABLE badge_owner_orgs (
    user_id           text NOT NULL,
    org_id            text NOT NULL,
    first_recorded_at bigint NOT NULL,
    CONSTRAINT badge_owner_orgs_pkey PRIMARY KEY (user_id, org_id)
);

INSERT INTO badge_owner_orgs (user_id, org_id, first_recorded_at)
SELECT user_id, org_id, MIN(recorded_at)
  FROM (
    SELECT TRIM(t.created_by_user_id) AS user_id,
           CAST(s.org_id AS TEXT) AS org_id,
           CAST(EXTRACT(EPOCH FROM now()) AS bigint) AS recorded_at
      FROM sessions s JOIN tasks t ON t.id = s.task_id
     WHERE t.created_by_user_id IS NOT NULL AND TRIM(t.created_by_user_id) <> ''
    UNION ALL
    SELECT user_id, org_id, first_observed_at
      FROM badge_attributed_commits WHERE org_id IS NOT NULL
    UNION ALL
    SELECT user_id, org_id, COALESCE(opened_at, merged_at, CAST(EXTRACT(EPOCH FROM now()) AS bigint))
      FROM badge_attributed_prs WHERE org_id IS NOT NULL
    UNION ALL
    SELECT user_id, org_id, first_observed_at FROM badge_commit_org_observations
    UNION ALL
    SELECT user_id, org_id, first_observed_at FROM badge_pr_org_observations
  ) AS seen
 GROUP BY user_id, org_id;
