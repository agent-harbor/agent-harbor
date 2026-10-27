-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The fallback exercise's bookkeeping (specs/Account-Limits-Dashboard.md
-- § Collector health, "Fallback exercise"; milestone AL23 of
-- milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
--
-- With a configured probability, a successful scheduled refresh also runs one
-- lower-ranked fallback collector for the same account and compares the two
-- readings; the fallback's reading is then discarded. The fallback's row
-- records the outcome:
--
-- * last_exercise_outcome: `agree` or `disagree`; NULL until an exercise of
--   the collector read an answer.
-- * last_exercise_at_ms: when the collector was last exercised, whatever the
--   outcome (the least recently exercised candidate runs next).
-- * exercise_disagreements: consecutive disagreements; an agreement resets
--   it. At three the dashboard shows "disagrees with <primary collector>".
-- * last_exercise_primary: the collector id whose reading the last exercise
--   was compared with.
ALTER TABLE account_limit_collector_state ADD COLUMN last_exercise_outcome TEXT;
ALTER TABLE account_limit_collector_state ADD COLUMN last_exercise_at_ms INTEGER;
ALTER TABLE account_limit_collector_state ADD COLUMN exercise_disagreements INTEGER NOT NULL DEFAULT 0;
ALTER TABLE account_limit_collector_state ADD COLUMN last_exercise_primary TEXT;
