DROP INDEX IF EXISTS idx_sessions_starting_point_artifact_identity;
ALTER TABLE sessions DROP COLUMN IF EXISTS starting_point_artifact_identity;
