-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Executor credential grants. The PostgreSQL half of the SQLite migration of
-- the same version; see that file for the model. The hosted row-level
-- security and grants are converged by `ah-migrate`
-- (specs/Hosted-Tenant-Isolation.md, class G).

CREATE TABLE executor_credential_grants (
    command_id    text NOT NULL,
    org_id        text NOT NULL,
    executor_id   text NOT NULL,
    secret_sha256 text NOT NULL,
    sealed_bundle text,
    created_at    text NOT NULL,
    expires_at    text NOT NULL,
    redeemed_at   text,
    CONSTRAINT executor_credential_grants_pkey PRIMARY KEY (command_id),
    CONSTRAINT executor_credential_grants_command_id_fkey FOREIGN KEY (command_id)
        REFERENCES commands (command_id) ON DELETE CASCADE,
    CONSTRAINT executor_credential_grants_secret_sha256_check
        CHECK (length(secret_sha256) = 64),
    CONSTRAINT executor_credential_grants_burned_check
        CHECK (redeemed_at IS NULL OR sealed_bundle IS NULL)
);

CREATE INDEX idx_executor_credential_grants_expires
    ON executor_credential_grants USING btree (expires_at);
