-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261125005000_recording_summaries_usage_fold.

ALTER TABLE recording_summaries DROP COLUMN usage_window;
ALTER TABLE recording_summaries DROP COLUMN usage_fold;
