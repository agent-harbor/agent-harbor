-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model. Replicas sharing this database share the login
-- registry, the pending logins and the (sealed) held login mail, so a login
-- opened through one replica is fed by mail any replica receives.

CREATE TABLE inbound_login_addresses (
    token_sha256 text NOT NULL,
    account      text NOT NULL,
    slug         text,
    created_at   bigint NOT NULL,
    CONSTRAINT inbound_login_addresses_pkey PRIMARY KEY (token_sha256),
    CONSTRAINT inbound_login_addresses_token_sha256_check
        CHECK (length(token_sha256) = 64)
);

CREATE TABLE inbound_login_requests (
    nonce                  text NOT NULL,
    account                text NOT NULL,
    allowed_sender_domains text NOT NULL,
    subject_contains       text,
    issued_at              bigint NOT NULL,
    expires_at             bigint NOT NULL,
    sealed_mail            text,
    held_at                bigint,
    CONSTRAINT inbound_login_requests_pkey PRIMARY KEY (nonce),
    CONSTRAINT inbound_login_requests_held_check
        CHECK ((sealed_mail IS NULL) = (held_at IS NULL))
);

CREATE INDEX idx_inbound_login_requests_account
    ON inbound_login_requests USING btree (account);
CREATE INDEX idx_inbound_login_requests_expires_at
    ON inbound_login_requests USING btree (expires_at);
