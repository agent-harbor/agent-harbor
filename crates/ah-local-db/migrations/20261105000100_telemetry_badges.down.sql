-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP TABLE IF EXISTS badge_user_rollups;
DROP TABLE IF EXISTS badge_attributed_prs;
DROP INDEX IF EXISTS idx_badge_attributed_commits_patch;
DROP TABLE IF EXISTS badge_attributed_commits;
DROP TABLE IF EXISTS user_telemetry_badge_configs;
