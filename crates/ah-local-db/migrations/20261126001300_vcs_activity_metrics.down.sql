-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261126001300_vcs_activity_metrics. The commit cache and the last
-- report are forgotten; the next pass reads every commit again.

DROP TABLE IF EXISTS vcs_activity_reports;

DROP INDEX IF EXISTS idx_vcs_activity_commits_horizon;

DROP TABLE IF EXISTS vcs_activity_commits;
