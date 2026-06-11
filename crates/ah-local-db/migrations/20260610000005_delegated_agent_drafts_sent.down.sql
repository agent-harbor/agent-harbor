-- Reverse 20260610000005_delegated_agent_drafts_sent: drop the F.10 send
-- columns from the pending-drafts table.
ALTER TABLE delegated_agent_pending_drafts DROP COLUMN adapter_extras;
ALTER TABLE delegated_agent_pending_drafts DROP COLUMN platform_message_id;
ALTER TABLE delegated_agent_pending_drafts DROP COLUMN sent_at;
