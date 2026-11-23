-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- A partial index of the request events in `session_events` that includes
-- the request base-branch kind, `session_pull_request_base_branch`
-- (specs/Public-Telemetry-Badges.md §1 items 4 and 5, "Target branch").
--
-- A session's finalization folds its badge owner's still-open requests, and
-- now each request's latest recorded base (target) branch, from the events
-- of every session the owner has (`BadgeLedgerStore::owned_request_event_payloads`).
-- The read spells the kinds of `BADGE_REQUEST_EVENT_KINDS` as literals, and
-- SQLite uses a partial index only when the query's WHERE clause contains the
-- index predicate's term, so the predicate lists exactly those three kinds,
-- in that order.
--
-- A new, separately named index rather than a change to
-- `idx_session_events_badge_requests` (migration
-- 20261119000100_session_events_badge_request_index, already on `agents`):
-- that migration may reach the freeze set before this one, and the `dev`
-- gate's rule 8 allow-list (`scripts/hooks/check-migrations-append-only.py
-- --range`) refuses dropping an index the freeze set has. So nothing
-- 20261119000100 created is dropped or altered here. Its two-kind index is
-- kept: this build's read cannot use it (the three-kind query does not
-- contain its predicate's term), a build that predates this migration still
-- reads through it, and a future flatten can remove it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one new non-unique index.
CREATE INDEX idx_session_events_badge_requests_v2 ON session_events (session_id, seq)
    WHERE kind IN ('session_pull_request_attributed', 'session_pull_request_merge_observed',
                   'session_pull_request_base_branch');
