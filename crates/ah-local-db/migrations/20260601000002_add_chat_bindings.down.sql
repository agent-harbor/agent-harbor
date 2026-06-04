-- Drop M6 chat-bindings and replay-defense seen-set tables.
DROP TABLE IF EXISTS start_token_uses;
DROP INDEX IF EXISTS idx_chat_user_bindings_platform_user;
DROP INDEX IF EXISTS idx_chat_user_bindings_ah_user;
DROP INDEX IF EXISTS idx_chat_user_bindings_tenant;
DROP INDEX IF EXISTS idx_chat_user_bindings_unique_active;
DROP TABLE IF EXISTS chat_user_bindings;
