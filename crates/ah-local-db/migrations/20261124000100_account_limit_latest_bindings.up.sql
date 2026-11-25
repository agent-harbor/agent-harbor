-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The latest binding decision per account that a remote proxy reported to
-- the hub (specs/Account-Limits-Dashboard.md § "Push: every collection point
-- to the hub", "Bindings (EWS10 …)", and § REST API, "`latest_binding`
-- (EWS10 …)"; milestone EWS10 of
-- milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org). A proxy
-- host pushes them in the optional `bindings` member of its observation
-- batch; the account-limits answer serves each account's row as
-- `latest_binding`.
--
-- One row per (org_id, account_id), the latest only, no history: a pushed
-- record replaces the row only when its `at_ms` is strictly greater than the
-- stored one (`ah_local_db::AccountLimitStore`), so a replayed or older record
-- changes nothing, and of two records with one `at_ms` the first stored stays.
-- `account_id` is `<agent>:<name>`, the id the account-limits tables already
-- hold; no column holds an account name beyond it, and none holds secret
-- material. `reason` is the proxy's decision reason (`policy`,
-- `load_fallback`, ...), `reset_ordering_decided` 1 when the weekly reset
-- ordering decided the binding (MAS-AREQ7 of specs/Credentials-Management.md),
-- `at_ms` when the proxy bound the session (its clock, Unix milliseconds).
-- `device_id` is the reporting proxy (`proxy:<token id>`, from its
-- credential, never from the payload), for audit; `received_at_ms` and
-- `updated_at_ms` are when this database stored the row.
--
-- The observation history (`account_limit_observations`) is not touched.
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE account_limit_latest_bindings (
    org_id TEXT NOT NULL,
    account_id TEXT NOT NULL CHECK (length(account_id) >= 3),
    reason TEXT NOT NULL CHECK (length(reason) >= 1 AND length(reason) <= 64),
    reset_ordering_decided INTEGER NOT NULL CHECK (reset_ordering_decided IN (0, 1)),
    at_ms INTEGER NOT NULL,
    device_id TEXT NOT NULL CHECK (length(device_id) >= 1),
    received_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, account_id)
);
