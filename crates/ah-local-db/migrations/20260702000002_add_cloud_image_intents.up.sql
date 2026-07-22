CREATE TABLE IF NOT EXISTS cloud_image_intents (
    org_id TEXT NOT NULL,
    logical_artifact_id TEXT NOT NULL,
    intent_json TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, logical_artifact_id),
    FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_cloud_image_intents_tenant_updated
    ON cloud_image_intents(org_id, updated_at);
