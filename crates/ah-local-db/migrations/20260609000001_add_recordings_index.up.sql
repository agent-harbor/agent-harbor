-- Dev-VM-Sessions M3: recordings_index table.
--
-- Tracks per-session AHR recording state for the
-- `POST /api/v1/sessions/{id}/recording/{append,finalize}` endpoints.
-- Replaces the legacy `events.finalized` sidecar marker with a
-- queryable index row that also stores the server-side high-water-mark
-- (`acknowledged_seq`) used for idempotent diff-recovery on retransmits.
--
-- Lifecycle:
--   - Inserted on the first successful `recording/append` for a session
--     (or pre-registered by tests / lifecycle code).
--   - `acknowledged_seq` is bumped to the max `event_idx` written on
--     every accepted batch.
--   - `finalized` is flipped to 1 by `recording/finalize`; once set,
--     further `recording/append` requests return 409.
--
-- The row is intentionally not tenant-scoped at the DB layer: the
-- handler performs tenant authorization through `SessionStore` before
-- consulting this table. The `session_id` is unique across all tenants
-- (UUID), so a flat PK is sufficient.

CREATE TABLE IF NOT EXISTS recordings_index (
    session_id TEXT PRIMARY KEY,
    events_ahr_path TEXT NOT NULL,
    acknowledged_seq INTEGER NOT NULL DEFAULT 0,
    finalized INTEGER NOT NULL DEFAULT 0,
    final_event_seq INTEGER,
    finalized_at TEXT
);
