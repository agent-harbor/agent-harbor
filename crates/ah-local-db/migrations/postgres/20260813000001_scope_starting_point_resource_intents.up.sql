-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- PostgreSQL copy of the organization-scoped starting-point candidate
-- ownership migration.

ALTER TABLE resource_intents
    ADD COLUMN IF NOT EXISTS owner_org_id UUID REFERENCES orgs(id);

CREATE INDEX IF NOT EXISTS idx_resource_intents_owner_org
    ON resource_intents(owner_org_id);
