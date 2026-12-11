-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model.
--
-- Hosted posture (specs/Hosted-Tenant-Isolation.md, class B): both relations
-- carry `org_id` and belong to the badge service alone, like the ledger rows
-- they stand beside; `ah-migrate` converges that posture
-- (`converge_badge_service`, from `ah_local_db::HOSTED_BADGE_RELATIONS`);
-- this file only shapes the relations. On a converged hosted database the
-- ledger relations are under forced row security, which the migration login
-- matches no policy of, so the seed below can read no row there; the
-- materialization then counts each row's own `org_id` as its observation,
-- which is what the seed would have written.

CREATE TABLE badge_commit_org_observations (
    user_id           text NOT NULL,
    repo_fingerprint  text NOT NULL,
    commit_sha        text NOT NULL,
    org_id            text NOT NULL,
    patch_id_sha256   text,
    first_observed_at bigint NOT NULL,
    lines_added       bigint NOT NULL,
    lines_removed     bigint NOT NULL,
    doc_lines_delta   bigint NOT NULL,
    CONSTRAINT badge_commit_org_observations_pkey
        PRIMARY KEY (user_id, repo_fingerprint, commit_sha, org_id)
);

CREATE TABLE badge_pr_org_observations (
    user_id           text NOT NULL,
    repo_fingerprint  text NOT NULL,
    forge_kind        text NOT NULL,
    pr_number         bigint NOT NULL,
    org_id            text NOT NULL,
    first_observed_at bigint NOT NULL,
    CONSTRAINT badge_pr_org_observations_pkey
        PRIMARY KEY (user_id, repo_fingerprint, forge_kind, pr_number, org_id)
);

INSERT INTO badge_commit_org_observations (
    user_id, repo_fingerprint, commit_sha, org_id, patch_id_sha256,
    first_observed_at, lines_added, lines_removed, doc_lines_delta
)
SELECT user_id, repo_fingerprint, commit_sha, org_id, patch_id_sha256,
       first_observed_at, lines_added, lines_removed, doc_lines_delta
  FROM badge_attributed_commits
 WHERE org_id IS NOT NULL;

INSERT INTO badge_pr_org_observations (
    user_id, repo_fingerprint, forge_kind, pr_number, org_id, first_observed_at
)
SELECT user_id, repo_fingerprint, forge_kind, pr_number, org_id,
       COALESCE(opened_at, merged_at, 0)
  FROM badge_attributed_prs
 WHERE org_id IS NOT NULL;
