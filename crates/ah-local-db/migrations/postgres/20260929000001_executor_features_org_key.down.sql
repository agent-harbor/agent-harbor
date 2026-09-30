-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260929000001_executor_features_org_key: the inventory key drops
-- the organization again.
--
-- This fails, and changes nothing, while two organizations both hold an
-- inventory row for the same executor id and feature: the older key cannot
-- represent that. The key is swapped in one statement, so a failed revert
-- leaves the current key in place even outside the runner's transaction. The statement never picks which organization's inventory
-- to discard. The rows are a cache that every executor re-announces in full
-- on its next `Hello`, so an operator can delete the surplus organization's
-- rows and run the revert again. Under forced row-level security that delete
-- must run in that organization's signed context or as the executor gateway.

ALTER TABLE ONLY executor_features
    DROP CONSTRAINT executor_features_pkey,
    ADD CONSTRAINT executor_features_pkey PRIMARY KEY (executor_id, feature_name);
