-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260926000002_executor_features_org. SQLite (3.35+) drops a column
-- only once no index names it.

DROP INDEX IF EXISTS idx_executor_features_org;

ALTER TABLE executor_features DROP COLUMN org_id;
