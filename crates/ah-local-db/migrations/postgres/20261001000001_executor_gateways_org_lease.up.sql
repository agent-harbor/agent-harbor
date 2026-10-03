-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The executor-gateway ownership lease is keyed by organization too
-- (Durable-Execution-State-and-HA.md §4, "Executor-connection ownership").
--
-- An executor id is not unique across organizations: an attested executor id
-- is the cloud instance id, and an instance re-enrolled into another
-- organization keeps it. With one row per executor id, a second
-- organization's executor connecting to the same gateway re-took the row at a
-- higher epoch, so the first organization's next renewal was fenced out and
-- its connection closed; on another gateway the second was refused until the
-- first lease lapsed. A lease is now one row per cell, executor id and
-- organization: each organization's executor holds its own lease and epoch.
--
-- `org_id` is the organization the connection's validated SVID authorizes:
-- the gateway copies `issued_svids.tenant` of the exact serial it validated at
-- the mTLS handshake, never the cleartext `Hello` claim. It is `text NOT NULL`,
-- the type of that authority and of `commands.org_id`, which the gateway's
-- command claim compares with the connection's organization. Like those two
-- columns it has no foreign key: a lease is a short-lived control-plane row
-- whose authority is the issuance record, and the gateway re-validates the
-- serial on every renewal, so an organization whose SVIDs are gone keeps no
-- live lease.
--
-- Existing rows: a row whose `svid_serial` names an issuance of its own
-- executor takes that issuance's tenant, so a lease a live gateway holds
-- keeps its owner, deadline and epoch through the upgrade, and its gateway
-- keeps renewing it. Every other row has no organization to be keyed by and
-- holds no live connection: a released lease (release clears the serial), or
-- one bound to a serial the issuance store does not know. Those rows are
-- deleted; the next claim for the executor creates its organization's row.
--
-- A converged hosted database forces row-level security on both relations,
-- the owner included, and the migration login matches none of their policies
-- (nor may it evaluate the tenant policy's `current_org_id()`). So the
-- backfill lifts FORCE on both and restores it, where it was set, within this
-- statement; the runner applies a migration in one transaction, so no other
-- session observes the relaxed state.

DO $ah_executor_gateways_org_lease$
DECLARE
    gateways_forced boolean;
    svids_forced boolean;
BEGIN
    SELECT relforcerowsecurity INTO gateways_forced
      FROM pg_catalog.pg_class WHERE oid = 'executor_gateways'::regclass;
    SELECT relforcerowsecurity INTO svids_forced
      FROM pg_catalog.pg_class WHERE oid = 'issued_svids'::regclass;
    ALTER TABLE executor_gateways NO FORCE ROW LEVEL SECURITY;
    ALTER TABLE issued_svids NO FORCE ROW LEVEL SECURITY;

    ALTER TABLE executor_gateways ADD COLUMN org_id text;
    UPDATE executor_gateways AS gateway
       SET org_id = svid.tenant
      FROM issued_svids AS svid
     WHERE svid.serial_hex = gateway.svid_serial
       AND svid.vm_id = gateway.executor_id;
    DELETE FROM executor_gateways WHERE org_id IS NULL;
    ALTER TABLE executor_gateways ALTER COLUMN org_id SET NOT NULL;
    ALTER TABLE ONLY executor_gateways
        DROP CONSTRAINT executor_gateways_pkey,
        ADD CONSTRAINT executor_gateways_pkey PRIMARY KEY (cell_id, executor_id, org_id);

    IF gateways_forced THEN
        ALTER TABLE executor_gateways FORCE ROW LEVEL SECURITY;
    END IF;
    IF svids_forced THEN
        ALTER TABLE issued_svids FORCE ROW LEVEL SECURITY;
    END IF;
END
$ah_executor_gateways_org_lease$;
