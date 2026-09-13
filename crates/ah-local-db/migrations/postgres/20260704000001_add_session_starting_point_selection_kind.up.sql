-- Persist the selected starting-point mode separately from base_snapshot_id.
--
-- `base_snapshot_id` can also point at ordinary AgentHarborFS snapshots, so a
-- filesystem starting point with no artifact identity or fallback reason needs
-- an explicit discriminator to survive a cold process restart.
ALTER TABLE sessions ADD COLUMN IF NOT EXISTS starting_point_selection_kind TEXT;
