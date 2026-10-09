-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Channel symmetry (specs/Communication-Channels.md § "Channel Symmetry"): a
-- feedback request goes back on the channel its task arrived on.
--
-- `tasks.origin` is the channel the task arrived on, as the JSON
-- `ChannelOrigin` the creating surface declared (channel id plus, for a chat
-- channel, the conversation and thread). NULL on tasks created before origins
-- were recorded.
--
-- `feedback_requests.origin` is that origin copied onto the request when the
-- request is created, so delivery reads a stored fact instead of
-- reconstructing it later; `origin_channel` repeats the channel id as a plain
-- column so a surface's feed (`GET /api/v1/feedback-deliveries?channel=`) is
-- an indexed lookup. `channel_delivery` is the JSON `FeedbackChannelDelivery`:
-- served in full or announced with a link, the platform message id, and the
-- retraction made when the request is withdrawn.

ALTER TABLE tasks ADD COLUMN origin TEXT;

ALTER TABLE feedback_requests ADD COLUMN origin TEXT;

ALTER TABLE feedback_requests ADD COLUMN origin_channel TEXT;

ALTER TABLE feedback_requests ADD COLUMN channel_delivery TEXT;

CREATE INDEX idx_feedback_requests_origin_channel
    ON feedback_requests(org_id, origin_channel, created_at);
