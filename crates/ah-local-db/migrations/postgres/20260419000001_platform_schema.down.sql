-- M0: Revert platform schema (PostgreSQL).

DROP TABLE IF EXISTS executor_usage_records;
DROP TABLE IF EXISTS managed_executors;
DROP TABLE IF EXISTS invoices;
DROP TABLE IF EXISTS payment_methods;
DROP TABLE IF EXISTS subscriptions;
DROP TABLE IF EXISTS invitations;
DROP TABLE IF EXISTS org_members;
DROP TABLE IF EXISTS users;

DROP INDEX IF EXISTS idx_tenants_stripe_customer_id;

ALTER TABLE tenants DROP COLUMN IF EXISTS stripe_customer_id;
ALTER TABLE tenants DROP COLUMN IF EXISTS plan;
ALTER TABLE tenants DROP COLUMN IF EXISTS plan_seats_limit;
ALTER TABLE tenants DROP COLUMN IF EXISTS billing_email;
ALTER TABLE tenants DROP COLUMN IF EXISTS trial_ends_at;
