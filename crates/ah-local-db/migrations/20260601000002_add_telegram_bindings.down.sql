-- M2 down migration.
DROP TABLE IF EXISTS start_token_uses;
DROP INDEX IF EXISTS idx_telegram_user_bindings_ah_user;
DROP INDEX IF EXISTS idx_telegram_user_bindings_tenant;
DROP TABLE IF EXISTS telegram_user_bindings;
