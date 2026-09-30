-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The executor capability inventory (Executor-Enrollment.md §6.8
-- "Feature-set storage") is keyed by organization too.
--
-- An executor id is not unique across organizations: an attested executor id
-- is the cloud instance id the provider chose, and `issued_svids` keys an
-- issuance by its serial alone. So one instance id can be enrolled by two
-- organizations, one after the other or at once. The gateway replaces and
-- clears only the rows of the organization whose SVID the connection
-- presented (`ExecutorFeaturesStore::replace_features_for_org` and
-- `clear_for_executor_of_org`), so it never erases another organization's
-- inventory. But with the `(executor_id, feature_name)` key of
-- 20260926000002, the new organization's `Hello` collided with any row the
-- old organization still held under that id, for example after a gateway
-- crash skipped the disconnect clear, and its inventory could not be written
-- until those rows were cleared. Keying on the organization as well lets each
-- organization's inventory of the same executor id exist on its own. Forced
-- row-level security on `org_id` already keeps each organization's rows
-- invisible to the others.
--
-- `executor_id` stays the leading column: the gateway's replace and clear and
-- the signed per-executor reads look rows up by executor id (their
-- organization predicate is a textual comparison the index cannot serve).
-- `idx_executor_features_org` still serves the organization-wide scans (row
-- security and the cascade of the `orgs` foreign key).
--
-- One statement, so the key is swapped atomically even outside the runner's
-- transaction.

ALTER TABLE ONLY executor_features
    DROP CONSTRAINT executor_features_pkey,
    ADD CONSTRAINT executor_features_pkey PRIMARY KEY (executor_id, feature_name, org_id);
