-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (the latest binding per account a proxy reported;
-- milestone EWS10). Times are `bigint`, the type the SQLite INTEGER values
-- decode to through the `Any` driver; `reset_ordering_decided` is a `bigint`
-- 0 or 1 for the same reason.
--
-- Hosted posture: like the other account-limit tables, no hosted serving
-- path reads or writes it; `ah-migrate` converges it to the forced tenant
-- floor with no serving authority (`UNSERVED_TENANT_TABLES`;
-- specs/Hosted-Tenant-Isolation.md).

CREATE TABLE account_limit_latest_bindings (
    org_id                 text NOT NULL,
    account_id             text NOT NULL,
    reason                 text NOT NULL,
    reset_ordering_decided bigint NOT NULL,
    at_ms                  bigint NOT NULL,
    device_id              text NOT NULL,
    received_at_ms         bigint NOT NULL,
    updated_at_ms          bigint NOT NULL,
    CONSTRAINT account_limit_latest_bindings_pkey PRIMARY KEY (org_id, account_id),
    CONSTRAINT account_limit_latest_bindings_account_id_check CHECK (length(account_id) >= 3),
    CONSTRAINT account_limit_latest_bindings_reason_check
        CHECK (length(reason) >= 1 AND length(reason) <= 64),
    CONSTRAINT account_limit_latest_bindings_reset_ordering_decided_check
        CHECK (reset_ordering_decided IN (0, 1)),
    CONSTRAINT account_limit_latest_bindings_device_id_check CHECK (length(device_id) >= 1)
);
