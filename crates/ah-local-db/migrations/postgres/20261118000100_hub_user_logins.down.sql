-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_hub_user_logins_user;
DROP TABLE IF EXISTS hub_user_logins;
DROP INDEX IF EXISTS idx_hub_device_grants_user_code;
DROP TABLE IF EXISTS hub_device_grants;
