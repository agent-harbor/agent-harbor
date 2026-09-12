-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL twin of the focused durable session-input operation journal.

-- The SQLite schema gained the rich feedback fields in 20260514000001, but
-- that migration had no PostgreSQL twin. Durable Manager-answer delivery uses
-- those fields through the shared FeedbackRequestStore, so converge existing
-- PostgreSQL installations here before adding the operation reference.
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS attachments JSONB;
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS context JSONB;
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS session_id TEXT;
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS timeout TEXT;
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS response_comment TEXT;

-- Prevent a tenant-owned inbox row from naming a session in another
-- organization and being consumed by the cross-org materializer.
CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_id_org_delivery
    ON sessions(id, org_id);

CREATE TABLE IF NOT EXISTS session_delivery_operations (
    operation_id           TEXT NOT NULL PRIMARY KEY,
    session_id             TEXT NOT NULL,
    org_id                 TEXT NOT NULL,
    -- Product-side organization ids are portable TEXT while the historical
    -- hosted `sessions.org_id` is UUID. This generated key permits a real
    -- composite foreign key without changing the public/store representation.
    session_org_id         UUID GENERATED ALWAYS AS (org_id::UUID) STORED,
    delivery_sequence      BIGINT NOT NULL,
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
    attempt                BIGINT NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    transport_acked_at     TEXT,
    last_error             TEXT,
    reconciliation_outcome TEXT
        CHECK (reconciliation_outcome IS NULL OR
               reconciliation_outcome IN ('delivered', 'not_delivered')),
    projection_completed_at TEXT,
    created_at             TEXT NOT NULL,
    updated_at             TEXT NOT NULL,
    UNIQUE(session_id, delivery_sequence),
    FOREIGN KEY(session_id, session_org_id) REFERENCES sessions(id, org_id) ON DELETE CASCADE,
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

ALTER TABLE session_suggestions ADD COLUMN IF NOT EXISTS delivery_operation_id TEXT;
ALTER TABLE feedback_requests ADD COLUMN IF NOT EXISTS delivery_operation_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_session_suggestions_delivery_operation
    ON session_suggestions(delivery_operation_id)
    WHERE delivery_operation_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_feedback_delivery_operation
    ON feedback_requests(delivery_operation_id)
    WHERE delivery_operation_id IS NOT NULL;

ALTER TABLE session_events ADD COLUMN IF NOT EXISTS delivery_operation_id TEXT;
ALTER TABLE session_events ADD COLUMN IF NOT EXISTS delivery_event_index BIGINT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_session_events_delivery_operation
    ON session_events(delivery_operation_id, delivery_event_index)
    WHERE delivery_operation_id IS NOT NULL;
