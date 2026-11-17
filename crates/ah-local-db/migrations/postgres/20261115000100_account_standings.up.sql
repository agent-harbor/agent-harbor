-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (an account's standing record, MAS-AREQ8, MAS-INV29).
-- Times are `bigint`, the type the SQLite INTEGER values decode to through the
-- `Any` driver.
--
-- Hosted posture: like the account-limit tables, no hosted serving path reads
-- or writes it; `ah-migrate` converges it to the forced tenant floor with no
-- serving authority (`UNSERVED_TENANT_TABLES`; specs/Hosted-Tenant-Isolation.md).

CREATE TABLE account_standings (
    org_id        text NOT NULL,
    account_id    text NOT NULL,
    state         text NOT NULL,
    detail        text NOT NULL DEFAULT '',
    since_ms      bigint NOT NULL,
    source        text,
    actor         text NOT NULL DEFAULT '',
    updated_at_ms bigint NOT NULL,
    CONSTRAINT account_standings_pkey PRIMARY KEY (org_id, account_id),
    CONSTRAINT account_standings_account_id_check CHECK (length(account_id) >= 3),
    CONSTRAINT account_standings_state_check CHECK (state IN ('active', 'suspended',
        'payment_expired', 'disabled', 'credential_revoked', 'unknown')),
    CONSTRAINT account_standings_detail_check CHECK (length(detail) <= 500),
    CONSTRAINT account_standings_source_check CHECK (source IS NULL OR source IN ('operator',
        'usage_body', 'fault_403', 'second_channel', 'restore'))
);
