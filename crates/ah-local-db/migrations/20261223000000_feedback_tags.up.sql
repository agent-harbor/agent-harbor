-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A feedback request carries free-form tags that agents set when they create
-- it and change at any time (specs/Agent-Feedback.md § Tags, AFB-REQ8).
--
-- `tags` is the JSON array of the request's tags, as the server normalized
-- them (trimmed, no control characters, at most 128 bytes each, duplicates
-- compared ignoring case dropped, at most 32). Every request created before
-- this migration has none, which `'[]'` records.

ALTER TABLE feedback_requests ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';
