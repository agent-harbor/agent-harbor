-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Org/Team separation OT5 follow-up (PostgreSQL twin). See the SQLite sibling in
-- `migrations/` for the full rationale. `instance_leases.team_id` becomes a
-- NULLABLE app-layer sub-scope (NULL ⇒ org-level), matching every other
-- team-owned table (OT1). `org_id` stays the NOT NULL isolation key. PostgreSQL
-- drops the constraint in place (no table rebuild needed).

ALTER TABLE instance_leases ALTER COLUMN team_id DROP NOT NULL;
