-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261120000400_spend_budget_override_approvals.

ALTER TABLE spend_budget_overrides DROP COLUMN approval_id;
