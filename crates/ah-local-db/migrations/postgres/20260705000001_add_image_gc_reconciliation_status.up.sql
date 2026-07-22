CREATE TABLE IF NOT EXISTS image_gc_reconciliation_runs (
    org_id UUID NOT NULL,
    run_id TEXT NOT NULL,
    source TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    dry_run INTEGER NOT NULL DEFAULT 0,
    adopted_in_flight_builds BIGINT NOT NULL DEFAULT 0,
    deleted_orphaned_cloud_images BIGINT NOT NULL DEFAULT 0,
    stale_locks_removed BIGINT NOT NULL DEFAULT 0,
    partial_finalizations_removed BIGINT NOT NULL DEFAULT 0,
    stale_create_intents_removed BIGINT NOT NULL DEFAULT 0,
    reclaimed_cloud_storage_cost_micros BIGINT,
    error_message TEXT,
    PRIMARY KEY (org_id, run_id),
    FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_image_gc_reconciliation_runs_tenant_finished
    ON image_gc_reconciliation_runs(org_id, finished_at DESC, run_id DESC);
