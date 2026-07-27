-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Forward-only notification schema upgrade for the tenant -> org rename.
--
-- `NotificationStore::run_migrations` executes this only after verifying that
-- both isolation-key columns are still named `tenant_id`. SQLite rewrites the
-- dependent recipient, idempotency, and route indexes atomically.

ALTER TABLE notifications RENAME COLUMN tenant_id TO org_id;
ALTER TABLE notification_routes RENAME COLUMN tenant_id TO org_id;
