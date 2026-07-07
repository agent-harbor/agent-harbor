-- Add usage tracking columns to starting_points table (M19 milestone).
ALTER TABLE starting_points ADD COLUMN IF NOT EXISTS last_used_at TEXT;
ALTER TABLE starting_points ADD COLUMN IF NOT EXISTS use_count BIGINT NOT NULL DEFAULT 0;
