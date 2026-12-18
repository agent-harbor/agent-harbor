-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The captcha spend ledger on the server: the PostgreSQL twin of
-- migrations/20261212180000_captcha_ledger.up.sql, which documents it.
CREATE TABLE captcha_ledger_spend (
    org_id        text NOT NULL,
    provider      text NOT NULL,
    currency      text NOT NULL,
    month         text NOT NULL,
    user_id       text NOT NULL,
    spent_minor   bigint NOT NULL,
    attempts      bigint NOT NULL,
    updated_at_ms bigint NOT NULL,
    CONSTRAINT captcha_ledger_spend_pkey PRIMARY KEY (org_id, provider, currency, month, user_id),
    CONSTRAINT captcha_ledger_spend_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT captcha_ledger_spend_provider_check CHECK (length(provider) BETWEEN 1 AND 64),
    CONSTRAINT captcha_ledger_spend_currency_check CHECK (length(currency) = 3),
    CONSTRAINT captcha_ledger_spend_month_check CHECK (length(month) = 7),
    CONSTRAINT captcha_ledger_spend_user_id_check CHECK (length(user_id) <= 256),
    CONSTRAINT captcha_ledger_spend_spent_check CHECK (spent_minor >= 0),
    CONSTRAINT captcha_ledger_spend_attempts_check CHECK (attempts >= 0)
);

CREATE TABLE captcha_ledger_reservations (
    org_id         text NOT NULL,
    reservation_id text NOT NULL,
    provider       text NOT NULL,
    currency       text NOT NULL,
    month          text NOT NULL,
    user_id        text NOT NULL,
    session_id     text NOT NULL,
    attempt_id     text NOT NULL,
    reserved_minor bigint NOT NULL,
    state          text NOT NULL,
    cost_minor     bigint,
    overcharged    bigint NOT NULL DEFAULT 0,
    created_at_ms  bigint NOT NULL,
    settled_at_ms  bigint,
    CONSTRAINT captcha_ledger_reservations_pkey PRIMARY KEY (org_id, reservation_id),
    CONSTRAINT captcha_ledger_reservations_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT captcha_ledger_reservations_id_check
        CHECK (length(reservation_id) BETWEEN 1 AND 64),
    CONSTRAINT captcha_ledger_reservations_provider_check
        CHECK (length(provider) BETWEEN 1 AND 64),
    CONSTRAINT captcha_ledger_reservations_currency_check CHECK (length(currency) = 3),
    CONSTRAINT captcha_ledger_reservations_month_check CHECK (length(month) = 7),
    CONSTRAINT captcha_ledger_reservations_user_id_check CHECK (length(user_id) <= 256),
    CONSTRAINT captcha_ledger_reservations_session_id_check CHECK (length(session_id) <= 256),
    CONSTRAINT captcha_ledger_reservations_attempt_id_check CHECK (length(attempt_id) <= 128),
    CONSTRAINT captcha_ledger_reservations_reserved_check CHECK (reserved_minor > 0),
    CONSTRAINT captcha_ledger_reservations_state_check CHECK (state IN ('open', 'settled')),
    CONSTRAINT captcha_ledger_reservations_cost_check CHECK (cost_minor IS NULL OR cost_minor >= 0),
    CONSTRAINT captcha_ledger_reservations_overcharged_check CHECK (overcharged IN (0, 1))
);

CREATE INDEX captcha_ledger_reservations_by_month
    ON captcha_ledger_reservations (org_id, provider, currency, month, created_at_ms);

CREATE TABLE captcha_ledger_suspensions (
    org_id          text NOT NULL,
    provider        text NOT NULL,
    month           text NOT NULL,
    reservation_id  text NOT NULL,
    cost_minor      bigint NOT NULL,
    max_cost_minor  bigint NOT NULL,
    suspended_at_ms bigint NOT NULL,
    reenabled_at_ms bigint,
    reenabled_by    text,
    CONSTRAINT captcha_ledger_suspensions_pkey PRIMARY KEY (org_id, provider, month),
    CONSTRAINT captcha_ledger_suspensions_org_id_check CHECK (length(org_id) > 0),
    CONSTRAINT captcha_ledger_suspensions_provider_check CHECK (length(provider) BETWEEN 1 AND 64),
    CONSTRAINT captcha_ledger_suspensions_month_check CHECK (length(month) = 7),
    CONSTRAINT captcha_ledger_suspensions_cost_check CHECK (cost_minor >= 0),
    CONSTRAINT captcha_ledger_suspensions_max_check CHECK (max_cost_minor >= 0)
);
