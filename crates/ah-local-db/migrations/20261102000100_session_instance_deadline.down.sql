-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Without the columns no new SVID is capped at its session's deadline and the
-- reaper holds every session instance to its `created_at` plus the maximum
-- session lifetime; an SVID issued before the rollback still expires no later
-- than its recorded deadline. Nothing live depends on the columns to stay
-- safe, so the rollback needs no guard.
ALTER TABLE instance_leases DROP COLUMN expires_at;
ALTER TABLE issued_svids DROP COLUMN session_deadline;
