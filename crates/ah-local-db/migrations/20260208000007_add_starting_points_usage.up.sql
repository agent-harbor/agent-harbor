-- Add usage tracking columns to starting_points table (M19 milestone).
-- These columns support cost-based selection by recording when and how
-- often each starting point is used to launch sessions.
--
-- `last_used_at` is nullable (NULL means the starting point has never been used).
-- `use_count` defaults to 0 for newly created records and for existing rows
-- that predate this migration.
ALTER TABLE starting_points ADD COLUMN last_used_at TEXT;
ALTER TABLE starting_points ADD COLUMN use_count INTEGER NOT NULL DEFAULT 0;
