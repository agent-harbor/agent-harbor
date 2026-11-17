-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The hub's copy of each account's standing record (specs/Account-Onboarding.md
-- § "`ah accounts disable` and `ah accounts enable`", the standing record and
-- § Synchronised; MAS-AREQ8 and MAS-INV29 of specs/Credentials-Management.md;
-- milestone ASC2 of milestones/2026-11-15-Account-Standing-Commands.milestones.org).
--
-- One row per (org_id, account_id); `account_id` is `<agent>:<name>`, as in the
-- account-limits tables. Devices post their records and receive every row back
-- (`POST /api/v1/account-limits/standings`). A row is written only through the
-- record's merge rule (`ah_domain_types::account_standing::merge_standing`: the
-- later `since_ms` wins, on an equal `since_ms` the non-active state), applied
-- by `ah_local_db::AccountStandingStore` inside the transaction that holds the
-- row. Times are Unix milliseconds; `updated_at_ms` is when this database
-- stored the row. `detail` is a secret-free line of at most 500 characters
-- (validated before it is stored); no column holds secret material.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE account_standings (
    org_id TEXT NOT NULL,
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    state TEXT NOT NULL CHECK (state IN ('active', 'suspended', 'payment_expired', 'disabled',
        'credential_revoked', 'unknown')),
    detail TEXT NOT NULL DEFAULT '' CHECK (length(detail) <= 500),
    since_ms INTEGER NOT NULL,
    source TEXT CHECK (source IS NULL OR source IN ('operator', 'usage_body', 'fault_403',
        'second_channel', 'restore')),
    actor TEXT NOT NULL DEFAULT '',
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id)
);
