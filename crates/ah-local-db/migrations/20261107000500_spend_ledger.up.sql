-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The spend ledger (specs/Spend-Circuit-Breakers.md § "Database Tables";
-- milestone M2 of milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org).
--
-- `spend_ledger_entries` holds one row per settled LLM turn: its six token
-- categories (`ah_llm_cost::UsageBreakdown`, reasoning tokens counted in
-- `output_tokens`) and its API-equivalent cost in integer microdollars
-- (`ah_llm_cost::PriceTable::cost`), NULL when the model is unpriced. A turn
-- is identified by `(session_id, request_id)`, so a replayed turn is stored
-- once (`ah_local_db::SpendLedgerStore::record_turn` inserts with
-- `ON CONFLICT (session_id, request_id) DO NOTHING`).
--
-- `spend_window_rollups` holds the running totals the pre-turn gate reads,
-- updated in the transaction that inserts the entry: one row per scope
-- (`branch`, `campaign`, `role`, `department`, `org`) and window (`daily`,
-- `weekly`, `monthly` in UTC calendar time, keyed by `window_start_ms`;
-- `per_campaign` and `per_branch`, keyed by `window_id`, the campaign or the
-- branch, with `window_start_ms` 0). `window_id` is '' for a calendar window.
--
-- `spend_budget_overrides` is the immutable audit log of approved top-ups
-- (written from milestone M5 on), keyed to a window the way a rollup is.
--
-- Integers are microdollars or token counts; times are Unix milliseconds.
CREATE TABLE spend_ledger_entries (
    entry_id                    TEXT PRIMARY KEY,
    org_id                      TEXT NOT NULL CHECK (length(org_id) >= 1),
    team_id                     TEXT,
    campaign_id                 TEXT,
    session_id                  TEXT NOT NULL CHECK (length(session_id) >= 1),
    role                        TEXT NOT NULL CHECK (length(role) >= 1),
    request_id                  TEXT NOT NULL CHECK (length(request_id) >= 1),
    provider                    TEXT NOT NULL,
    model                       TEXT NOT NULL,
    credential_account          TEXT,
    uncached_input_tokens       INTEGER NOT NULL CHECK (uncached_input_tokens >= 0),
    cache_read_tokens           INTEGER NOT NULL CHECK (cache_read_tokens >= 0),
    cache_write_5m_tokens       INTEGER NOT NULL CHECK (cache_write_5m_tokens >= 0),
    cache_write_1h_tokens       INTEGER NOT NULL CHECK (cache_write_1h_tokens >= 0),
    cache_write_default_tokens  INTEGER NOT NULL CHECK (cache_write_default_tokens >= 0),
    output_tokens               INTEGER NOT NULL CHECK (output_tokens >= 0),
    cost_microdollars           INTEGER CHECK (cost_microdollars IS NULL OR cost_microdollars >= 0),
    recorded_at_ms              INTEGER NOT NULL,
    UNIQUE (session_id, request_id)
);

CREATE INDEX idx_spend_ledger_entries_org_recorded_at
    ON spend_ledger_entries (org_id, recorded_at_ms);

CREATE TABLE spend_window_rollups (
    org_id               TEXT NOT NULL,
    scope_kind           TEXT NOT NULL
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org')),
    scope_id             TEXT NOT NULL CHECK (length(scope_id) >= 1),
    window_kind          TEXT NOT NULL
        CHECK (window_kind IN ('per_branch', 'per_campaign', 'daily', 'weekly', 'monthly')),
    window_id            TEXT NOT NULL DEFAULT '',
    window_start_ms      INTEGER NOT NULL,
    spent_microdollars   INTEGER NOT NULL DEFAULT 0 CHECK (spent_microdollars >= 0),
    spent_tokens         INTEGER NOT NULL DEFAULT 0 CHECK (spent_tokens >= 0),
    unpriced_requests    INTEGER NOT NULL DEFAULT 0 CHECK (unpriced_requests >= 0),
    last_warned_percent  INTEGER NOT NULL DEFAULT 0,
    breaker_tripped_at_ms INTEGER,
    PRIMARY KEY (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms)
);

CREATE TABLE spend_budget_overrides (
    override_id            TEXT PRIMARY KEY,
    org_id                 TEXT NOT NULL CHECK (length(org_id) >= 1),
    team_id                TEXT,
    scope_kind             TEXT NOT NULL
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org')),
    scope_id               TEXT NOT NULL,
    window_kind            TEXT NOT NULL
        CHECK (window_kind IN ('per_branch', 'per_campaign', 'daily', 'weekly', 'monthly')),
    window_id              TEXT NOT NULL DEFAULT '',
    window_start_ms        INTEGER NOT NULL,
    unit                   TEXT NOT NULL CHECK (unit IN ('usd', 'tokens', 'subscription_window_percent')),
    delta_microdollars     INTEGER,
    delta_tokens           INTEGER,
    approved_by_user_id    TEXT,
    approved_by_person_id  TEXT,
    reason                 TEXT,
    created_at_ms          INTEGER NOT NULL
);

CREATE INDEX idx_spend_budget_overrides_scope
    ON spend_budget_overrides (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms);
