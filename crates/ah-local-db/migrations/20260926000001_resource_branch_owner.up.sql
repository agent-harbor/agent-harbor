-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The owning organization of a resource-intent ledger branch
-- (Task-Resource-Management ownership root), mirroring
-- `resource_intents.owner_org_id`.
--
-- NULL marks a local daemon, CLI or deployment-level branch: every plain
-- `ResourceIntentStore` write (ah-cli, the daemon reconciler, the ZFS
-- providers) leaves it NULL, exactly as before. The tenant ledger
-- (`TenantResourceIntentStore`, the REST server's view) and the
-- session-supervision continuation admission (`SessionObligationStore`)
-- stamp their organization, as they already do on `resource_intents`.

ALTER TABLE resource_branches ADD COLUMN owner_org_id TEXT REFERENCES orgs(id);

CREATE INDEX idx_resource_branches_owner_org
    ON resource_branches(owner_org_id);
