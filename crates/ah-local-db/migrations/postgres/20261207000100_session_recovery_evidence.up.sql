-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The recovery-evidence ledger of a supervised session
-- (specs/Agent-Session-Supervision.md §5 "Persistence" and "Transition and
-- fork evidence"; milestone M3, deliverable 1).
--
-- * `session_recovery_evidence` holds every `RecoveryEvidence` the
--   supervisor acts on, as its own record of the session, stored before the
--   action it selects: its class, the execution epoch (generation) it is
--   about, its source, and the evidence itself (`evidence_json`, which names
--   the identities it is about). `record_sequence` orders a session's
--   records from 1. The table is append-only: `SessionObligationStore` has
--   no update or delete, replays the same record under the same identity
--   and refuses another record under it. A refusing trigger is not used,
--   because the range check admits no trigger that raises.
-- * `session_recovery_attempts.evidence_record_id` names the record a
--   persisted recovery instruction refers to, so the instruction is not the
--   only copy of its evidence.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table and a nullable column. An older build neither reads
-- nor writes either, and its attempt rows keep a NULL reference.

CREATE TABLE session_recovery_evidence (
    org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    session_id text NOT NULL,
    evidence_record_id text NOT NULL,
    record_sequence bigint NOT NULL CHECK (record_sequence > 0),
    evidence_class text NOT NULL,
    execution_epoch bigint NOT NULL CHECK (execution_epoch >= 0),
    source text NOT NULL,
    evidence_json text NOT NULL,
    recorded_at text NOT NULL,
    PRIMARY KEY (org_id, session_id, evidence_record_id),
    UNIQUE (org_id, session_id, record_sequence)
);

ALTER TABLE session_recovery_attempts ADD COLUMN evidence_record_id text;
