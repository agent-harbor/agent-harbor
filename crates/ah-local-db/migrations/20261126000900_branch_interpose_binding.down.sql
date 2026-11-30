-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- WA3b F1: drop the working-copy binding columns.
ALTER TABLE branch_workspaces DROP COLUMN interpose_branch_id;
ALTER TABLE branch_workspaces DROP COLUMN interpose_endpoint;
ALTER TABLE branch_workspaces DROP COLUMN binding;
