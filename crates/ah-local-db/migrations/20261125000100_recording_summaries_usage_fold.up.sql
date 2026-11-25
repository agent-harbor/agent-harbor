-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A session's list cost, kept as its recording is folded
-- (milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org HHP-M2 L1),
-- so a list reads it instead of decoding every listed session's history.
--
-- `usage_fold`: the JSON of the session's usage totals (API-equivalent and
-- real USD, the requests without a real figure, the requests and gap markers
-- counted) and the recording position they were folded to (file identity and
-- offset). Written with every fold of the row. A value whose position is not
-- the row's is behind: the last one known.
--
-- `usage_window`: the JSON of the most recent request ids counted, each with
-- what it added to the totals, so a fold that resumes after a restart still
-- counts a retransmitted request once, and a better record of it in its place.
-- Written only by a fold that counted a usage record (it changes only then),
-- so it is always at the same position as `usage_fold`.
--
-- NULL until the maintainer folds the recording's usage. Not part of
-- fold_state, whose shape is pinned to the fold version: a new fold version
-- would fold every recording again from its start.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two nullable columns. A build before this migration does not read
-- them, and its upserts leave them as they were, at the position of the fold
-- that wrote them, so a newer build sees they are behind.

ALTER TABLE recording_summaries ADD COLUMN usage_fold TEXT;
ALTER TABLE recording_summaries ADD COLUMN usage_window TEXT;
