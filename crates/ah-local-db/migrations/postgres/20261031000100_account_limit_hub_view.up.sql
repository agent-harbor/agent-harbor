-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Account-Limits-Dashboard.md § Hub as the source
-- of truth; milestone AL39). Times are `bigint`, the type the SQLite INTEGER
-- values decode to through the `Any` driver.
--
-- Hosted posture: like the other account-limit tables, no hosted serving
-- path reads or writes these; `ah-migrate` converges them to the forced
-- tenant floor with no serving authority (`UNSERVED_TENANT_TABLES`;
-- specs/Hosted-Tenant-Isolation.md).

CREATE TABLE account_limit_device_rosters (
    org_id         text NOT NULL,
    device_id      text NOT NULL,
    accounts_json  text NOT NULL DEFAULT '[]',
    received_at_ms bigint NOT NULL,
    updated_at_ms  bigint NOT NULL,
    CONSTRAINT account_limit_device_rosters_pkey PRIMARY KEY (org_id, device_id),
    CONSTRAINT account_limit_device_rosters_device_id_check CHECK (length(device_id) >= 1)
);

CREATE TABLE account_limit_device_status (
    org_id            text NOT NULL,
    device_id         text NOT NULL,
    collectors_json   text NOT NULL DEFAULT '[]',
    refreshing_json   text NOT NULL DEFAULT '[]',
    last_refresh_json text NOT NULL DEFAULT '[]',
    received_at_ms    bigint NOT NULL,
    updated_at_ms     bigint NOT NULL,
    CONSTRAINT account_limit_device_status_pkey PRIMARY KEY (org_id, device_id),
    CONSTRAINT account_limit_device_status_device_id_check CHECK (length(device_id) >= 1)
);
