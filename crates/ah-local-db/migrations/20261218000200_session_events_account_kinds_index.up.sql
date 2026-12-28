-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- A partial index of the account-bearing lifecycle events in `session_events`
-- (`ACCOUNT_EVENT_KINDS` in crates/ah-local-db/src/session_events.rs).
--
-- The daemon's rate-limit wake-up worker asks every few seconds which dormant
-- session is parked for a rate-limit reset, and a session's account lineage is
-- replayed from these five kinds alone. Read through the session's whole event
-- log, that replay cost the size of every dormant session's history on every
-- pass. The reads spell the kinds as literals, and SQLite uses a partial index
-- only when the query's WHERE clause contains the index predicate's term, so
-- the predicate lists exactly those five kinds, in that order.
--
-- A second partial index holds only the rate-limit waits. The wake-up worker
-- finds its candidates from it (a session is in a wait-out only after it
-- recorded one), so a pass reads one entry per wait ever recorded and, while
-- no session ever waited, nothing but the empty index.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new non-unique indexes.
CREATE INDEX idx_session_events_account_kinds ON session_events (session_id, seq)
    WHERE kind IN ('session_started', 'session_resumed', 'session_waiting_for_rate_limit_reset',
                   'session_rate_limit_wait_completed', 'session_account_switched');

CREATE INDEX idx_session_events_rate_limit_waits ON session_events (session_id)
    WHERE kind = 'session_waiting_for_rate_limit_reset';
