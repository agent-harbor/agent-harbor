-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The source of a session's wait (specs/Session-Activity-States.md § The
-- wait state is kept per session; milestone M16).
--
-- `wait_source` is the request of the latest park of the wait the row holds
-- that names one (a stop hook's, a question's, a login's or an approval's),
-- shown as the session's `awaiting_input_source`. The session list and the detail
-- copy it from the row, so they agree on it. `request_id` stays the request
-- an answer to the inbox item resolves, which a login or an approval does
-- not name.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one nullable column. A build without it writes rows that leave it
-- NULL, and a reader falls back to `request_id` for them.

ALTER TABLE session_wait_state ADD COLUMN wait_source TEXT;
