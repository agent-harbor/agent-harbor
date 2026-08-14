-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_resource_intents_owner_org;
ALTER TABLE resource_intents DROP COLUMN IF EXISTS owner_org_id;
