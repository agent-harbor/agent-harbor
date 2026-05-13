-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- REST M10: Persist session DAG and snapshot-backed branch fork metadata.

ALTER TABLE sessions ADD COLUMN parent_session_ids TEXT NOT NULL DEFAULT '[]';
ALTER TABLE sessions ADD COLUMN continues_from TEXT;
ALTER TABLE sessions ADD COLUMN forked_from_session_id TEXT;
ALTER TABLE sessions ADD COLUMN forked_from_moment_id TEXT;
ALTER TABLE sessions ADD COLUMN forked_from_snapshot_id TEXT;
ALTER TABLE sessions ADD COLUMN agentfs_branch_id TEXT;
ALTER TABLE sessions ADD COLUMN base_snapshot_id TEXT;
ALTER TABLE sessions ADD COLUMN head_snapshot_id TEXT;

CREATE INDEX IF NOT EXISTS idx_sessions_forked_from_session_id
    ON sessions(forked_from_session_id);

CREATE INDEX IF NOT EXISTS idx_sessions_agentfs_branch_id
    ON sessions(agentfs_branch_id);
