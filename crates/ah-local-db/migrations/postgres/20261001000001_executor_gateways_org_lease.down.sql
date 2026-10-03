-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261001000001_executor_gateways_org_lease: the ownership lease is
-- keyed by executor id alone again.
--
-- The key is swapped first, in one statement. It fails, and changes nothing,
-- while two organizations hold a lease on one executor id: the older key
-- cannot represent that, and the statement never picks which organization's
-- lease to end. A lease outlives its connection by at most its time to live,
-- so an operator stops one organization's executor, deletes its lapsed row
-- (as the executor gateway, whose policy on the relation is the only one that
-- admits a write) and runs the revert again.
--
-- `ah_tenant_isolation`, the forced tenant floor's policy that `ah-migrate`
-- converges on this relation, is the only catalog object that depends on
-- `org_id`, so it is dropped before the column. The rest of the converged
-- posture stays: the presence resolver's body still names `org_id` (a SQL
-- function body records no column dependency), so hosted presence reads fail
-- until a binary from before this migration converges its own posture, which
-- replaces the resolver and every policy and grant on the relation.

ALTER TABLE ONLY executor_gateways
    DROP CONSTRAINT executor_gateways_pkey,
    ADD CONSTRAINT executor_gateways_pkey PRIMARY KEY (executor_id);

DROP POLICY IF EXISTS ah_tenant_isolation ON executor_gateways;

ALTER TABLE executor_gateways DROP COLUMN org_id;
