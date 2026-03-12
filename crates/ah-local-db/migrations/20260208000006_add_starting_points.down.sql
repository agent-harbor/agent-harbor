-- Rollback: Remove starting_points table and indexes
DROP INDEX IF EXISTS idx_starting_points_tombstoned;
DROP INDEX IF EXISTS idx_starting_points_kind;
DROP INDEX IF EXISTS idx_starting_points_status;
DROP INDEX IF EXISTS idx_starting_points_commit;
DROP INDEX IF EXISTS idx_starting_points_repo_url;
DROP INDEX IF EXISTS idx_starting_points_tenant;
DROP TABLE IF EXISTS starting_points;
