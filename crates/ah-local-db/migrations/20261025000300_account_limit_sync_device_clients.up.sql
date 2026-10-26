-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The client a device's observations are bound to on a server
-- (specs/Account-Limits-Dashboard.md § Multi-device synchronization,
-- "Device identity of a REST credential"; milestone AL16 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
--
-- A workstation daemon posts its observations with its server credential: a
-- named per-client API key (Self-Hosted-Fleet.md §3.3), or a session
-- exchanged for one, which names the client. It names its device id in the
-- X-AH-Device-Id header. The first batch binds that device id to the client
-- name; a later batch naming the same device id under another client is
-- refused, so one client cannot post observations as another's device.
--
-- * client_name: the named API key the device's first batch came with;
--   NULL for a row written by another route (a proxy service token's
--   `proxy:<id>` device, which no header names).
ALTER TABLE account_limit_sync_devices ADD COLUMN client_name TEXT;
