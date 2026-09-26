-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260926000001_resource_branch_owner: drops the owner column (its
-- index and foreign key go with it).

DROP INDEX IF EXISTS idx_resource_branches_owner_org;

ALTER TABLE resource_branches DROP COLUMN IF EXISTS owner_org_id;
