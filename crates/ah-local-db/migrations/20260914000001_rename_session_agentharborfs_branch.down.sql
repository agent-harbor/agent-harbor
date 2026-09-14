DROP INDEX IF EXISTS idx_sessions_agentharborfs_branch_id;

ALTER TABLE sessions RENAME COLUMN agentharborfs_branch_id TO agentfs_branch_id;

CREATE INDEX IF NOT EXISTS idx_sessions_agentfs_branch_id
    ON sessions(agentfs_branch_id);
