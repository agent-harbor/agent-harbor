-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The commands a session's agent handed to a person and that are still with
-- the person (specs/REST-Service/API.md § Inbox, `interactive_command`;
-- specs/Agent-Anti-Halting.md AAH-AREQ5).
--
-- `commands` is a JSON array, one object per command (its id, command line,
-- classification, reason, last output lines, PTY path, and when it was handed
-- over), from the session's `command_handed_to_person` events that no
-- `command_returned` has answered; NULL when there are none. The inbox,
-- which reads each session's wait from its row, lists each as an
-- `interactive_command` item beside the session's own wait.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column and an index. A build without the column
-- inserts rows that leave it NULL and updates rows without touching it; a
-- row it updated after a command came back keeps the item until this build
-- writes the row again (the session's next event), unless the session has
-- ended.
--
-- The partial index keeps the inbox's read of the handed-over commands (the
-- rows that hold any, by organization) off the rest of the table.

ALTER TABLE session_wait_state ADD COLUMN commands TEXT;

CREATE INDEX idx_session_wait_state_commanded
    ON session_wait_state (org_id)
    WHERE commands IS NOT NULL;
