-- Undo the `manager-own` scope kind: its rows go, and the table is rebuilt
-- with the earlier constraint.

CREATE TABLE spend_window_rollups_previous (
    org_id               TEXT NOT NULL,
    scope_kind           TEXT NOT NULL
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org')),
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

INSERT INTO spend_window_rollups_previous
SELECT * FROM spend_window_rollups WHERE scope_kind <> 'manager-own';

DROP TABLE spend_window_rollups;

ALTER TABLE spend_window_rollups_previous RENAME TO spend_window_rollups;
