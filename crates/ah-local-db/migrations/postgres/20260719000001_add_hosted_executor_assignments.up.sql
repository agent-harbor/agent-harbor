-- M7-BYO1: durable task/session placement for operator-supplied executors.
ALTER TABLE executor_gateways ADD COLUMN tenant_id TEXT;
ALTER TABLE executor_gateways ADD COLUMN svid_serial TEXT;

CREATE TABLE IF NOT EXISTS hosted_executor_assignments (
    session_id          TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL,
    executor_id         TEXT NOT NULL,
    executor_session_id TEXT NOT NULL,
    command_id          TEXT NOT NULL UNIQUE,
    request_payload     TEXT NOT NULL,
    status              TEXT NOT NULL DEFAULT 'assigned',
    assigned_at         TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    FOREIGN KEY (session_id) REFERENCES sessions(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_hosted_executor_assignments_tenant_executor
    ON hosted_executor_assignments(tenant_id, executor_id);

CREATE INDEX IF NOT EXISTS idx_executor_gateways_tenant
    ON executor_gateways(tenant_id, executor_id);
