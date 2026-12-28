-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- PostgreSQL twin of the SQLite migration of the same version: a partial index
-- of the account-bearing lifecycle events (`ACCOUNT_EVENT_KINDS`), which the
-- rate-limit wake-up worker and the account-lineage replay read, and a partial
-- index of the rate-limit waits alone, from which the worker finds its
-- candidates.
CREATE INDEX idx_session_events_account_kinds ON session_events USING btree (session_id, seq)
    WHERE kind IN ('session_started', 'session_resumed', 'session_waiting_for_rate_limit_reset',
                   'session_rate_limit_wait_completed', 'session_account_switched');

CREATE INDEX idx_session_events_rate_limit_waits ON session_events USING btree (session_id)
    WHERE kind = 'session_waiting_for_rate_limit_reset';
