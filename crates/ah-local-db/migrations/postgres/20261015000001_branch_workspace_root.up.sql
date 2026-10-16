-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Preserve the workspace boundary independently of the live source tree.
ALTER TABLE branch_workspaces ADD COLUMN workspace_root TEXT;
