-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Refuse to roll back while a managed-class identity is live: without its
-- class it would read as a standard executor, so the managed placement rules
-- (D4, D6) would stop applying to it. Revoke or let those SVIDs expire first.
-- SQLite has no procedural RAISE outside a trigger, so the guard is a CHECK
-- that a live managed identity violates.
CREATE TEMP TABLE issued_svids_managed_class_down_guard (
    live_managed_identities INTEGER NOT NULL CHECK (live_managed_identities = 0)
);
INSERT INTO issued_svids_managed_class_down_guard (live_managed_identities)
    SELECT COUNT(*) FROM issued_svids WHERE executor_class = 'managed' AND revoked_at IS NULL;
DROP TABLE issued_svids_managed_class_down_guard;

ALTER TABLE issued_svids DROP COLUMN single_principal;
ALTER TABLE issued_svids DROP COLUMN managed_os;
ALTER TABLE issued_svids DROP COLUMN executor_class;
