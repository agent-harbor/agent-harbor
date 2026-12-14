-- Undo the `manager-own` scope kind: its rows go, and the earlier constraint
-- returns.

DELETE FROM spend_window_rollups WHERE scope_kind = 'manager-own';

ALTER TABLE spend_window_rollups
    DROP CONSTRAINT spend_window_rollups_scope_kind_check;

ALTER TABLE spend_window_rollups
    ADD CONSTRAINT spend_window_rollups_scope_kind_check
        CHECK (scope_kind IN ('branch', 'campaign', 'role', 'department', 'org'));
