-- SQLite already stores the legacy task/session fields using the portable
-- representations expected by sqlx::Any. Keep the migration version aligned
-- with PostgreSQL, where the corresponding migration normalizes older native
-- column types.
SELECT 1;
