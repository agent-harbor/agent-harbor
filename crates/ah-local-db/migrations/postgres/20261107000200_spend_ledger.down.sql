-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261107000200_spend_ledger.

DROP INDEX IF EXISTS idx_spend_budget_overrides_scope;
DROP TABLE IF EXISTS spend_budget_overrides;
DROP TABLE IF EXISTS spend_window_rollups;
DROP INDEX IF EXISTS idx_spend_ledger_entries_org_recorded_at;
DROP TABLE IF EXISTS spend_ledger_entries;
