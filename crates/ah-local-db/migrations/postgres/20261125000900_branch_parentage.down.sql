-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- WA3b D1: drop the branch-tree columns.
ALTER TABLE resource_branches DROP COLUMN parent_branch_id;
ALTER TABLE branch_workspaces DROP COLUMN created_by_session;
ALTER TABLE branch_workspaces DROP COLUMN parent_branch_id;
