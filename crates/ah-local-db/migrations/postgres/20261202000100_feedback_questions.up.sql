-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Related options in feedback requests. Mirrors the SQLite migration of the
-- same version, which explains the column.
--
-- Nothing here reads or rewrites existing rows: no request created before this
-- migration asked related questions, which is what NULL records.

ALTER TABLE feedback_requests ADD COLUMN questions jsonb;
