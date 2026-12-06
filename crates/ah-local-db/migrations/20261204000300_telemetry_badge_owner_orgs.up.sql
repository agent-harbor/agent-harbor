-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The organizations a badge owner has had a session in
-- (specs/Public-Telemetry-Badges.md § "Badge Scope Across Organizations",
-- milestone M9 of milestones/2026-10-22-Public-Telemetry-Badges.milestones.org).
--
-- On the hosted plane the badge service reads an owner's sessions one
-- organization at a time, in that organization's signed request transaction,
-- and learns which organizations to read from the platform's membership
-- resolver. A member who leaves an organization drops out of it, so their
-- sessions there would stop feeding their badge. This projection keeps, per
-- owner, every organization the badge service saw one of their sessions in
-- while they were a member of it; the badge service reads the owner's
-- sessions in each of them whether or not the membership is still live, and
-- no row is ever deleted (a former member's sessions keep feeding their
-- badge until the organization opts out or the owner hides it).
--
-- A single-database deployment lists an owner's sessions in one query, with
-- no membership gate, so it neither writes nor reads this relation; the
-- relation and its seed exist in both backends so the two keep one schema.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new table and its seed. A build before this migration ignores
-- it.

CREATE TABLE badge_owner_orgs (
    -- The badge owner (`tasks.created_by_user_id` of their sessions).
    user_id TEXT NOT NULL,
    org_id TEXT NOT NULL,
    -- When the organization was first recorded for the owner, Unix seconds:
    -- the badge service's clock when it first saw one of the owner's sessions
    -- there, or, for a seeded row, the owner's earliest ledger observation
    -- there, else the migration's time. Informational: nothing is counted by
    -- it.
    first_recorded_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, org_id)
);

-- Seed: every organization an owner's tasks ran sessions in, and every
-- organization their ledger rows or observations name. A task's creator was
-- a member of its organization when they created it, so each of these is an
-- organization they had a session in while a member. Sessions of tasks with
-- no recorded creator belong to a single-user installation's local owner,
-- whose deployment never reads the projection; they are left out.
INSERT INTO badge_owner_orgs (user_id, org_id, first_recorded_at)
SELECT user_id, org_id, MIN(recorded_at)
  FROM (
    SELECT TRIM(t.created_by_user_id) AS user_id,
           CAST(s.org_id AS TEXT) AS org_id,
           CAST(strftime('%s', 'now') AS INTEGER) AS recorded_at
      FROM sessions s JOIN tasks t ON t.id = s.task_id
     WHERE t.created_by_user_id IS NOT NULL AND TRIM(t.created_by_user_id) <> ''
    UNION ALL
    SELECT user_id, org_id, first_observed_at
      FROM badge_attributed_commits WHERE org_id IS NOT NULL
    UNION ALL
    SELECT user_id, org_id, COALESCE(opened_at, merged_at, CAST(strftime('%s', 'now') AS INTEGER))
      FROM badge_attributed_prs WHERE org_id IS NOT NULL
    UNION ALL
    SELECT user_id, org_id, first_observed_at FROM badge_commit_org_observations
    UNION ALL
    SELECT user_id, org_id, first_observed_at FROM badge_pr_org_observations
  ) AS seen
 GROUP BY user_id, org_id;
