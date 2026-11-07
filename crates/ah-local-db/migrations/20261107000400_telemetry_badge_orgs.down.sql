-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261107000400_telemetry_badge_orgs.

DROP TABLE IF EXISTS org_telemetry_badge_settings;
ALTER TABLE user_telemetry_badge_configs DROP COLUMN hidden_org_ids;
ALTER TABLE badge_attributed_prs DROP COLUMN org_id;
ALTER TABLE badge_attributed_commits DROP COLUMN org_id;
