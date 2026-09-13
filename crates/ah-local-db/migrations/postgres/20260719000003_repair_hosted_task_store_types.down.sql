ALTER TABLE task_launch_params
    ALTER COLUMN browser_automation DROP DEFAULT,
    ALTER COLUMN browser_automation TYPE BOOLEAN USING browser_automation <> 0,
    ALTER COLUMN browser_automation SET DEFAULT TRUE;

ALTER TABLE sessions
    ALTER COLUMN started_at TYPE TIMESTAMPTZ USING started_at::TIMESTAMPTZ,
    ALTER COLUMN ended_at TYPE TIMESTAMPTZ USING ended_at::TIMESTAMPTZ,
    ALTER COLUMN agent_config TYPE JSONB USING agent_config::JSONB,
    ALTER COLUMN runtime_config TYPE JSONB USING runtime_config::JSONB;

DROP INDEX IF EXISTS idx_sessions_agentharborfs_branch_id;
DROP INDEX IF EXISTS idx_sessions_forked_from_session_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS head_snapshot_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS base_snapshot_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS agentharborfs_branch_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS forked_from_snapshot_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS forked_from_moment_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS forked_from_session_id;
ALTER TABLE sessions DROP COLUMN IF EXISTS continues_from;
ALTER TABLE sessions DROP COLUMN IF EXISTS parent_session_ids;

ALTER TABLE tasks
    ALTER COLUMN created_at TYPE TIMESTAMPTZ USING created_at::TIMESTAMPTZ,
    ALTER COLUMN updated_at TYPE TIMESTAMPTZ USING updated_at::TIMESTAMPTZ;
