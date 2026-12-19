-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261207000200_manager_item_dispositions.

ALTER TABLE manager_item_evaluations DROP COLUMN disposition;
