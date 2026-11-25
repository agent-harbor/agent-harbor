-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- WA3b D1: branches form a tree of genesis. A branch records the branch it
-- was made inside (its parent, recorded once, never changed) and the session
-- that created it. No foreign key and no ON DELETE: a parent's deletion must
-- not erase its children's genesis; "deleted" is read from the parent's
-- tombstone.
ALTER TABLE branch_workspaces ADD COLUMN parent_branch_id TEXT;
ALTER TABLE branch_workspaces ADD COLUMN created_by_session TEXT;
ALTER TABLE resource_branches ADD COLUMN parent_branch_id TEXT;
