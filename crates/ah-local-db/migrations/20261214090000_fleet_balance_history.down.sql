-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261214090000_fleet_balance_history.

DROP TABLE IF EXISTS fleet_balance_waste;
DROP TABLE IF EXISTS fleet_balance_rollups;
DROP TABLE IF EXISTS fleet_balance_samples;
