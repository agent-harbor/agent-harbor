-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Per-organization observations behind each deduplicated ledger row
-- (specs/Public-Telemetry-Badges.md §2 "Organization of a row", milestone M8
-- of milestones/2026-10-22-Public-Telemetry-Badges.milestones.org).
--
-- A ledger row (`badge_attributed_commits`, `badge_attributed_prs`) is one
-- commit or request however many organizations' sessions observed it. Beside
-- it the ledger now keeps one observation per observing organization: when
-- that organization first observed it and, for a commit, the line counts it
-- observed. The materialization counts the row under the earliest
-- observation of an organization that feeds the badge, so a row keeps
-- counting when one of its organizations opts out or is hidden, with no
-- further session activity, and counts under that organization again once it
-- is back.
--
-- A commit observation is keyed by the commit id the organization observed,
-- not by the ledger row's current id (a rebase moves the row to a newer id,
-- and two rows of one change merge): the materialization joins it to the row
-- whose commit id it names or whose patch id it carries. Its patch id is
-- filled in as soon as any observation of the same commit id carries one.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables and their seed. A build before this migration keeps
-- writing ledger rows without observations; the materialization counts such
-- a row's own `org_id` as an observation with the row's time and counts.

CREATE TABLE badge_commit_org_observations (
    user_id TEXT NOT NULL,
    repo_fingerprint TEXT NOT NULL,
    -- The commit id this organization observed.
    commit_sha TEXT NOT NULL,
    org_id TEXT NOT NULL,
    -- The commit's blinded patch id, once any observation of the id carried
    -- it: what joins the observation to the row of a rebased form.
    patch_id_sha256 TEXT,
    -- This organization's first observation, Unix seconds, and the line
    -- counts that observation carried.
    first_observed_at INTEGER NOT NULL,
    lines_added INTEGER NOT NULL,
    lines_removed INTEGER NOT NULL,
    doc_lines_delta INTEGER NOT NULL,
    PRIMARY KEY (user_id, repo_fingerprint, commit_sha, org_id)
);

CREATE TABLE badge_pr_org_observations (
    user_id TEXT NOT NULL,
    repo_fingerprint TEXT NOT NULL,
    forge_kind TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    org_id TEXT NOT NULL,
    -- This organization's first observation of the request (opened, merged
    -- or updated), Unix seconds.
    first_observed_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, repo_fingerprint, forge_kind, pr_number, org_id)
);

-- Seed: each existing row's organization observed it, at the row's own time
-- and with its own counts.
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
