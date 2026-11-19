-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Widen the partial index of the request events in `session_events`
-- (`idx_session_events_badge_requests`, migration
-- 20261119000100_session_events_badge_request_index) to the request
-- base-branch kind, `session_pull_request_base_branch`
-- (specs/Public-Telemetry-Badges.md §1 items 4 and 5, "Target branch").
--
-- A session's finalization folds its badge owner's still-open requests, and
-- now each request's latest recorded base (target) branch, from the events
-- of every session the owner has (`BadgeLedgerStore::owned_request_event_payloads`).
-- The read spells the kinds of `BADGE_REQUEST_EVENT_KINDS` as literals, and
-- SQLite uses a partial index only when the query's WHERE clause contains the
-- index predicate's term, so the predicate must list exactly those three
-- kinds, in that order, for the read to keep using the index.
--
-- A new migration rather than an edit of 20261119000100, which was already
-- on its way to `agents` (docs/Database-Migrations.md rules 1, 2 and 6).
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): the index stays one non-unique index, so it rejects nothing any
-- build writes. A build that predates this migration reads with the two-kind
-- list, which PostgreSQL still answers from the wider index; SQLite answers
-- it through `idx_session_events_session` instead (same rows, no index on
-- the kind), as before 20261119000100.
--
-- The `DROP INDEX` is outside rule 8's allow-list for an object the freeze
-- set already has, so the `dev` gate's allow-list
-- (`scripts/hooks/check-migrations-append-only.py --range`) accepts this
-- migration only while 20261119000100 is not yet on `dev`: the two must be
-- promoted from `agents` to `dev` together, the index being then one the
-- added migrations create themselves. If 20261119000100 reaches `dev` first,
-- this migration must instead create a separately named index (and leave the
-- two-kind one in place) before it is promoted.
DROP INDEX IF EXISTS idx_session_events_badge_requests;

CREATE INDEX idx_session_events_badge_requests ON session_events (session_id, seq)
    WHERE kind IN ('session_pull_request_attributed', 'session_pull_request_merge_observed',
                   'session_pull_request_base_branch');
