-- Rollback: Remove repository catalog tables

DROP INDEX IF EXISTS idx_repository_metadata_repo_id;
DROP INDEX IF EXISTS idx_repository_catalog_vcs_type;
DROP INDEX IF EXISTS idx_repository_catalog_state;
DROP INDEX IF EXISTS idx_repository_catalog_remote_url;
DROP INDEX IF EXISTS idx_repository_catalog_last_accessed;
DROP INDEX IF EXISTS idx_repository_catalog_path;
DROP INDEX IF EXISTS idx_repository_catalog_tenant;
DROP TABLE IF EXISTS repository_metadata;
DROP TABLE IF EXISTS repository_catalog;
