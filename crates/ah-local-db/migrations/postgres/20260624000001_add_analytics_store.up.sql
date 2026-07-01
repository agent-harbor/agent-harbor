-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Session-Analytics M0 FOUNDATION (store): the typed sample/counter store the
-- `ah-analytics` crate writes into, projected onto SQL. See
-- `specs/Public/Session-Analytics.md` §"Current Reality and Feasibility" and
-- the M0 section of `specs/Public/Session-Analytics.milestones.org`.
--
-- This mirrors the `delegated_agent_outbound_counters` precedent
-- (`20260611000005_add_delegated_agent_quota_state.up.sql`): a COUNTER table
-- keyed by `(scope, metric, bucket)` that upserts by summation, and a SAMPLE
-- (time-series) table keyed by `(scope, metric)` carrying `(timestamp, value)`
-- rows plus the free-form dimension bucket (e.g. `role=implementation`).
--
-- Everything is stored at the SESSION tier; the project/global tiers are
-- computed as `GROUP BY`/replay rollups (mirrored by `ah_analytics::rollup`),
-- never stored twice.
--
-- Column shape matches `ah_analytics::store::{Counter, SamplePoint}` so a
-- `GROUP BY` on the SQL side and the in-memory rollup produce the same numbers.
--
-- Dialect note: SQLite dialect, run verbatim against PostgreSQL by
-- `sqlx::migrate!`; a PostgreSQL-flavoured copy is kept in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS analytics_counters (
    -- The session id this session-tier record is attributed to (rollup join key).
    session_id  TEXT NOT NULL,
    -- The metric discriminator, matching `ah_analytics::store::Metric`
    -- (e.g. 'tokens', 'model_requests', 'prevented_halt').
    metric      TEXT NOT NULL,
    -- The free-form dimension bucket (e.g. 'input', 'model=claude-opus',
    -- 'kind=proxy'); empty string when the metric has no dimension.
    bucket      TEXT NOT NULL DEFAULT '',
    -- The summable value; upserted by addition.
    value       INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL,
    UNIQUE (session_id, metric, bucket)
);
CREATE INDEX IF NOT EXISTS idx_analytics_counters_session
    ON analytics_counters(session_id, metric);

CREATE TABLE IF NOT EXISTS analytics_samples (
    -- The session id this session-tier record is attributed to (rollup join key).
    session_id  TEXT NOT NULL,
    -- The metric discriminator (e.g. 'context_occupancy', 'cpu_time_us').
    metric      TEXT NOT NULL,
    -- The free-form dimension bucket (e.g. 'role=implementation;project=proj-a').
    bucket      TEXT NOT NULL DEFAULT '',
    -- Unix timestamp (seconds) of the sample.
    ts          INTEGER NOT NULL,
    -- The observed value; units are metric-dependent (documented on Metric).
    value       REAL NOT NULL,
    created_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_analytics_samples_session
    ON analytics_samples(session_id, metric, ts);
