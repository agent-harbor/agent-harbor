-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The sudo and egress requests a session's broker parked and has not
-- answered (specs/Sandboxing/Sudo-Broker.md § Approval transport;
-- specs/Inbox-Prioritization.md § Inbox Items, `security_approval`).
--
-- `gates` is a JSON array, one object per parked request (gate, request id,
-- summary, when it was parked), from the session's `approval_required` events
-- of category `sudo` or `egress` that no `ah.gate.decided` observation has
-- answered; NULL when there are none. The inbox, which reads each session's
-- wait from its row, lists each as a `security_approval` item beside the
-- session's own wait.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column and an index. A build without the column
-- inserts rows that leave it NULL and updates rows without touching it; a
-- row it updated after a decision keeps the gate until this build writes
-- the row again (the session's next event), unless the session has ended.
--
-- The partial index keeps the inbox's read of the parked requests (the rows
-- that hold any, by organization) off the rest of the table.

ALTER TABLE session_wait_state ADD COLUMN gates text;

CREATE INDEX idx_session_wait_state_gated
    ON session_wait_state (org_id)
    WHERE gates IS NOT NULL;
