-- Delegated Agent Layer F.10: track send-on-approve completion on a draft.
--
-- The F.9 schema (20260610000003) carries a draft through approve / reject /
-- edit-then-send transitions, but the moment of actual delivery via the
-- AMPA install lives in F.10.  Once the dispatcher's
-- `OutboundDispatcher::send_for_draft` returns Ok, the row is updated with
-- the adapter receipt fields so log readers can correlate the draft to the
-- platform-side message.
--
-- - `sent_at`             RFC3339 timestamp the adapter committed delivery.
-- - `platform_message_id` Adapter-assigned id (status id, toot id, slack ts, ...).
-- - `adapter_extras`      JSON blob carrying adapter-specific receipt fields.
--
-- All three columns are nullable: pre-F.10 rows and any draft that never
-- transitions through `send_for_draft` (rejected, expired, or still
-- pending) leave them NULL.

ALTER TABLE delegated_agent_pending_drafts ADD COLUMN sent_at TEXT;
ALTER TABLE delegated_agent_pending_drafts ADD COLUMN platform_message_id TEXT;
ALTER TABLE delegated_agent_pending_drafts ADD COLUMN adapter_extras BLOB;
