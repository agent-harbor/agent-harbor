-- Persist the immutable image artifact identity selected for a session.
--
-- `base_snapshot_id` stores the starting-point record id. Image-backed
-- starting points also need the artifact identity so GC can protect active or
-- resumable sessions after process restart.
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS starting_point_artifact_identity TEXT;

CREATE INDEX IF NOT EXISTS idx_sessions_starting_point_artifact_identity
    ON sessions(tenant_id, starting_point_artifact_identity);
