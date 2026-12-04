-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_chat_webhook_deliveries_channel_type;
DROP TABLE IF EXISTS chat_webhook_deliveries;
DROP INDEX IF EXISTS idx_chat_project_bindings_workspace;
DROP INDEX IF EXISTS idx_chat_project_bindings_tenant;
DROP INDEX IF EXISTS idx_chat_project_bindings_active_unique;
DROP TABLE IF EXISTS chat_project_bindings;
