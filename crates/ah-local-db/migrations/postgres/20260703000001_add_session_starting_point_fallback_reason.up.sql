-- Human-readable reason captured when starting-point launch falls back from
-- image-backed artifacts to repository-branch or filesystem-snapshot launch.
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS starting_point_fallback_reason TEXT;
