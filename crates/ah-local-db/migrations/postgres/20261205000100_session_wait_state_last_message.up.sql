-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The agent's last message of an ended turn (specs/REST-Service/API.md
-- § Inbox, `lastMessage`; specs/WebUI-PRD.md WINBOX-AREQ2: the inbox page's
-- ended-turn card shows it).
--
-- `last_message` is the last message the agent said in the turn the row's
-- ended-turn wait ended (its thinking left out), bounded; NULL for any other
-- wait. The inbox, which reads each session's wait from its row, copies it
-- to the item.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. A build without it writes rows that leave it
-- NULL, and the item then carries no `lastMessage`, as before.

ALTER TABLE session_wait_state ADD COLUMN last_message text;
