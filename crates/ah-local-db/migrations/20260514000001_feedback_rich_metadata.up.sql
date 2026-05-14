-- M17 rich feedback metadata.
ALTER TABLE feedback_requests ADD COLUMN attachments TEXT;
ALTER TABLE feedback_requests ADD COLUMN context TEXT;
ALTER TABLE feedback_requests ADD COLUMN session_id TEXT;
ALTER TABLE feedback_requests ADD COLUMN timeout TEXT;
ALTER TABLE feedback_requests ADD COLUMN response_comment TEXT;

CREATE INDEX IF NOT EXISTS idx_feedback_requests_session_id
    ON feedback_requests(session_id);
