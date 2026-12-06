-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A Manager's reframed question names the waiting item it stands in for.
-- Mirrors the SQLite migration of the same version, which explains the
-- column.
--
-- Nothing here reads or rewrites existing rows: the relation is under FORCE
-- ROW LEVEL SECURITY on a converged hosted database, and no request created
-- before this migration reframes an item, which is what NULL records.

ALTER TABLE feedback_requests ADD COLUMN reframes jsonb;
