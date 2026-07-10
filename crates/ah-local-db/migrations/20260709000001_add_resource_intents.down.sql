-- Copyright 2025 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_resource_intents_provider;
DROP INDEX IF EXISTS idx_resource_intents_state;
DROP INDEX IF EXISTS idx_resource_intents_branch;
DROP TABLE IF EXISTS resource_intents;
DROP TABLE IF EXISTS resource_branches;
