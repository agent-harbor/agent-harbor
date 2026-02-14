-- Rollback initial schema migration for Agent Harbor (PostgreSQL)

-- Drop all indexes first
DROP INDEX IF EXISTS idx_audit_events_denied;
DROP INDEX IF EXISTS idx_audit_events_path;
DROP INDEX IF EXISTS idx_audit_events_timestamp;
DROP INDEX IF EXISTS idx_audit_events_session_id;
DROP INDEX IF EXISTS idx_feedback_expires_at;
DROP INDEX IF EXISTS idx_feedback_status;
DROP INDEX IF EXISTS idx_feedback_task_id;
DROP INDEX IF EXISTS idx_fs_snapshots_session_ts;
DROP INDEX IF EXISTS idx_events_session_ts;
DROP INDEX IF EXISTS idx_sessions_task_id;
DROP INDEX IF EXISTS idx_tasks_workspace_path;
DROP INDEX IF EXISTS idx_tasks_status;

-- Drop tables in reverse order of creation (respecting foreign key constraints)
DROP TABLE IF EXISTS kv;
DROP TABLE IF EXISTS audit_events;
DROP TABLE IF EXISTS feedback_requests;
DROP TABLE IF EXISTS fs_snapshots;
DROP TABLE IF EXISTS events;
DROP TABLE IF EXISTS drafts;
DROP TABLE IF EXISTS task_launch_params;
DROP TABLE IF EXISTS sessions;
DROP TABLE IF EXISTS tasks;
DROP TABLE IF EXISTS runtimes;
DROP TABLE IF EXISTS agents;
DROP TABLE IF EXISTS workspaces;
DROP TABLE IF EXISTS repos;
