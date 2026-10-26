-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- One device per named client on a server (specs/Account-Limits-Dashboard.md
-- § Multi-device synchronization, "Device identity of a REST credential";
-- the AL16 review of milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
--
-- A named per-client API key (Self-Hosted-Fleet.md §3.3) is one device's
-- identity: the first batch binds the device id it names to the key's client
-- (migration 20261025000300), and the key binds no other. Without this a
-- single key could post as any number of devices, and take the ids of devices
-- that have not posted yet, so their own keys were refused. The index makes
-- the rule hold under concurrent first batches too; rows another route writes
-- (a proxy service token's device) have no client and are not constrained.
CREATE UNIQUE INDEX account_limit_sync_devices_one_per_client
    ON account_limit_sync_devices (org_id, client_name)
    WHERE client_name IS NOT NULL;
