-- M0: Revert platform foundation tables (PostgreSQL).
--
-- The commercial platform tables (org_members, subscriptions, …) are no longer
-- created by this migration — they are owned by the authoritative platform-api
-- schema — so they are not dropped here either.

DROP TABLE IF EXISTS users;

DROP INDEX IF EXISTS idx_tenants_stripe_customer_id;

ALTER TABLE tenants DROP COLUMN IF EXISTS stripe_customer_id;
ALTER TABLE tenants DROP COLUMN IF EXISTS plan;
ALTER TABLE tenants DROP COLUMN IF EXISTS plan_seats_limit;
ALTER TABLE tenants DROP COLUMN IF EXISTS billing_email;
ALTER TABLE tenants DROP COLUMN IF EXISTS trial_ends_at;
