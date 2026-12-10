-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The durable database-restore barrier
-- (specs/Durable-Execution-State-and-HA.md § 3, "The barrier row and its
-- lifecycle"; plan milestone M20 of
-- milestones/Durable-Execution-State-and-HA.milestones.org).
--
-- One row per restore, written by the restore tooling
-- (`ah server restore-barrier raise`) before any replica serves. The barrier
-- is closed while any row has no approved_at: every worker that would delete
-- or stop a provider resource reads it in the same transaction as its claim
-- and makes no destructive call while it is closed. The reconciler's
-- singleton holder records each account's inventory progress
-- (inventory_progress, a JSON object keyed by account/region) and sets
-- reconciled_at when every account is inventoried; the operator's approval
-- (`ah server restore-barrier approve`) is refused until then, and sets
-- approved_by, approved_at and advances deletion_enabled.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md rule 8):
-- a new table no earlier build reads.
CREATE TABLE restore_barriers (
    restore_id TEXT PRIMARY KEY,
    restored_horizon TEXT NOT NULL,
    raised_at TEXT NOT NULL,
    inventory_progress TEXT NOT NULL DEFAULT '{}',
    reconciled_at TEXT,
    approved_by TEXT,
    approval_note TEXT,
    approved_at TEXT,
    deletion_enabled INTEGER NOT NULL DEFAULT 0
);
