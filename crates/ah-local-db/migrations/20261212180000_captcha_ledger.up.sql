-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The captcha spend ledger on the server (specs/Browser-Automation/Browser-Command.md
-- § "Solving a captcha", step 5; specs/Configuration.md § `[captcha-solver]`;
-- milestone AQ12 of milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org).
-- Every daemon of an organization reserves and settles through it, so the
-- organization's cap and each user's cap hold across machines.
--
-- `captcha_ledger_spend`: one row per organization, provider, currency and
-- calendar month (UTC, `YYYY-MM`) with `user_id` = '' (the organization's
-- spend), and one per user within them. `spent_minor` counts what was
-- reserved and not yet settled plus what settlements reported; `attempts`
-- counts the reservations.
--
-- `captcha_ledger_reservations`: one row per reservation, `open` until its
-- settlement, which is applied once (`settled`); a settlement sent again
-- changes nothing. `cost_minor` is what the provider reported (NULL: no
-- report, the reservation stays counted). `overcharged` is 1 when the cost
-- passed the reservation. No column holds a solution, a secret or a page.
--
-- `captcha_ledger_suspensions`: a provider suspended for an organization in a
-- month after an overcharge, until an administrator re-enables it
-- (`reenabled_at_ms`, `reenabled_by`).
--
-- Times are Unix milliseconds. Backward compatible within the lineage
-- (docs/Database-Migrations.md rule 8): new tables no earlier build reads.
CREATE TABLE captcha_ledger_spend (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    provider TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 64),
    currency TEXT NOT NULL CHECK (length(currency) = 3),
    month TEXT NOT NULL CHECK (length(month) = 7),
    user_id TEXT NOT NULL CHECK (length(user_id) <= 256),
    spent_minor INTEGER NOT NULL CHECK (spent_minor >= 0),
    attempts INTEGER NOT NULL CHECK (attempts >= 0),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (org_id, provider, currency, month, user_id)
);

CREATE TABLE captcha_ledger_reservations (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    reservation_id TEXT NOT NULL CHECK (length(reservation_id) BETWEEN 1 AND 64),
    provider TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 64),
    currency TEXT NOT NULL CHECK (length(currency) = 3),
    month TEXT NOT NULL CHECK (length(month) = 7),
    user_id TEXT NOT NULL CHECK (length(user_id) <= 256),
    session_id TEXT NOT NULL CHECK (length(session_id) <= 256),
    attempt_id TEXT NOT NULL CHECK (length(attempt_id) <= 128),
    reserved_minor INTEGER NOT NULL CHECK (reserved_minor > 0),
    state TEXT NOT NULL CHECK (state IN ('open', 'settled')),
    cost_minor INTEGER CHECK (cost_minor IS NULL OR cost_minor >= 0),
    overcharged INTEGER NOT NULL DEFAULT 0 CHECK (overcharged IN (0, 1)),
    created_at_ms INTEGER NOT NULL,
    settled_at_ms INTEGER,
    PRIMARY KEY (org_id, reservation_id)
);

CREATE INDEX captcha_ledger_reservations_by_month
    ON captcha_ledger_reservations (org_id, provider, currency, month, created_at_ms);

CREATE TABLE captcha_ledger_suspensions (
    org_id TEXT NOT NULL CHECK (length(org_id) > 0),
    provider TEXT NOT NULL CHECK (length(provider) BETWEEN 1 AND 64),
    month TEXT NOT NULL CHECK (length(month) = 7),
    reservation_id TEXT NOT NULL,
    cost_minor INTEGER NOT NULL CHECK (cost_minor >= 0),
    max_cost_minor INTEGER NOT NULL CHECK (max_cost_minor >= 0),
    suspended_at_ms INTEGER NOT NULL,
    reenabled_at_ms INTEGER,
    reenabled_by TEXT,
    PRIMARY KEY (org_id, provider, month)
);
