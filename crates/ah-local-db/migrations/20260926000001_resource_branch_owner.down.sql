-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260926000001_resource_branch_owner. SQLite (3.35+) drops a column
-- only once no index names it; its column-level REFERENCES clause goes with
-- the column definition.

DROP INDEX IF EXISTS idx_resource_branches_owner_org;

ALTER TABLE resource_branches DROP COLUMN owner_org_id;
