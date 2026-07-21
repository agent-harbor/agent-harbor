-- These tables originated in older SQLite-only migrations. The matching up
-- migration is deliberately a no-op on an upgraded SQLite database, so its
-- rollback must not remove schema or enrollment history owned by those older
-- versions.
SELECT 1;
