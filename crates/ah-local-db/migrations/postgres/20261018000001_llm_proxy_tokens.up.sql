-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Remote LLM proxy authority. The PostgreSQL half of the SQLite migration of
-- the same version; see that file for the model. No hosted serving path reads
-- or writes these tables (the routes are mounted on the open server only), so
-- `ah-migrate` converges them to the forced tenant floor with no serving
-- authority (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE llm_proxy_tokens (
    token_id       text NOT NULL,
    org_id         text NOT NULL,
    kind           text NOT NULL,
    token_sha256   text NOT NULL,
    device_id      text,
    label          text,
    user_id        text,
    created_at     bigint NOT NULL,
    expires_at     bigint,
    revoked_at     bigint,
    revoked_reason text,
    CONSTRAINT llm_proxy_tokens_pkey PRIMARY KEY (token_id),
    CONSTRAINT llm_proxy_tokens_token_sha256_key UNIQUE (token_sha256),
    CONSTRAINT llm_proxy_tokens_kind_check CHECK (kind IN ('device', 'service')),
    CONSTRAINT llm_proxy_tokens_token_sha256_check CHECK (length(token_sha256) = 64),
    CONSTRAINT llm_proxy_tokens_device_check CHECK ((kind = 'device') = (device_id IS NOT NULL)),
    CONSTRAINT llm_proxy_tokens_expiry_check CHECK (kind = 'service' OR expires_at IS NOT NULL)
);

CREATE INDEX idx_llm_proxy_tokens_org_device
    ON llm_proxy_tokens USING btree (org_id, device_id);
CREATE INDEX idx_llm_proxy_tokens_org_kind
    ON llm_proxy_tokens USING btree (org_id, kind);

CREATE TABLE llm_proxy_revoked_devices (
    org_id     text NOT NULL,
    device_id  text NOT NULL,
    revoked_at bigint NOT NULL,
    revoked_by text,
    reason     text,
    CONSTRAINT llm_proxy_revoked_devices_pkey PRIMARY KEY (org_id, device_id)
);

CREATE TABLE llm_proxy_registrations (
    org_id           text NOT NULL,
    url              text NOT NULL,
    ca_sha256        text NOT NULL,
    not_after        text NOT NULL,
    rotated_at       text NOT NULL,
    name_constraints text NOT NULL,
    service_token_id text NOT NULL,
    updated_at       bigint NOT NULL,
    CONSTRAINT llm_proxy_registrations_pkey PRIMARY KEY (org_id),
    CONSTRAINT llm_proxy_registrations_ca_sha256_check CHECK (length(ca_sha256) = 64)
);
