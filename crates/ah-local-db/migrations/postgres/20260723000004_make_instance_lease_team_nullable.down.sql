-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Rollback OT5 follow-up (PostgreSQL twin). Restore NOT NULL, back-filling any
-- org-level (NULL) lease with its org_id (the pre-change placeholder) so the
-- constraint re-add cannot fail. Destructive / development-only.

UPDATE instance_leases SET team_id = CAST(org_id AS TEXT) WHERE team_id IS NULL;
ALTER TABLE instance_leases ALTER COLUMN team_id SET NOT NULL;
