-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- A partial index of the request events in `session_events`, for the read a
-- session's finalization makes of its badge owner's still-open requests
-- (`BadgeLedgerStore::owned_request_event_payloads`;
-- specs/Public-Telemetry-Badges.md §1 item 5, "Merges observed in Git").
--
-- That read folds the owner's requests from the request events of every
-- session they own. Through `idx_session_events_session` alone it would
-- visit every event the owner's sessions ever stored to keep the few whose
-- kind is a request's, so its cost would grow with everything the owner
-- recorded. This index holds the request events alone, so the read visits
-- only those. The predicate's kinds are `BADGE_REQUEST_EVENT_KINDS`, and
-- the read spells the same literal list so the planner can use the index.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one non-unique index.
CREATE INDEX idx_session_events_badge_requests ON session_events (session_id, seq)
    WHERE kind IN ('session_pull_request_attributed', 'session_pull_request_merge_observed');
