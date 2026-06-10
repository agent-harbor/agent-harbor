-- Delegated Agent Layer F.13: rate quotas + cost budget usage tracking.
--
-- F.1 persisted the *configuration* surface (rate_outbound_per_hour,
-- rate_outbound_per_day, rate_outbound_per_target_per_day,
-- cost_budget_per_month_usd, rate_inbound_per_hour). F.13 adds the
-- usage-tracking tables the QuotaGate consults at runtime, plus a
-- `paused_due_to_cost_budget` flag on the agent row so a cost-budget
-- exhaustion is durable across restarts.
--
-- See specs/Public/Delegated-Agent-Layer.md §"Layered security
-- architecture" item 8 + §"Rate quotas + cost budget".
--
-- Two tables compose the layer:
--
--   * `delegated_agent_outbound_counters` -- one row per
--     (tenant_id, agent_id, bucket_kind, bucket_key). bucket_kind is
--     one of 'hour' / 'day' / 'per-target-day' / 'inbound-hour'.
--     bucket_key is an ISO-8601 derived string keyed off the
--     dispatch / accept time and optionally a target identifier.
--   * `delegated_agent_cost_ledger` -- monthly accumulator. One row
--     per (tenant_id, agent_id, period_month). period_month is the
--     'YYYY-MM' day of the accounting period.

CREATE TABLE delegated_agent_outbound_counters (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id   TEXT NOT NULL,
    agent_id    TEXT NOT NULL,
    bucket_kind TEXT NOT NULL,    -- 'hour' | 'day' | 'per-target-day' | 'inbound-hour'
    bucket_key  TEXT NOT NULL,    -- e.g. '2026-06-11T00:00:00Z' or '2026-06-11/mastodon:account-42'
    count       INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    UNIQUE (tenant_id, agent_id, bucket_kind, bucket_key)
);
CREATE INDEX ix_dao_counters_agent
    ON delegated_agent_outbound_counters (tenant_id, agent_id, bucket_kind);

CREATE TABLE delegated_agent_cost_ledger (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id     TEXT NOT NULL,
    agent_id      TEXT NOT NULL,
    period_month  TEXT NOT NULL,  -- 'YYYY-MM'
    cost_cents    INTEGER NOT NULL DEFAULT 0,
    last_event_at TEXT NOT NULL,
    UNIQUE (tenant_id, agent_id, period_month)
);
CREATE INDEX ix_dao_cost_ledger_agent
    ON delegated_agent_cost_ledger (tenant_id, agent_id);

-- Persistent cost-budget pause flag.  When set to 1 the QuotaGate
-- short-circuits the agent into pause until an operator clears the
-- flag (the un-pause workflow ships in a later milestone; F.13 only
-- sets the bit and emits the operator notification).
ALTER TABLE delegated_agents
    ADD COLUMN paused_due_to_cost_budget INTEGER NOT NULL DEFAULT 0;
