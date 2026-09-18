-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Drop only the conservative legacy projections this migration creates.
-- `launch_surface_id` is the discriminator the backfill writes, and managed
-- obligations admitted by the daemon never use it.
DELETE FROM session_obligations
WHERE launch_surface_id = 'legacy_session_projection';
