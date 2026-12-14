-- The Manager's own budget (`specs/Spend-Circuit-Breakers.md` § "The
-- Manager's own budget", q9, approved 2026-12-14): Manager turns that
-- evaluate no session are charged per user to the `manager-own` scope, kept in
-- the same calendar-window rollups as every other scope. SQLite cannot alter a
-- CHECK constraint, so the table is rebuilt with the scope kind added, its
-- rows copied over unchanged.
--
-- `spend_budget_overrides` keeps its constraint: nothing approves a top-up of
-- the Manager's own budget (item 7), so no override names that scope.

CREATE TABLE spend_window_rollups_manager_own (
    org_id               TEXT NOT NULL,
    scope_kind           TEXT NOT NULL
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org', 'manager-own')),
    scope_id             TEXT NOT NULL CHECK (length(scope_id) >= 1),
    window_kind          TEXT NOT NULL
        CHECK (window_kind IN ('per_branch', 'per_campaign', 'daily', 'weekly', 'monthly')),
    window_id            TEXT NOT NULL DEFAULT '',
    window_start_ms      INTEGER NOT NULL,
    spent_microdollars   INTEGER NOT NULL DEFAULT 0 CHECK (spent_microdollars >= 0),
    spent_tokens         INTEGER NOT NULL DEFAULT 0 CHECK (spent_tokens >= 0),
    unpriced_requests    INTEGER NOT NULL DEFAULT 0 CHECK (unpriced_requests >= 0),
    last_warned_percent  INTEGER NOT NULL DEFAULT 0,
    breaker_tripped_at_ms INTEGER,
    PRIMARY KEY (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms)
);

INSERT INTO spend_window_rollups_manager_own (
    org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms,
    spent_microdollars, spent_tokens, unpriced_requests, last_warned_percent,
    breaker_tripped_at_ms
)
SELECT
    org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms,
    spent_microdollars, spent_tokens, unpriced_requests, last_warned_percent,
    breaker_tripped_at_ms
FROM spend_window_rollups;

DROP TABLE spend_window_rollups;

ALTER TABLE spend_window_rollups_manager_own RENAME TO spend_window_rollups;
