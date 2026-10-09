-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Speculative exploration of a pending feedback request's answers
-- (specs/Agent-Feedback.md § "Speculative exploration").
--
-- `exploration` is the JSON `FeedbackExploration`: the candidate answers being
-- researched while the user thinks, the session exploring each, the bound on
-- concurrent speculative sessions, and what the answer did to each direction
-- (kept or pruned). It lives on the request rather than being inferred from
-- which sessions are running because pruning cancels sessions and deletes
-- their rows: the request is the only record left that says which direction
-- was explored and by whom. NULL when nothing is explored.

ALTER TABLE feedback_requests ADD COLUMN exploration TEXT;
