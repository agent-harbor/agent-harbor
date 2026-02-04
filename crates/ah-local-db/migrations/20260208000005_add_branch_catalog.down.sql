-- Rollback: Remove branch_catalog table
DROP INDEX IF EXISTS idx_branch_catalog_tip_time;
DROP INDEX IF EXISTS idx_branch_catalog_repo_state;
DROP INDEX IF EXISTS idx_branch_catalog_default;
DROP INDEX IF EXISTS idx_branch_catalog_state;
DROP INDEX IF EXISTS idx_branch_catalog_repo;
DROP TABLE IF EXISTS branch_catalog;
