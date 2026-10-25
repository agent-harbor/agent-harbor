-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Account-Limits-Dashboard.md § Multi-device
-- synchronization, "Device identity of a REST credential").
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the table keeps its forced
-- tenant floor on `org_id`, which a new column does not change.

ALTER TABLE account_limit_sync_devices ADD COLUMN client_name text;
