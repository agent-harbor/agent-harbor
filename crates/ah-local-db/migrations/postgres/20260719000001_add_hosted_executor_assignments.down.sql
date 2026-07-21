DROP INDEX IF EXISTS idx_hosted_executor_assignments_tenant_executor;
DROP TABLE IF EXISTS hosted_executor_assignments;
DROP INDEX IF EXISTS idx_executor_gateways_tenant;
ALTER TABLE executor_gateways DROP COLUMN svid_serial;
ALTER TABLE executor_gateways DROP COLUMN tenant_id;
