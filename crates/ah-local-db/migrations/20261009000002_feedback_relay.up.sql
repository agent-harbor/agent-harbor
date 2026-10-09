-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Feedback relay across a provider-native hand-off
-- (specs/Communication-Channels.md § "Channel Symmetry" → "Hand-off to another
-- Agent Harbor server").
--
-- When a task is handed off to another full Agent Harbor server, its agent
-- raises feedback requests on THAT server, which does not have the channels
-- the user started from. The originating server mirrors each such request onto
-- its own task and delivers it on the task's origin channel.
--
-- `relayed_from` is the JSON `RelayedFeedback` naming the request the mirror
-- stands for: the remote server's REST base URL, its task id and its feedback
-- request id. Answers given on the mirror are forwarded there, and content is
-- read from there. NULL on every request raised on this server.
--
-- `relay_key` repeats that identity as one string so mirroring is idempotent:
-- the unique index makes a second mirror of the same remote request
-- impossible, whichever monitor got there first.

ALTER TABLE feedback_requests ADD COLUMN relayed_from TEXT;

ALTER TABLE feedback_requests ADD COLUMN relay_key TEXT;

CREATE UNIQUE INDEX idx_feedback_requests_relay_key
    ON feedback_requests(org_id, relay_key);
