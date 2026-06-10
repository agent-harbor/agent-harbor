-- Reverse migration for 20260611000001_add_enrollment_tokens.up.sql.
DROP INDEX IF EXISTS bootstrap_pickups_exp;
DROP TABLE IF EXISTS bootstrap_pickups;
DROP INDEX IF EXISTS enrollment_jtis_exp;
DROP TABLE IF EXISTS enrollment_jtis;
