-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Related options in feedback requests (specs/Agent-Feedback.md § "Related
-- options").
--
-- `questions` is the JSON array of up to four `FeedbackQuestion`s an `options`
-- request asks together, whose options may require choices in other questions.
-- The server checks every response against those requirements, so the questions
-- are kept on the request they belong to. NULL on every other request.

ALTER TABLE feedback_requests ADD COLUMN questions TEXT;
