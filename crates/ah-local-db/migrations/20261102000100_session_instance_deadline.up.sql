-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- A session instance ends (specs/Executor-Enrollment.md §3.1.1 "The phased
-- plan", K2, owner decision D5; Batch K2b).
--
-- A session-scoped identity records the hard deadline of its session (Unix
-- seconds): its SVID's `not_after` is the earlier of the ordinary lifetime and
-- this deadline, and no renewal extends past it. NULL for every
-- executor-scoped row and for a session-scoped row that predates the column.
ALTER TABLE issued_svids ADD COLUMN session_deadline INTEGER
    CHECK (session_deadline IS NULL OR scope = 'session');

-- The same deadline on the session's instance lease (Durable-Execution-State-
-- and-HA.md §2): the reaper terminates a `session_instance` lease past it and
-- revokes the session's SVIDs. ISO-8601 UTC text, like `created_at`. NULL on a
-- `managed_executor_host` lease, and on a session instance recorded without
-- one, whose deadline the reaper takes as `created_at` plus the maximum
-- session lifetime.
ALTER TABLE instance_leases ADD COLUMN expires_at TEXT;
