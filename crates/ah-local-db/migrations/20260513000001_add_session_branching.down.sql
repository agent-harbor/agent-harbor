-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_sessions_agentharborfs_branch_id;
DROP INDEX IF EXISTS idx_sessions_forked_from_session_id;

ALTER TABLE sessions DROP COLUMN head_snapshot_id;
ALTER TABLE sessions DROP COLUMN base_snapshot_id;
ALTER TABLE sessions DROP COLUMN agentharborfs_branch_id;
ALTER TABLE sessions DROP COLUMN forked_from_snapshot_id;
ALTER TABLE sessions DROP COLUMN forked_from_moment_id;
ALTER TABLE sessions DROP COLUMN forked_from_session_id;
ALTER TABLE sessions DROP COLUMN continues_from;
ALTER TABLE sessions DROP COLUMN parent_session_ids;
