-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A Manager's reframed question names the waiting item it stands in for
-- (specs/Manager-Agent.md § A sub-agent's question, FM-AREQ55;
-- specs/REST-Service/API.md § Feedback, `reframes`).
--
-- `reframes` is the JSON `FeedbackReframes` (`inboxItemId`, `sessionId`,
-- `requestId`): the waiting item the Manager's question stands in for, as the
-- Manager sent it. The server stores it only when that item is waiting in the
-- request's organization's inbox, and writes it in the statement that creates
-- the request.
-- NULL on every request that reframes nothing, which is every request
-- created before this migration.

ALTER TABLE feedback_requests ADD COLUMN reframes TEXT;
