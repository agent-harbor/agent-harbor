-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Durable session-input inbox and delivery-operation journal.  Input is
-- committed here before any launcher/ACP side effect.  The claimed state is
-- safe to lease-recover because no transport write has started; an expired
-- in_flight claim is instead quarantined as uncertain and is never blindly
-- retried.  acknowledged rows can be finalized after a server restart without
-- repeating transport.

-- The composite key is an integrity boundary, not merely an enqueue lookup
-- optimization. Without it a tenant-authorized insert could attach its own
-- `org_id` to a guessed session id in another organization and rely on the
-- cross-org worker to deliver the prompt there.
CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_id_org_delivery
    ON sessions(id, org_id);

CREATE TABLE IF NOT EXISTS session_delivery_operations (
    operation_id           TEXT NOT NULL PRIMARY KEY,
    session_id             TEXT NOT NULL,
    org_id                 TEXT NOT NULL,
    delivery_sequence      INTEGER NOT NULL,
    source_kind            TEXT NOT NULL
        CHECK (source_kind IN ('direct', 'suggestion', 'feedback')),
    source_id              TEXT,
    message                TEXT NOT NULL,
    idempotency_key        TEXT NOT NULL,
    enqueued_status        TEXT,
    events_json            TEXT NOT NULL,
    completion_json        TEXT NOT NULL,
    state                  TEXT NOT NULL
        CHECK (state IN ('pending', 'claimed', 'in_flight', 'acknowledged',
                         'uncertain', 'delivered', 'rejected', 'reconciled')),
    claim_owner            TEXT,
    claim_deadline         TEXT,
    attempt                INTEGER NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    transport_acked_at     TEXT,
    last_error             TEXT,
    reconciliation_outcome TEXT
        CHECK (reconciliation_outcome IS NULL OR
               reconciliation_outcome IN ('delivered', 'not_delivered')),
    projection_completed_at TEXT,
    created_at             TEXT NOT NULL,
    updated_at             TEXT NOT NULL,
    UNIQUE(session_id, delivery_sequence),
    FOREIGN KEY(session_id, org_id) REFERENCES sessions(id, org_id) ON DELETE CASCADE,
    CHECK (delivery_sequence > 0),
    CHECK ((source_kind = 'direct' AND source_id IS NULL) OR
           (source_kind IN ('suggestion', 'feedback') AND source_id IS NOT NULL))
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_session_delivery_source
    ON session_delivery_operations(org_id, source_kind, source_id)
    WHERE source_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_session_delivery_queue
    ON session_delivery_operations(session_id, state, delivery_sequence);
CREATE INDEX IF NOT EXISTS idx_session_delivery_claim_deadline
    ON session_delivery_operations(state, claim_deadline);

-- These pointers reserve a pending approval/answer for exactly one durable
-- operation without lying that the source object itself is already decided.
ALTER TABLE session_suggestions ADD COLUMN delivery_operation_id TEXT;
ALTER TABLE feedback_requests ADD COLUMN delivery_operation_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_session_suggestions_delivery_operation
    ON session_suggestions(delivery_operation_id)
    WHERE delivery_operation_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_feedback_delivery_operation
    ON feedback_requests(delivery_operation_id)
    WHERE delivery_operation_id IS NOT NULL;

-- Delivery finalization inserts canonical history and the terminal operation
-- transition in one transaction.  The stable event index makes that projection
-- idempotent across finalize retries.
ALTER TABLE session_events ADD COLUMN delivery_operation_id TEXT;
ALTER TABLE session_events ADD COLUMN delivery_event_index INTEGER;
CREATE UNIQUE INDEX IF NOT EXISTS idx_session_events_delivery_operation
    ON session_events(delivery_operation_id, delivery_event_index)
    WHERE delivery_operation_id IS NOT NULL;
