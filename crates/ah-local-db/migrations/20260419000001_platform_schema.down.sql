-- M0: Revert platform schema
-- Note: SQLite does not support DROP COLUMN, so we cannot fully revert
-- the ALTER TABLE additions to tenants. The tables we created can be dropped.

DROP TABLE IF EXISTS executor_usage_records;
DROP TABLE IF EXISTS managed_executors;
DROP TABLE IF EXISTS invoices;
DROP TABLE IF EXISTS payment_methods;
DROP TABLE IF EXISTS subscriptions;
DROP TABLE IF EXISTS invitations;
DROP TABLE IF EXISTS org_members;
DROP TABLE IF EXISTS refresh_tokens;
DROP TABLE IF EXISTS users;

-- Indexes on tenants columns will be dropped
DROP INDEX IF EXISTS idx_tenants_stripe_customer_id;
