-- The Manager's own budget (`specs/Spend-Circuit-Breakers.md` § "The
-- Manager's own budget", q9, approved 2026-12-14): the `manager-own` scope kind
-- in the calendar-window rollups. `spend_budget_overrides` keeps its
-- constraint, since nothing approves a top-up of that budget.

ALTER TABLE spend_window_rollups
    DROP CONSTRAINT spend_window_rollups_scope_kind_check;

ALTER TABLE spend_window_rollups
    ADD CONSTRAINT spend_window_rollups_scope_kind_check
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org', 'manager-own'));
