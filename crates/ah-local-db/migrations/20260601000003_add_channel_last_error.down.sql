-- SQLite does not support DROP COLUMN before 3.35.  Tests open a fresh
-- in-memory database per run so the down migration is best-effort: if the
-- backend supports DROP COLUMN, undo the M3 add.  Otherwise this no-ops.
ALTER TABLE channels DROP COLUMN last_error_at;
ALTER TABLE channels DROP COLUMN last_error;
