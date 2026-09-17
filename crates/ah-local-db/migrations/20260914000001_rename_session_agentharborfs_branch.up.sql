-- Keep the already-issued session-branching migration immutable. SQLite runs
-- each SQLx migration transactionally, while Database::open serializes file
-- migrations with its process-wide lock and a busy timeout.
ALTER TABLE sessions RENAME COLUMN agentfs_branch_id TO agentharborfs_branch_id;

DROP INDEX IF EXISTS idx_sessions_agentfs_branch_id;
CREATE INDEX IF NOT EXISTS idx_sessions_agentharborfs_branch_id
    ON sessions(agentharborfs_branch_id);
