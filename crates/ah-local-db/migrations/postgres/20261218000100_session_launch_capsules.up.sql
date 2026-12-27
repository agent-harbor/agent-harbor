-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The launch capsules of a supervised session, one per profile generation and
-- execution epoch (specs/Agent-Session-Supervision.md §3 "Launch capsules",
-- approved by the operator on 2026-12-18; milestone M4, deliverable 8).
--
-- * `session_launch_capsules` holds each capsule as a record of its own,
--   keyed by the obligation's session, profile generation and execution
--   epoch. A record is immutable once written: `SessionObligationStore`
--   inserts one, replays the same capsule under the same key and refuses
--   another capsule under it, and has no delete. The one replacement is the
--   first launch's (§3.1 rule 7): its provisional capsule is replaced by the
--   final one exactly once, together with the obligation's own capsule
--   column. A refusing trigger is not used, because the range check admits no
--   trigger that raises (docs/Database-Migrations.md, "The range check").
-- * `session_obligations.current_capsule_generation` and
--   `current_capsule_epoch` name the obligation's current capsule record, the
--   one "the launch capsule" means and the one an automatic relaunch reads
--   (`ContinuationLaunchSpec`, §3). Both are NULL for an obligation admitted
--   before this migration or by an older build; its current capsule is then
--   the one its own `launch_capsule_json` holds.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table and two nullable columns. An older build neither reads
-- nor writes them.

CREATE TABLE session_launch_capsules (
    org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    session_id text NOT NULL,
    obligation_id text NOT NULL,
    profile_generation bigint NOT NULL CHECK (profile_generation >= 0),
    execution_epoch bigint NOT NULL CHECK (execution_epoch >= 0),
    capsule_revision text NOT NULL,
    capsule_json text NOT NULL,
    recorded_at text NOT NULL,
    PRIMARY KEY (org_id, session_id, profile_generation, execution_epoch)
);

ALTER TABLE session_obligations ADD COLUMN current_capsule_generation bigint;
ALTER TABLE session_obligations ADD COLUMN current_capsule_epoch bigint;
