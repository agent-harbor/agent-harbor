-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260930000001_branch_workspaces. The recorded working-copy paths are
-- not recoverable; the branches themselves survive in the resource-intent
-- ledger, which remains the cleanup authority.

DROP INDEX IF EXISTS idx_branch_workspaces_live_name;

DROP TABLE IF EXISTS branch_workspaces;
