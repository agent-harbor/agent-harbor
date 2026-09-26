-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The owning organization of a resource-intent ledger branch
-- (Task-Resource-Management ownership root), mirroring
-- `resource_intents.owner_org_id`.
--
-- NULL marks a local daemon, CLI or deployment-level branch; the hosted
-- tenant ledger (`TenantResourceIntentStore`) and the session-supervision
-- continuation admission (`SessionObligationStore`) stamp the requesting
-- organization inside its signed tenant transaction. `ah-migrate` keys the
-- relation's forced tenant row-level security on this column, so a NULL-owner
-- row matches no signed organization.
--
-- Nothing here reads or rewrites existing rows: on a converged hosted database
-- `resource_intents` is under FORCE ROW LEVEL SECURITY, which binds the
-- non-superuser migration owner too, so any data backfill belongs to
-- `ah-migrate`'s policy convergence (see `crates/ah-migrate/src/lib.rs`).

ALTER TABLE resource_branches ADD COLUMN owner_org_id uuid;

ALTER TABLE ONLY resource_branches
    ADD CONSTRAINT resource_branches_owner_org_id_fkey FOREIGN KEY (owner_org_id) REFERENCES orgs(id);

CREATE INDEX idx_resource_branches_owner_org ON resource_branches USING btree (owner_org_id);
