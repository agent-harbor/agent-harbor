-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (Hub-User-Login.md HUL-AREQ3, HUL-AREQ4).
--
-- Hosted posture (Hosted-Tenant-Isolation.md): only a single-user OSS hub
-- serves the device-authorization grant and keeps these rows, so no hosted
-- serving path reads or writes them; `ah-migrate` converges both tables to
-- the forced tenant floor on `org_id` with no serving principal holding any
-- authority on them.
CREATE TABLE hub_device_grants (
    org_id           text NOT NULL,
    device_code_hash text NOT NULL,
    user_code        text NOT NULL,
    device_name      text NOT NULL,
    key_name         text,
    remote_addr      text NOT NULL,
    requested_at     bigint NOT NULL,
    expires_at       bigint NOT NULL,
    last_polled_at   bigint,
    state            text NOT NULL,
    decided_by       text,
    decided_at       bigint,
    login_id         text,
    CONSTRAINT hub_device_grants_pkey PRIMARY KEY (org_id, device_code_hash),
    CONSTRAINT hub_device_grants_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT hub_device_grants_device_code_hash_check CHECK (length(device_code_hash) > 0),
    CONSTRAINT hub_device_grants_user_code_check CHECK (length(user_code) > 0),
    CONSTRAINT hub_device_grants_state_check
        CHECK (state IN ('pending', 'approved', 'denied', 'redeemed'))
);

CREATE UNIQUE INDEX idx_hub_device_grants_user_code
    ON hub_device_grants USING btree (org_id, user_code);

CREATE TABLE hub_user_logins (
    org_id               text NOT NULL,
    login_id             text NOT NULL,
    user_id              text NOT NULL,
    device_name          text NOT NULL,
    key_name             text,
    remote_addr          text NOT NULL,
    created_at           bigint NOT NULL,
    last_refreshed_at    bigint,
    refresh_expires_at   bigint,
    generation           bigint NOT NULL,
    previous_valid_until bigint,
    revoked_at           bigint,
    CONSTRAINT hub_user_logins_pkey PRIMARY KEY (org_id, login_id),
    CONSTRAINT hub_user_logins_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT hub_user_logins_login_id_check CHECK (length(login_id) > 0),
    CONSTRAINT hub_user_logins_user_id_check CHECK (length(user_id) > 0),
    CONSTRAINT hub_user_logins_generation_check CHECK (generation >= 0)
);

CREATE INDEX idx_hub_user_logins_user ON hub_user_logins USING btree (org_id, user_id);
