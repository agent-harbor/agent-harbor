-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The organization authorized by an executor's issued SVID, stamped on its
-- advertised capability rows by the executor gateway (Executor-Enrollment.md
-- §6.8 "Feature-set storage"). This mirrors the PostgreSQL migration of the
-- same version, which creates the hosted table with this column.
--
-- NULL marks a row written without an organization (local single-user
-- inventory and the pre-existing rows): the local placement matcher scopes
-- candidates through `issued_svids`, not through this column, so nothing
-- local changes. No foreign key: the local gateway stamps its single-fleet
-- tenant id, which need not be an `orgs` row.

ALTER TABLE executor_features ADD COLUMN org_id TEXT;

CREATE INDEX idx_executor_features_org ON executor_features(org_id);
