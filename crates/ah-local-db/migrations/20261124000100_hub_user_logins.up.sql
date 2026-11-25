-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- User logins of an OSS single-user hub (specs/Hub-User-Login.md HUL-AREQ3,
-- HUL-AREQ4): the pending device-authorization grants a host asked for with
-- its device credential (RFC 8628, https://www.rfc-editor.org/rfc/rfc8628),
-- and the user login sessions the user granted to hosts.
--
-- `hub_device_grants`: one row per `POST /api/v1/auth/device/code`.
--
-- * `device_code_hash`: SHA-256 (hex) of the device code; the code itself is
--   never stored.
-- * `user_code`: the short code the user approves; unique among the grants
--   kept (expired grants are pruned).
-- * `device_name`, `key_name`, `remote_addr`: what the approver is shown so
--   they can confirm the host: the name the host advertised, the device
--   credential's key name (NULL for none) and the address the request came
--   from.
-- * `state`: `pending`, `approved`, `denied` or `redeemed` (the host collected
--   the login; a device code is single use).
-- * Times are Unix seconds.
--
-- `hub_user_logins`: one row per user login session granted to a host.
--
-- * `generation`: the refresh token's rotation counter. The current refresh
--   token is the one of `generation`; the one of `generation - 1` is still
--   accepted until `previous_valid_until` (the rotation grace).
-- * `refresh_expires_at`: NULL unless the operator configured
--   `auth.user-refresh-lifetime`; `revoked_at` ends the login.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables. A build before this migration does not know them.

CREATE TABLE hub_device_grants (
    org_id           TEXT NOT NULL,
    device_code_hash TEXT NOT NULL CHECK (length(device_code_hash) > 0),
    user_code        TEXT NOT NULL CHECK (length(user_code) > 0),
    device_name      TEXT NOT NULL,
    key_name         TEXT,
    remote_addr      TEXT NOT NULL,
    requested_at     INTEGER NOT NULL,
    expires_at       INTEGER NOT NULL,
    last_polled_at   INTEGER,
    state            TEXT NOT NULL
        CHECK (state IN ('pending', 'approved', 'denied', 'redeemed')),
    decided_by       TEXT,
    decided_at       INTEGER,
    login_id         TEXT,
    PRIMARY KEY (org_id, device_code_hash)
);

CREATE UNIQUE INDEX idx_hub_device_grants_user_code ON hub_device_grants (org_id, user_code);

CREATE TABLE hub_user_logins (
    org_id               TEXT NOT NULL,
    login_id             TEXT NOT NULL CHECK (length(login_id) > 0),
    user_id              TEXT NOT NULL CHECK (length(user_id) > 0),
    device_name          TEXT NOT NULL,
    key_name             TEXT,
    remote_addr          TEXT NOT NULL,
    created_at           INTEGER NOT NULL,
    last_refreshed_at    INTEGER,
    refresh_expires_at   INTEGER,
    generation           INTEGER NOT NULL CHECK (generation >= 0),
    previous_valid_until INTEGER,
    revoked_at           INTEGER,
    PRIMARY KEY (org_id, login_id)
);

CREATE INDEX idx_hub_user_logins_user ON hub_user_logins (org_id, user_id);
