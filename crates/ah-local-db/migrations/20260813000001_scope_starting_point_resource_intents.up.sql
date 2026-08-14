-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Bind starting-point resource candidates to the organization that is
-- authorized to publish their metadata. Existing process-owned resource
-- intents remain unscoped for backward compatibility; the starting-point
-- publication API requires this column to be non-NULL and exact.

ALTER TABLE resource_intents ADD COLUMN owner_org_id TEXT REFERENCES orgs(id);

CREATE INDEX IF NOT EXISTS idx_resource_intents_owner_org
    ON resource_intents(owner_org_id);
