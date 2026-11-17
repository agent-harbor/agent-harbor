-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for the model (specs/Spend-Circuit-Breakers.md § "Database Tables").
-- Integers are `bigint`, the type the SQLite INTEGER values decode to through
-- the `Any` driver.
--
-- Hosted posture (Hosted-Tenant-Isolation.md): every relation is keyed by
-- `org_id`. No hosted serving path reads or writes them in this version: the
-- ledger is written by the turn settlement of milestone M3 and read by its
-- gate, which run in the local daemon and on the open server. `ah-migrate`
-- converges them to the forced tenant floor (`ah_tenant_isolation` on
-- `org_id`) with no serving authority (`UNSERVED_TENANT_TABLES`), so a hosted
-- accessor gets "permission denied" until it is designed, signed and granted.

CREATE TABLE spend_ledger_entries (
    entry_id                   text NOT NULL,
    org_id                     text NOT NULL,
    team_id                    text,
    campaign_id                text,
    session_id                 text NOT NULL,
    role                       text NOT NULL,
    request_id                 text NOT NULL,
    provider                   text NOT NULL,
    model                      text NOT NULL,
    credential_account         text,
    uncached_input_tokens      bigint NOT NULL,
    cache_read_tokens          bigint NOT NULL,
    cache_write_5m_tokens      bigint NOT NULL,
    cache_write_1h_tokens      bigint NOT NULL,
    cache_write_default_tokens bigint NOT NULL,
    output_tokens              bigint NOT NULL,
    cost_microdollars          bigint,
    recorded_at_ms             bigint NOT NULL,
    CONSTRAINT spend_ledger_entries_pkey PRIMARY KEY (entry_id),
    CONSTRAINT spend_ledger_entries_session_request_key UNIQUE (session_id, request_id),
    CONSTRAINT spend_ledger_entries_ids_check CHECK (
        length(org_id) >= 1 AND length(session_id) >= 1 AND length(role) >= 1
        AND length(request_id) >= 1
    ),
    CONSTRAINT spend_ledger_entries_tokens_check CHECK (
        uncached_input_tokens >= 0 AND cache_read_tokens >= 0
        AND cache_write_5m_tokens >= 0 AND cache_write_1h_tokens >= 0
        AND cache_write_default_tokens >= 0 AND output_tokens >= 0
    ),
    CONSTRAINT spend_ledger_entries_cost_check
        CHECK (cost_microdollars IS NULL OR cost_microdollars >= 0)
);

CREATE INDEX idx_spend_ledger_entries_org_recorded_at
    ON spend_ledger_entries USING btree (org_id, recorded_at_ms);

CREATE TABLE spend_window_rollups (
    org_id                text NOT NULL,
    scope_kind            text NOT NULL,
    scope_id              text NOT NULL,
    window_kind           text NOT NULL,
    window_id             text DEFAULT ''::text NOT NULL,
    window_start_ms       bigint NOT NULL,
    spent_microdollars    bigint DEFAULT 0 NOT NULL,
    spent_tokens          bigint DEFAULT 0 NOT NULL,
    unpriced_requests     bigint DEFAULT 0 NOT NULL,
    last_warned_percent   bigint DEFAULT 0 NOT NULL,
    breaker_tripped_at_ms bigint,
    CONSTRAINT spend_window_rollups_pkey
        PRIMARY KEY (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms),
    CONSTRAINT spend_window_rollups_scope_kind_check
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org')),
    CONSTRAINT spend_window_rollups_scope_id_check CHECK (length(scope_id) >= 1),
    CONSTRAINT spend_window_rollups_window_kind_check
        CHECK (window_kind IN ('per_branch', 'per_campaign', 'daily', 'weekly', 'monthly')),
    CONSTRAINT spend_window_rollups_totals_check CHECK (
        spent_microdollars >= 0 AND spent_tokens >= 0 AND unpriced_requests >= 0
    )
);

CREATE TABLE spend_budget_overrides (
    override_id           text NOT NULL,
    org_id                text NOT NULL,
    team_id               text,
    scope_kind            text NOT NULL,
    scope_id              text NOT NULL,
    window_kind           text NOT NULL,
    window_id             text DEFAULT ''::text NOT NULL,
    window_start_ms       bigint NOT NULL,
    unit                  text NOT NULL,
    delta_microdollars    bigint,
    delta_tokens          bigint,
    approved_by_user_id   text,
    approved_by_person_id text,
    reason                text,
    created_at_ms         bigint NOT NULL,
    CONSTRAINT spend_budget_overrides_pkey PRIMARY KEY (override_id),
    CONSTRAINT spend_budget_overrides_org_id_check CHECK (length(org_id) >= 1),
    CONSTRAINT spend_budget_overrides_scope_kind_check
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org')),
    CONSTRAINT spend_budget_overrides_window_kind_check
        CHECK (window_kind IN ('per_branch', 'per_campaign', 'daily', 'weekly', 'monthly')),
    CONSTRAINT spend_budget_overrides_unit_check
        CHECK (unit IN ('usd', 'tokens', 'subscription_window_percent'))
);

CREATE INDEX idx_spend_budget_overrides_scope
    ON spend_budget_overrides USING btree
    (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms);
