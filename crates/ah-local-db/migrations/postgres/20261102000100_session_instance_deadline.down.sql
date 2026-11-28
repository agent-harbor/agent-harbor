-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261102000100_session_instance_deadline. Without the columns no new
-- SVID is capped at its session's deadline and the reaper holds every session
-- instance to its `created_at` plus the maximum session lifetime; an SVID
-- issued before the rollback still expires no later than its recorded
-- deadline, so the rollback needs no guard.

ALTER TABLE instance_leases DROP COLUMN IF EXISTS expires_at;
ALTER TABLE issued_svids
    DROP CONSTRAINT IF EXISTS issued_svids_session_deadline_check,
    DROP COLUMN IF EXISTS session_deadline;
