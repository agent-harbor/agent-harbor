-- Reverse GitHub-Channel M1's chat_project_bindings schema.
DROP INDEX IF EXISTS idx_chat_project_bindings_tenant;
DROP INDEX IF EXISTS idx_chat_project_bindings_workspace;
DROP INDEX IF EXISTS idx_chat_project_bindings_active_unique;
DROP TABLE IF EXISTS chat_project_bindings;
