-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Account-Limits-Dashboard.md § Multi-device
-- synchronization, "Device identity of a REST credential").
--
-- Hosted posture (Hosted-Tenant-Isolation.md): the index is per `org_id`, and
-- the table keeps its forced tenant floor.

CREATE UNIQUE INDEX account_limit_sync_devices_one_per_client
    ON account_limit_sync_devices (org_id, client_name)
    WHERE client_name IS NOT NULL;
