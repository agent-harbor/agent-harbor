-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- WA3b F1: a branch's working copy names its binding. An AgentHarborFS
-- interpose branch has no directory a plain process could enter: only a
-- process bound to it through the interpose shim sees it. The record names
-- the binding (`interpose`), the daemon endpoint the shim connects to, and
-- the daemon's own branch id the shim binds to (specs/CLI/snapshot.md
-- § ah branch exec, "Branches isolated by process interposition"). NULL for
-- every other provider: its working copy is a directory.
ALTER TABLE branch_workspaces ADD COLUMN binding TEXT;
ALTER TABLE branch_workspaces ADD COLUMN interpose_endpoint TEXT;
ALTER TABLE branch_workspaces ADD COLUMN interpose_branch_id TEXT;
