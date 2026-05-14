DROP INDEX IF EXISTS idx_feedback_requests_session_id;

ALTER TABLE feedback_requests DROP COLUMN response_comment;
ALTER TABLE feedback_requests DROP COLUMN timeout;
ALTER TABLE feedback_requests DROP COLUMN session_id;
ALTER TABLE feedback_requests DROP COLUMN context;
ALTER TABLE feedback_requests DROP COLUMN attachments;
