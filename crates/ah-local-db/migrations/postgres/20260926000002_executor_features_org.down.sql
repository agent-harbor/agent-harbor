-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260926000002_executor_features_org: drops the hosted executor
-- capability inventory. Its indexes, constraints and the row-level security
-- policies `ah-migrate` converged on it go with the table, so this also works
-- on a converged database.

DROP TABLE IF EXISTS executor_features;
