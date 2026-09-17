DROP INDEX IF EXISTS idx_session_events_delivery_operation;
ALTER TABLE session_events DROP COLUMN IF EXISTS delivery_event_index;
ALTER TABLE session_events DROP COLUMN IF EXISTS delivery_operation_id;

DROP INDEX IF EXISTS idx_feedback_delivery_operation;
DROP INDEX IF EXISTS idx_session_suggestions_delivery_operation;
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS delivery_operation_id;
ALTER TABLE session_suggestions DROP COLUMN IF EXISTS delivery_operation_id;

-- These columns are added by this migration only on PostgreSQL; the historical
-- rich-feedback migration was SQLite-only.
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS response_comment;
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS timeout;
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS session_id;
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS context;
ALTER TABLE feedback_requests DROP COLUMN IF EXISTS attachments;

DROP INDEX IF EXISTS idx_session_delivery_claim_deadline;
DROP INDEX IF EXISTS idx_session_delivery_queue;
DROP INDEX IF EXISTS idx_session_delivery_source;
DROP TABLE IF EXISTS session_delivery_operations;
DROP INDEX IF EXISTS idx_sessions_id_org_delivery;
