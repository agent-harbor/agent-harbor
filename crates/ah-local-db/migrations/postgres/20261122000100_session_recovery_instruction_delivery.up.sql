-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Recovery instruction persistence, at-most-once consumption and replacement
-- fencing on the recovery attempt ledger
-- (specs/Agent-Session-Supervision.md §5 SS-12 and §8 SS-14; milestone M3).
--
-- * `instruction_json` is the generation's `RecoveryInstruction`, persisted
--   and system-attributed with its attempt before anything is delivered.
--   `instruction_id` already names it. A generation has at most one
--   attempt (the existing unique key on the session, epoch and attempt
--   number, both advanced by each claim), and the store refuses a second
--   row with the same instruction id. The index below is a lookup index
--   only: rule 8 admits no new unique index on an existing table.
-- * `instruction_delivery` is what became of it: persisted, consumed (the
--   generation's one compare-and-swap that grants sending), delivered,
--   ambiguous or cancelled. `instruction_delivery_evidence_json` is the
--   evidence that resolved a consumed instruction.
-- * `replacement_fence_id` and `replacement_fenced_at` record the durable
--   stop intent for a replacement the attempt launched. A terminal commit
--   requires it for every launched replacement and names it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): nullable columns, a check that only the new column's non-null
-- values meet, and a non-unique index. An older build neither reads nor
-- writes the columns, and its rows have no instruction content.

ALTER TABLE session_recovery_attempts ADD COLUMN instruction_json text;
ALTER TABLE session_recovery_attempts ADD COLUMN instruction_delivery text
    CHECK (instruction_delivery IS NULL OR instruction_delivery IN
        ('persisted', 'consumed', 'delivered', 'ambiguous', 'cancelled'));
ALTER TABLE session_recovery_attempts ADD COLUMN instruction_delivery_evidence_json text;
ALTER TABLE session_recovery_attempts ADD COLUMN replacement_fence_id text;
ALTER TABLE session_recovery_attempts ADD COLUMN replacement_fenced_at text;

CREATE INDEX idx_session_recovery_attempts_instruction
    ON session_recovery_attempts(org_id, instruction_id);
