-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- What the Manager did with a waiting item. Mirrors the SQLite migration of
-- the same version, which explains the column. `text`, as the table's
-- `evaluated_deadlines`, which the `Any` driver reads as a string.
--
-- Nothing here reads or rewrites existing rows: no row written before this
-- migration records a disposition, which is what NULL records.

ALTER TABLE manager_item_evaluations ADD COLUMN disposition text;
