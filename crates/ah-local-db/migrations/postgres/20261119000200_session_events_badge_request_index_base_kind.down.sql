-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261119000200_session_events_badge_request_index_base_kind:
-- restores the two-kind index of 20261119000100.

DROP INDEX IF EXISTS idx_session_events_badge_requests;

CREATE INDEX idx_session_events_badge_requests ON session_events USING btree (session_id, seq)
    WHERE kind IN ('session_pull_request_attributed', 'session_pull_request_merge_observed');
