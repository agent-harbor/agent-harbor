-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_chat_org_installs_tenant;
DROP INDEX IF EXISTS idx_chat_org_installs_enterprise_id;
DROP INDEX IF EXISTS idx_chat_org_installs_active_unique;
DROP TABLE IF EXISTS chat_org_installs;
