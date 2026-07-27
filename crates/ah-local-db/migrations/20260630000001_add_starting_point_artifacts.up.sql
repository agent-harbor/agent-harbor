-- Add provider-neutral starting-point artifact metadata (M57).
--
-- The existing starting_points row remains the logical starting-point record.
-- These nullable columns make the backing artifact first-class for both
-- filesystem snapshots and image-backed starting points while preserving
-- compatibility with rows created before M57.
ALTER TABLE starting_points ADD COLUMN artifact_json TEXT;
ALTER TABLE starting_points ADD COLUMN artifact_kind TEXT CHECK(
    artifact_kind IS NULL
    OR artifact_kind IN ('filesystem-snapshot', 'oci-image', 'local-vm-image', 'cloud-vm-image')
);
ALTER TABLE starting_points ADD COLUMN artifact_identity TEXT;
ALTER TABLE starting_points ADD COLUMN parent_artifact_identity TEXT;
ALTER TABLE starting_points ADD COLUMN recipe_cache_key TEXT;
ALTER TABLE starting_points ADD COLUMN resolved_source_commit TEXT;
ALTER TABLE starting_points ADD COLUMN source_ref TEXT;
ALTER TABLE starting_points ADD COLUMN execution_environment_json TEXT;
ALTER TABLE starting_points ADD COLUMN architecture_json TEXT;
ALTER TABLE starting_points ADD COLUMN provider_artifact_ref_json TEXT;
ALTER TABLE starting_points ADD COLUMN artifact_size_bytes INTEGER;
ALTER TABLE starting_points ADD COLUMN artifact_build_duration_ms INTEGER;
ALTER TABLE starting_points ADD COLUMN artifact_created_at TEXT;
ALTER TABLE starting_points ADD COLUMN artifact_last_used_at TEXT;
ALTER TABLE starting_points ADD COLUMN artifact_use_count INTEGER;
ALTER TABLE starting_points ADD COLUMN retention_class TEXT CHECK(
    retention_class IS NULL
    OR retention_class IN ('ephemeral', 'cache', 'protected')
);

CREATE INDEX IF NOT EXISTS idx_starting_points_artifact_identity
    ON starting_points(tenant_id, artifact_identity);
CREATE INDEX IF NOT EXISTS idx_starting_points_artifact_kind
    ON starting_points(tenant_id, artifact_kind);
CREATE INDEX IF NOT EXISTS idx_starting_points_artifact_parent
    ON starting_points(tenant_id, parent_artifact_identity);
CREATE INDEX IF NOT EXISTS idx_starting_points_artifact_source
    ON starting_points(tenant_id, resolved_source_commit, source_ref);
CREATE INDEX IF NOT EXISTS idx_starting_points_artifact_recipe
    ON starting_points(tenant_id, recipe_cache_key);
