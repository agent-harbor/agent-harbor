-- M0: Revert platform foundation tables.
-- Note: SQLite does not support DROP COLUMN, so we cannot fully revert
-- the ALTER TABLE additions to tenants. The `users` table can be dropped.
--
-- The commercial platform tables (org_members, subscriptions, …) are no longer
-- created by this migration — they are owned by the authoritative platform-api
-- schema (see the up migration header) — so they are not dropped here either.

DROP TABLE IF EXISTS users;

-- Indexes on tenants columns will be dropped
DROP INDEX IF EXISTS idx_tenants_stripe_customer_id;
