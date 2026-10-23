-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TABLE IF EXISTS account_limit_sync_devices;
DROP TABLE IF EXISTS account_limit_sync_cursors;
DROP INDEX IF EXISTS idx_account_limit_collector_state_due;
DROP TABLE IF EXISTS account_limit_collector_state;
DROP TABLE IF EXISTS account_credential_facts;
DROP INDEX IF EXISTS idx_account_limit_observations_window;
DROP TABLE IF EXISTS account_limit_observations;
DROP INDEX IF EXISTS idx_account_limit_windows_org_updated;
DROP TABLE IF EXISTS account_limit_windows;
