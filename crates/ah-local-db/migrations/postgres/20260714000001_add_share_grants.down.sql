-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Revert Session-Sharing M6 `share_grants` table (PostgreSQL).

DROP INDEX IF EXISTS idx_share_grants_token;
DROP INDEX IF EXISTS idx_share_grants_tenant;
DROP INDEX IF EXISTS idx_share_grants_session;
DROP TABLE IF EXISTS share_grants;
