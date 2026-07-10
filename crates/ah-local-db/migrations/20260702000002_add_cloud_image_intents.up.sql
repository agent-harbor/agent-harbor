CREATE TABLE IF NOT EXISTS cloud_image_intents (
    tenant_id TEXT NOT NULL,
    logical_artifact_id TEXT NOT NULL,
    intent_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (tenant_id, logical_artifact_id),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_cloud_image_intents_tenant_updated
    ON cloud_image_intents(tenant_id, updated_at);
