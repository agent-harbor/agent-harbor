-- M7-BYO1: the legacy PostgreSQL schema used native timestamp/JSON/boolean
-- columns, while the cross-backend stores intentionally bind and decode their
-- portable SQLite representations through sqlx::Any. Normalize the fields used
-- by the hosted WebUI task lifecycle so fresh and upgraded databases have the
-- same contract.
ALTER TABLE tasks
    ALTER COLUMN created_at TYPE TEXT USING created_at::TEXT,
    ALTER COLUMN updated_at TYPE TEXT USING updated_at::TEXT;

ALTER TABLE sessions
    ALTER COLUMN started_at TYPE TEXT USING started_at::TEXT,
    ALTER COLUMN ended_at TYPE TEXT USING ended_at::TEXT,
    ALTER COLUMN agent_config TYPE TEXT USING agent_config::TEXT,
    ALTER COLUMN runtime_config TYPE TEXT USING runtime_config::TEXT;

-- Session branching was also added only to the original SQLite migration
-- tree. The hosted task model reads and upserts the complete lineage tuple.
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS parent_session_ids TEXT NOT NULL DEFAULT '[]';
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS continues_from TEXT;
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS forked_from_session_id TEXT;
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS forked_from_moment_id TEXT;
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS forked_from_snapshot_id TEXT;
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS agentharborfs_branch_id TEXT;
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS base_snapshot_id TEXT;
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS head_snapshot_id TEXT;

CREATE INDEX IF NOT EXISTS idx_sessions_forked_from_session_id
    ON sessions(forked_from_session_id);
CREATE INDEX IF NOT EXISTS idx_sessions_agentharborfs_branch_id
    ON sessions(agentharborfs_branch_id);

ALTER TABLE task_launch_params
    ALTER COLUMN browser_automation DROP DEFAULT,
    ALTER COLUMN browser_automation TYPE BIGINT
        USING CASE WHEN browser_automation THEN 1 ELSE 0 END,
    ALTER COLUMN browser_automation SET DEFAULT 1;
