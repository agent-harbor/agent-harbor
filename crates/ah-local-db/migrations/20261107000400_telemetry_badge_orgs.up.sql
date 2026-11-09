-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Public telemetry badges across organizations
-- (specs/Public-Telemetry-Badges.md § "Badge Scope Across Organizations",
-- milestone M2 of milestones/2026-10-22-Public-Telemetry-Badges.milestones.org).
--
-- A badge is one user's, across every organization their sessions ran in.
-- An organization can opt out (its sessions then feed no badge), and a user
-- can hide chosen organizations from their own badge. So that both can be
-- applied to what the ledger already holds, each ledger row records the
-- organization it is counted under.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): only nullable or defaulted columns, a backfill of the columns this
-- migration adds, and a new table. A build before this migration keeps
-- writing ledger rows without an organization; such a row counts nowhere
-- until a session of a feeding organization observes it again.

-- The organization of the session whose observation the row is counted
-- under: the first observer's, backfilled from that session's row.
ALTER TABLE badge_attributed_commits ADD COLUMN org_id TEXT;
UPDATE badge_attributed_commits SET org_id = (
    SELECT sessions.org_id FROM sessions
     WHERE sessions.id = badge_attributed_commits.first_session_id);

ALTER TABLE badge_attributed_prs ADD COLUMN org_id TEXT;
UPDATE badge_attributed_prs SET org_id = (
    SELECT sessions.org_id FROM sessions
     WHERE sessions.id = badge_attributed_prs.first_session_id);

-- The organizations a user hid from their badge: a JSON array of
-- organization ids, sorted and without duplicates. Private settings, never
-- served publicly.
ALTER TABLE user_telemetry_badge_configs
    ADD COLUMN hidden_org_ids TEXT NOT NULL DEFAULT '[]';

-- An organization's badge setting. An organization without a row takes
-- part. `badges_opt_out` = 1: none of its sessions feeds any user's badge.
CREATE TABLE org_telemetry_badge_settings (
    org_id TEXT PRIMARY KEY,
    badges_opt_out INTEGER NOT NULL DEFAULT 0 CHECK (badges_opt_out IN (0, 1)),
    updated_at TEXT NOT NULL
);
