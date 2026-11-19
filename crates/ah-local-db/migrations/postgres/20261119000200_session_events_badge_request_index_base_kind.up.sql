-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The PostgreSQL half of the SQLite migration of the same version; see that
-- file for why this is a new, separately named index that leaves
-- `idx_session_events_badge_requests` (20261119000100) in place.
--
-- Hosted posture: an index only. Row-level security and the forced tenant
-- floor of the table are unchanged; the hosted plane never runs the read the
-- index serves (it inspects no session's workspace).
CREATE INDEX idx_session_events_badge_requests_v2 ON session_events USING btree (session_id, seq)
    WHERE kind IN ('session_pull_request_attributed', 'session_pull_request_merge_observed',
                   'session_pull_request_base_branch');
