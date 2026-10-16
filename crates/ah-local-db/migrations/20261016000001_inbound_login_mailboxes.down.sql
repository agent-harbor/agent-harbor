-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_inbound_login_requests_expires_at;
DROP INDEX IF EXISTS idx_inbound_login_requests_account;
DROP TABLE IF EXISTS inbound_login_requests;
DROP TABLE IF EXISTS inbound_login_addresses;
