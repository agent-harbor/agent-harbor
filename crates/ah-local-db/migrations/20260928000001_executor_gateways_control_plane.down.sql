-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20260928000001_executor_gateways_control_plane: restores the two
-- nullable columns and the tenant index. The dropped values are not
-- recoverable.

ALTER TABLE executor_gateways ADD COLUMN org_id TEXT;

ALTER TABLE executor_gateways ADD COLUMN team_id TEXT;

CREATE INDEX idx_executor_gateways_tenant
    ON executor_gateways(org_id, executor_id);
