-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for why the index is widened, why this is a new migration, and why it
-- must reach `dev` together with 20261119000100 (the `dev` gate refuses its
-- `DROP INDEX` otherwise).
--
-- Hosted posture: an index only. Row-level security and the forced tenant
-- floor of the table are unchanged; the hosted plane never runs the read the
-- index serves (it inspects no session's workspace).
DROP INDEX IF EXISTS idx_session_events_badge_requests;

CREATE INDEX idx_session_events_badge_requests ON session_events USING btree (session_id, seq)
    WHERE kind IN ('session_pull_request_attributed', 'session_pull_request_merge_observed',
                   'session_pull_request_base_branch');
