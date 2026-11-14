-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- What a hub keeps of each device beyond its windows and credential facts
-- (specs/Account-Limits-Dashboard.md § Hub as the source of truth, "Push:
-- every collection point to the hub"; milestone AL39 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org). A device
-- daemon pushes them with its observation batches; the hub lists the union
-- of the rosters and every device's status. Facts reuse
-- `account_credential_facts`, keyed by (account_id, device_id).
--
-- Both tables hold the latest state of each (org_id, device_id) only, no
-- history: a new push replaces the row whole. The JSON columns hold the
-- REST contract's shapes (`AccountLimitsRosterAccount` and the lists of
-- `AccountLimitsDeviceStatus`): account ids, agents, names, collector names,
-- outcomes and times. No column holds secret material.
--
-- account_limit_device_rosters: the device's registry accounts, as
-- `[{account_id, agent, name, created_at_ms?}]`. A row with an empty list is
-- a device that has no accounts, which is not the same as no row.
--
-- account_limit_device_status: the device's collector rows, in-flight
-- refreshes and refresh records, each a JSON list. `received_at_ms` is when
-- the hub stored the status; an in-flight refresh is served only while that
-- is recent (the device restates them while they run).
CREATE TABLE account_limit_device_rosters (
    org_id TEXT NOT NULL,
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    accounts_json TEXT NOT NULL DEFAULT '[]',
    received_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, device_id)
);

CREATE TABLE account_limit_device_status (
    org_id TEXT NOT NULL,
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    collectors_json TEXT NOT NULL DEFAULT '[]',
    refreshing_json TEXT NOT NULL DEFAULT '[]',
    last_refresh_json TEXT NOT NULL DEFAULT '[]',
    received_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, device_id)
);
