---
title: Hosted Tenant Isolation
status: Draft
last_updated: 2026-12-10
---

# Hosted Tenant Isolation

## Summary

In hosted multi-tenant mode every server replica, background worker and
executor gateway shares one PostgreSQL database. The organization is the
isolation boundary, and the database enforces it: every relation that holds
tenant rows is under **forced row-level security** keyed on its tenant column,
and each database principal holds exactly the privileges its accessors need.

☐ An operator requirement of 2026-11-17 replaces the shared database with
one PostgreSQL database per tenant. It is not implemented. See
[One PostgreSQL database per tenant](#-planned-one-postgresql-database-per-tenant)
for the requirement and for every point where it conflicts with the design
below.

This spec is the **tenant isolation registry** for the whole hosted catalog. For
every relation that carries a tenant column it states the column, the class,
the privileges of each serving principal, the extra policies and the SECURITY
DEFINER resolvers. It also states how that posture is converged, how it is
checked at boot and in tests, and which relations are still open gaps.

It does not restate what the platform specs own. The role model, the
HMAC-signed org context (`ah_security.set_org_context` /
`ah_security.current_org_id()`), the `ah_tenant_isolation` policy pattern and
the platform's own registry are specified in
[Platform-Commercial.md §7 "Tenant Isolation"](../platform/specs/Platform-Commercial.md#tenant-isolation-defense-in-depth-all-planes)
and in the `SECURITY_SCOPED_TABLES` registry of
[Platform-Threat-Model.md](../platform/specs/Platform-Threat-Model.md). The
deployment logins and their environment variables are in
[PostgreSQL-Deployment.md](../docs/PostgreSQL-Deployment.md). Remaining work is
tracked in
[Hosted-Tenant-Isolation.milestones.org](../milestones/Hosted-Tenant-Isolation.milestones.org).

## What counts as a tenant table

A relation in the hosted `public` schema is **tenant-scoped** when it has a
column named `org_id`, `owner_org_id`, `tenant_id` or `tenant`. This is the
predicate of the catalog guardrail (`TENANT_SCOPE_COLUMNS` in
`platform/crates/ah-migrate-hosted/tests/migration_pg.rs`). `tenant` is included because
`issued_svids` names its tenant column that way.

The rule, first stated in
[State-Persistence.md](State-Persistence.md#schema-ownership-index), is:

- every tenant-scoped relation is either under the forced tenant floor
  ([below](#the-forced-tenant-floor)) or explicitly reviewed as unreachable by
  the request login ([class N](#classes));
- a new tenant-scoped relation cannot ship without its convergence, a boot
  posture check, its guardrail classification and a cross-tenant negative test
  through the real request login;
- a tenant-scoped relation that is in neither state fails the hosted boot. The
  catalog-wide half of that last rule is not implemented yet; see
  [Enforcement gaps](#enforcement-gaps).

A column name is a trigger for review, not a classification. Relations scoped
by a parent id only (`session_events`, `event_append_log`, `recordings_index`,
…) or by user (`grants`, `passkey_authz_consent_challenges`, …) are outside
this predicate. The platform registry classifies the user- and grant-scoped
ones by declared `scope_kind`.

## Principals

| Role                         | Login           | Parent      | Used by                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ---------------------------- | --------------- | ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah_request`                 | yes             | none        | The serving pool of `ah-rest-server`, the platform router and `ah-admin-api`. It reaches tenant rows only inside a signed org transaction (`Database::begin_tenant_tx`, platform `security::begin_org_tx`), and user-scoped rows only inside a transaction signed for their user (platform `security::set_user_context`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `ah_worker`                  | yes             | none        | Platform background workers. Its authority is the platform worker registries: 19 cross-org relations through the `ah_worker_cross_org` policy, 3 worker-direct relations, and a read of the open organization-deletion jobs through `ah_worker_org_deletion_sweep` (`WORKER_CROSS_ORG_READ_POLICIES`). Hosted serving opens it as `AH_WORKER_DATABASE_URL`, with `SET ROLE ah_worker`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `ah_session_delivery_worker` | yes             | `ah_worker` | The product `background_db` (durable delivery, session supervision). It inherits `ah_worker` and adds its own grants on the delivery journal, its sources, a column-level SELECT of `task_operations` (`HOSTED_BACKGROUND_OPERATION_COLUMNS`: `org_id`, `task_id`, `operation_id`, `status`, `bound_session_id`, `created_at` — never the operation `document`, its claim, lease or wait columns) through two SELECT-only policies (operations past `pending` for the orphan sweep, unsettled operations for the operation progress driver's scan), SELECT/INSERT on `workspace_feed_events` for the workspace feed's session producer and commit sweep, the commit sweep's own state (`workspace_feed_repositories`, `workspace_feed_refs`), and a SELECT of the enrolled `workspaces` that accepted a revision, and a column-level SELECT of `workflow_runs` (`HOSTED_BACKGROUND_RUN_COLUMNS`: `org_id`, `task_id`, `run_id`, `status`, `created_at` — never the definition, assets or document) through one SELECT-only policy over runs that are running or blocked (the progress driver's run scan). The progress driver writes nothing through it: it reads and advances each operation and each run on `ah_request`, signed for its organization. |
| `ah_executor_gateway`        | yes (NOINHERIT) | none        | `ah server executor-gateway`. It holds only the gateway control plane; see [Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `ah_maintenance`             | no (JIT login)  | none        | Audited cross-tenant reads. On a forced relation it reads only through `ah_maintenance_read`, which requires `ah.maintenance = 'on'`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `ah_badge_service`           | no              | none        | The public telemetry badge service (class B). NOLOGIN and NOINHERIT; its only member is `ah_request`, through an edge with SET but neither INHERIT nor ADMIN, so the request login holds none of its privileges until the badge service's own pool assumes it with `SET ROLE` (`ah_local_db::connect_badge_service_pool`). It holds the badge relations alone. A fixture's request role gets a derived name (`hosted_badge_service_role`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `ah_schema_owner`            | no              | none        | Owns every SECURITY DEFINER resolver, the resource-ledger clearing function and the `ah_security` objects. They read through SELECT policies or grants scoped to it; the clearing function alone also deletes, the signed organization's `resource_branches` only. The platform makes it a member of `ah_maintenance` and `ah_request`. Relations stay owned by the login that ran the migration; the boot checks require only that no serving principal owns one.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |

The platform migration (`rls.sql`) creates the four base roles. `ah-migrate`
creates the two product logins, `ah_session_delivery_worker` and
`ah_executor_gateway`, with every privileged attribute disabled and no
password, and converges their memberships.

## The forced tenant floor

Every forced relation carries the same floor:

1. The complete direct ACL is revoked first. That covers PUBLIC, every
   non-owner grantee including stale ones, and column-only grantees
   (`revoke_complete_relation_acl`). The exact grants are then issued again.
2. `ENABLE` and `FORCE ROW LEVEL SECURITY`. FORCE binds the owner as well.
3. Every existing policy is dropped, then two are created:
   - `ah_tenant_isolation`: PUBLIC, all commands,
     `USING (<column>::text = ah_security.current_org_id())` and the same
     `WITH CHECK`. An unsigned transaction has a NULL org and matches no row.
     A NULL tenant column also matches no signed org.
   - `ah_maintenance_read`: `FOR SELECT TO ah_maintenance`, with
     `USING (current_setting('ah.maintenance', true) = 'on')`.
4. Any further policy is named and scoped `TO` one role. Examples are the
   platform `ah_worker_cross_org` policies, the delivery worker's policies and
   the gateway's policies.
5. A role whose own policy is constant `true` (`ah_executor_gateway`,
   `ah_badge_service`) holds EXECUTE on `ah_security.current_org_id()` and
   `current_user_id()`, and on no other `ah_security` function (never
   `set_org_context` or `set_user_context`), so the PUBLIC floor evaluates for
   it whatever plan PostgreSQL chooses; its own policy is what admits its rows.
   The platform's audited EXECUTE ACL of the two accessors is exactly the
   request, worker, maintenance, executor gateway and badge service roles.

In ah-migrate this is `converge_forced_tenant_isolation`
(`crates/ah-migrate/src/lib.rs`), which takes the tenant column as a
parameter. The platform applies the same floor to its registry in
`platform/crates/ah-platform-api/src/schema/rls.sql`.

## Classes

| Class | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Converged by                          |
| ----- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------- |
| P     | **Platform registry.** Listed in `TENANT_SCOPED_TABLES`, `OPTIONAL_TENANT_SCOPED_TABLES`, or `THIRD_PARTY_SCOPED_TABLES` with `ScopeKind::Org` (`platform/crates/ah-platform-api/src/schema/{mod,scoped}.rs`). The optional list holds product tables that the platform registers when they exist.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | platform `rls.sql`                    |
| L     | **Ledger and delivery journal.** The session-supervision ledgers (`SESSION_SUPERVISION_LEDGER_TABLES`), the durable-delivery journal with its sources, `task_operations` (read by the operation orphan sweep and the progress driver's scan), `workflow_runs` (read by the progress driver's run scan), `workspace_feed_events` (the session producer and the commit sweep append from the delivery worker), the commit sweep's `workspace_feed_repositories` and `workspace_feed_refs` and the repository state fetcher's model (`repository_remotes`, `repository_remote_branches`, `repository_checkout_remotes`, `repository_fetcher_interests`, `repository_fetcher_keeps`), which request traffic does not reach at all, and the sweep's read of the enrolled `workspaces`. Request traffic writes them in signed transactions; only the delivery worker crosses orgs, through named policies. | ah-migrate                            |
| R     | **Request-signed.** Product relations whose every hosted accessor runs in the signed org transaction, each with its exact request grant: `REQUEST_SIGNED_TENANT_TABLES`, `SHARE_GRANTS_REQUEST_PRIVILEGES`, `RESOURCE_INTENTS_REQUEST_PRIVILEGES`, `RESOURCE_BRANCHES_REQUEST_*`, `WORKSPACES_REQUEST_*`, `TASK_WAIT_EVENTS_REQUEST_PRIVILEGES` (`task_wait_events`, checked by `validate_real_hosted_task_wait_events_posture`), `WORKFLOW_NODE_INSTANCES_REQUEST_PRIVILEGES` (`workflow_node_instances`, checked by `validate_real_hosted_workflow_node_instances_posture`), and the organization vault (`HOSTED_VAULT_RELATIONS` with `HostedVaultScope::Org`). No worker holds any authority on them, except the delivery worker's SELECT of the enrolled `workspaces` (class L as well).                                                                                                        | ah-migrate                            |
| S     | **Signed user.** Product relations keyed by their owning user alone, with no tenant column: the personal vault (`HOSTED_VAULT_RELATIONS` with `HostedVaultScope::User`). Forced row-level security with the PUBLIC `ah_user_isolation` policy (`user_id = current_user_id()`, the platform's `ScopeKind::User` predicate) and the gated maintenance read; every accessor runs in a transaction signed for the user. See [User-scoped relations](#user-scoped-relations).                                                                                                                                                                                                                                                                                                                                                                                                                             | ah-migrate                            |
| G     | **Gateway control plane.** Tenant relations that the executor gateway reaches through constant-`true` policies scoped to its login (`EXECUTOR_FEATURES_*_PRIVILEGES`, `ISSUED_SVIDS_REQUEST_*`, `converge_executor_gateway_control_plane`), its ownership lease `executor_gateways` included. The gateway's slice of the platform-registered `commands` is converged here too.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | ah-migrate                            |
| B     | **Badge service.** User-scoped data that crosses tenants: the public telemetry badge relations (`HOSTED_BADGE_RELATIONS`). One user's badge spans every organization they work in, and a public badge is resolved from a handle, not a signed user, so no signed context can bound the reader. Each carries the forced floor of its scope (tenant floor on `org_id`, or user floor), the request login holds nothing, and the badge service role alone reaches them through one constant-`true` policy scoped to it. See [Badge service relations](#badge-service-relations).                                                                                                                                                                                                                                                                                                                        | ah-migrate                            |
| U     | **Unserved.** No hosted serving path reads or writes them (`UNSERVED_TENANT_TABLES`). They carry the floor with no serving authority at all, so a future accessor gets "permission denied" until it is designed, signed and granted.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | ah-migrate                            |
| N     | **No request access.** Deliberately outside org RLS, and the request login holds nothing on them (`NO_REQUEST_ACCESS_TENANT_TABLES`). Only a non-request principal reaches them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | platform grant plus ah-migrate revoke |
| K     | **Known gap.** Tenant rows reachable across orgs through the request login. Each is listed in the shrink-only `KNOWN_TENANT_RLS_GAPS` with the batch that closes it. No relation has been in this class since Batch 9; the list stays, empty.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | pending                               |
| ?     | **Unclassified.** Outside the guardrail's column predicate, but carrying an org reference. Classification is an open item.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | pending                               |

ah-migrate converges its classes twice: before the platform pass, which repairs
drift that would fail the platform's exact audit, and after it
(`run_migration`). Only the post-platform pass can revoke what the platform's
schema-wide grants give the request login (`GRANT … ON ALL TABLES IN SCHEMA
public TO ah_request`, `rls.sql`). Product relations therefore converge in
ah-migrate, not in the pinned platform registry.

## Registry

This is the posture a `full-current` migration converges, as enumerated from
the catalog under the production-shaped migration login: CREATEROLE, not
superuser, memberships `WITH ADMIN TRUE, SET TRUE, INHERIT FALSE`. Privileges
are **effective** table privileges (`has_table_privilege`): S = SELECT,
I = INSERT, U = UPDATE, D = DELETE, `U(col)` = a column-only UPDATE grant and
`S(col)` a column-only SELECT grant (the columns by name, or their count), "—" =
none. "inh." means the delivery worker holds exactly `ah_worker`'s privileges
through inheritance. "gated" means maintenance reads only through
`ah_maintenance_read`. Every forced relation carries `ah_tenant_isolation` and
`ah_maintenance_read`; the last column lists only the additional policies.

The rows of every relation `ah-migrate` converges are checked against the
constants its grants are issued from, by
`registry_lists_every_relation_ah_migrate_converges` and
`registry_privileges_match_ah_migrate_grants`
(`crates/ah-migrate/src/tests/tenant_isolation_registry.rs`). They parse every
table of this section, its subsections included, and fail on a converged
relation without exactly one row, on a class, tenant column, forced-RLS state
or principal's privileges that differ from the convergence, and on a row of a
class `ah-migrate` converges that names no relation it converges. They do not
read the notes column (additional policies, sequence grants), nor the grants of
the platform's class P rows.

| Table                                 | Tenant column                               | Class | Forced RLS | `ah_request`          | `ah_worker`   | `ah_session_delivery_worker`  | `ah_executor_gateway` | `ah_maintenance` | Additional policies and notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------------------------------------- | ------------------------------------------- | ----- | ---------- | --------------------- | ------------- | ----------------------------- | --------------------- | ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `billing_projection_inbox`            | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `entitlement_snapshots`               | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `entitlement_usage_counters`          | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `executor_active_tasks`               | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `executor_team_authorizations`        | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `extra_entitlements`                  | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `instance_leases`                     | `org_id`                                    | P     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | request DELETE and TRUNCATE withheld (`REQUEST_REVOKED_TABLE_PRIVILEGES`); every lease statement in the signed org transaction (`LeaseStore::for_org`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `invitations`                         | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | `ah_owner_invitation_resolver` behind `invitation_by_token`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `invoices`                            | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `managed_executors`                   | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `org_deletion_jobs`                   | `org_id`                                    | P     | yes        | S/I/U                 | S (open jobs) | inh.                          | —                     | S (gated)        | organization-deletion saga; request DELETE and TRUNCATE withheld; worker `ah_worker_org_deletion_sweep` (SELECT, `state <> 'completed'`) for the sweeper's scan; every job statement in the signed org transaction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `org_members`                         | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | `ah_owner_membership_resolver` behind `user_memberships`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `org_sso_configs`                     | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `org_verified_domains`                | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `payment_methods`                     | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `share_participants`                  | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `subscriptions`                       | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `team_members`                        | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | `ah_owner_team_membership_resolver` behind `user_team_memberships`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `teams`                               | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | `ah_owner_team_resolver`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `tenant_share_policy`                 | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `usage_ledger`                        | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `variable_cost_reservations`          | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `api_keys`                            | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | product table in the optional platform list                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `audit_events`                        | `org_id`                                    | P + L | yes        | S/I/U/D               | —             | I                             | —                     | S (gated)        | also in the optional platform list; ah-migrate owns its posture; delivery worker INSERT via `ah_session_delivery_worker`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `channel_messages`                    | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `channel_secrets`                     | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `channels`                            | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `chat_rbac_mappings`                  | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `chat_room_bindings`                  | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `chat_user_bindings`                  | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `commands`                            | `org_id`                                    | P + G | yes        | S/I/U/D               | S/I/U/D       | inh.                          | S/D + U(8 columns)    | S (gated)        | `ah_worker_cross_org`; gateway `ah_executor_gateway_dispatch` (`true`), UPDATE of the claim and result columns only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `config_files`                        | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `config_fragments`                    | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `hosted_executor_assignments`         | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`; `ah_owner_executor_session_placement` (owner SELECT) for `executor_session_placement_is_live()`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `repos`                               | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `scheduled_task_run_extras`           | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `scheduled_task_runs`                 | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `scheduled_tasks`                     | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `scheduled_tasks_wakeup_signals`      | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `sessions`                            | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`; its `recording_generation` (the session property that replaced the `imported` marker in FSA10; the marker column stays unread until a flatten) is how the background projection, which has no grant on `imported_sessions`, skips a parent whose recording its origin uploads under recording generations (Fleet-Session-Archive.md §3 "Session properties"); the request role sets and raises it in the import registration's signed transaction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `starting_points`                     | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `support_tickets`                     | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `task_launch_params`                  | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `tasks`                               | `org_id`                                    | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `tenant_data_keys`                    | `org_id`, `tenant_id`                       | P     | yes        | S/I/U/D               | S/I/U/D       | inh.                          | —                     | S (gated)        | `ah_worker_cross_org`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `client_audit`                        | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | third-party integration registry                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `client_origins`                      | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | third-party integration registry                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `grant_credentials`                   | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | third-party integration registry                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `oauth_clients`                       | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | third-party integration registry                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `redirect_uris`                       | `org_id`                                    | P     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | third-party integration registry                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `executor_session_assignments`        | `org_id`                                    | L     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | supervision ledger                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `feedback_requests`                   | `org_id`                                    | L     | yes        | S/I/U/D               | —             | S/U                           | —                     | S (gated)        | delivery-source; `ah_session_delivery_worker` policy                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `repository_checkout_remotes`         | `org_id`                                    | L     | yes        | —                     | —             | S/I/U/D                       | —                     | S (gated)        | repository state fetcher's map of a checkout's named remote to its remote; written only by the repository state fetcher on the background login through the `ah_session_delivery_worker` policy (constant `true`; `REPOSITORY_FETCHER_PRIVILEGES`, RSF-M1); every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `repository_fetcher_interests`        | `org_id`                                    | L     | yes        | —                     | —             | S/I/U/D                       | —                     | S (gated)        | repository state fetcher's map of a checkout's named remote to its remote; written only by the repository state fetcher on the background login through the `ah_session_delivery_worker` policy (constant `true`; `REPOSITORY_FETCHER_PRIVILEGES`, RSF-M1); every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `repository_fetcher_keeps`            | `org_id`                                    | L     | yes        | —                     | —             | S/I/U/D                       | —                     | S (gated)        | repository state fetcher's map of a checkout's named remote to its remote; written only by the repository state fetcher on the background login through the `ah_session_delivery_worker` policy (constant `true`; `REPOSITORY_FETCHER_PRIVILEGES`, RSF-M1); every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `repository_remote_branches`          | `org_id`                                    | L     | yes        | —                     | —             | S/I/U/D                       | —                     | S (gated)        | repository state fetcher's branch tips per remote; written only by the repository state fetcher on the background login through the `ah_session_delivery_worker` policy (constant `true`; `REPOSITORY_FETCHER_PRIVILEGES`, RSF-M1); every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `repository_remotes`                  | `org_id`                                    | L     | yes        | —                     | —             | S/I/U/D                       | —                     | S (gated)        | repository state fetcher's model of each remote (default branch and tip, state, schedule; URLs without user info); written only by the repository state fetcher on the background login through the `ah_session_delivery_worker` policy (constant `true`; `REPOSITORY_FETCHER_PRIVILEGES`, RSF-M1); every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `session_continuation_operations`     | `org_id`                                    | L     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | supervision ledger                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `session_delivery_operations`         | `org_id`                                    | L     | yes        | S/I/U                 | —             | S/U                           | —                     | S (gated)        | delivery journal; `ah_worker_cross_org` scoped to the delivery worker                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `session_obligations`                 | `org_id`                                    | L     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | supervision ledger                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `session_recovery_attempts`           | `org_id`                                    | L     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | supervision ledger                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `session_recovery_evidence`           | `org_id`                                    | L     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | supervision ledger: the append-only recovery evidence (Agent-Session-Supervision.md §5); the request UPDATE is the ledgers' common grant, which its store never uses (`issues/2026-12-07-the-hosted-request-role-can-update-the-append-only-recovery-evidence-ledger.org`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `session_suggestions`                 | `org_id`                                    | L     | yes        | S/I/U/D               | —             | S/U                           | —                     | S (gated)        | delivery-source; `ah_session_delivery_worker` policy                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `task_operations`                     | `org_id`                                    | L     | yes        | S/I/U                 | —             | S(6 columns) (two policies)   | —                     | S (gated)        | durable task operations (Graph-Workflows); insert-once, compare-and-swap updates; (task, org) foreign key; unique (org, bound session); the delivery worker reads, through a column-level SELECT of the scan columns only (never `document`), operations past `pending` (`ah_session_delivery_worker`, orphan sweep) and unsettled operations (`ah_operation_progress_worker`, the progress driver's scan); every progress-driver write is a request UPDATE signed for the operation's organization, as the execution lease renewal is                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `workflow_runs`                       | `org_id`                                    | L     | yes        | S/I/U                 | —             | S(5 columns) (one policy)     | —                     | S (gated)        | durable workflow-graph runs (Graph-Workflows GW4); insert-once per (task, key), every controller step a compare-and-swap on `revision` committed with its node instances; (task, org) foreign key; the definition and asset bundle are written by the insert only; the delivery worker lists runs that are running or blocked (`ah_workflow_run_progress_worker`, the progress driver's run scan) through a column-level SELECT of `HOSTED_BACKGROUND_RUN_COLUMNS` only (never `definition`, `assets` or `document`); every run step the driver commits is a request write signed for the run's organization                                                                                                                                                                                                                                                                                                                                                                                             |
| `workspace_feed_events`               | `org_id`                                    | L     | yes        | S/I                   | —             | S/I                           | —                     | S (gated)        | workspace event log (Coordinator-Agent, EP17); appended by the session producer inside every `session_events` insert, on the request login in the delivery journal's signed transaction and on the background login across organizations through the `ah_session_delivery_worker` policy (constant `true`), as does the commit sweep; every key leads with `org_id`, so a row another organization writes under the same `workspace_uid` takes none of its positions or dedup keys; nothing updates or deletes it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `workspace_feed_refs`                 | `org_id`                                    | L     | yes        | —                     | —             | S/I/U/D                       | —                     | S (gated)        | workspace feed commit producer's branch tips (EP17); the commit sweep runs on the background login through the `ah_session_delivery_worker` policy (constant `true`): it reads the tip it expects, inserts or updates the new one and deletes a deleted branch's; every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `workspace_feed_repositories`         | `org_id`                                    | L     | yes        | —                     | —             | S/I                           | —                     | S (gated)        | workspace feed commit producer's repository baselines (EP17); written by the commit sweep on the background login through the `ah_session_delivery_worker` policy (constant `true`); every key leads with `org_id`; no request authority                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `approval_front_ends`                 | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | the front-ends a person enrolled to decide approval requests (Interactive-Login-Requests.md APR-AREQ12): enrolled, read, given a decision or revoked by the front-end routes in the signed org transaction; a revoked one stays on record, so no DELETE; no boot posture check lists it yet (`issues/2026-12-10-a-hosted-server-boots-with-a-drifted-approval-front-ends-posture-because-no-boot-check-lists-it.org`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `binding_budgets`                     | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | binding spend ceilings (Execution-Profiles "Binding budgets"); only the ceiling is stored, spend is derived; read by admission, set, topped up and removed by `/api/v1/binding-budgets`, all through the request login                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `chat_accounts`                       | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's provider accounts and their labels ([tenant-scoped history](#-planned-tenant-scoped-history-fsa12)): no hosted path writes them yet (a tenant data move, a draft, would bring them), read by `GET /api/v1/history/sources` once that route is served; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `chat_backfill_cursors`               | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's backfill cursors (FSA12): no hosted path writes them yet (a tenant data move, a draft, would bring them), read by `GET /api/v1/chat-history/status` once that route is served; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `chat_blind_index`                    | `org_id`                                    | R     | yes        | S/I/D                 | —             | —                             | —                     | S (gated)        | the sealed FSA5 session index's tokens (migration `20261028000100_chat_history_session_index`): this build neither reads nor writes them (`conversations` replaced them), but an earlier release on the same database still inserts and deletes tokens, never updating one                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `chat_org_installs`                   | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | the chat-platform installs ([External-Conversation-Routing.md](External-Conversation-Routing.md#chat_org_installs--per-tenant-install-of-the-bot-in-a-network-org)): created by an install callback, read by the install routes and `GET /api/v1/chat-installs/{id}/placement-info`, given new metadata or revoked (`revoked_at`) by the install routes, all through the request login in the install's organization's signed transaction (`ChatOrgInstallStore::for_database`); never deleted; request USAGE on `chat_org_installs_id_seq`. A GitHub or GitLab webhook delivery finds its install through `chat_install_for_github_installation` or `chat_install_for_gitlab_webhook` ([SECURITY DEFINER resolvers](#security-definer-resolvers)), whose owner reads the relation through `ah_owner_chat_install_resolver` (owner SELECT, `true`); the store refuses every other lookup that names no organization (a routing secret alone, a Slack team or enterprise, the poll supervisors' listings) |
| `chat_session_aliases`                | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's merged chat ids (FSA12): no hosted path writes them yet (a tenant data move, a draft, would bring them), read when a chat id is resolved; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `chat_sessions`                       | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | the sealed FSA5 session index (migration `20261028000100_chat_history_session_index`): this build neither reads nor writes it (`conversations` replaced it), but an earlier release on the same database still writes, reads and deletes entries                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `chat_sync_account_throttle`          | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's sync state (FSA12, Chat-History-Sync-State.md): no hosted path writes it yet (a tenant data move, a draft, would bring it); RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `chat_sync_accounts`                  | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's sync state (FSA12, Chat-History-Sync-State.md): no hosted path writes it yet (a tenant data move, a draft, would bring it); RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `chat_sync_conversations`             | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's per-conversation sync state (FSA12, Chat-History-Sync-State.md): no hosted path writes it yet (a tenant data move, a draft, would bring it); RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `chat_sync_listings`                  | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | a member's sync state (FSA12, Chat-History-Sync-State.md): no hosted path writes it yet (a tenant data move, a draft, would bring it); RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `cloud_image_intents`                 | `org_id`                                    | R     | yes        | S                     | —             | —                             | —                     | S (gated)        | written only by the local daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `conversation_dispatches`             | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | inbound conversation messages dispatched onto tasks (External-Conversation-Routing "Conversation dispatch"); unique (org, channel, conversation, message key) and (org, channel, conversation, seq); recorded by the inbound dispatcher, advanced by admission, the reply delivery and the draft-decision routes, all through the request login; never deleted                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `conversations`                       | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | the history's content store (migration `20261120000100_history_content_store`) and the coding sessions' FSA5 index: a member's conversations written, reread, replaced and deleted by the content store, a coding session's row (owner `''`) by the session index in a transaction signed for the organization alone; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = '' OR owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `drafts`                              | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        |                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `events`                              | `org_id`                                    | R     | yes        | S                     | —             | —                             | —                     | S (gated)        | no hosted writer; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `execution_contracts`                 | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | admitted execution contracts (Execution-Profiles "Admission"); immutable trigger; unique (org, idempotency key), (org, task) for a task's own contract and (org, session) for a child's; written by task and sub-session creation, read at dispatch by the executor through the request login (never the worker)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `execution_profile_binding_revisions` | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | execution profile binding pins (Execution-Profiles); append-only trigger; composite foreign keys to its binding and to a published revision of the same org and team                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `execution_profile_bindings`          | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | execution profile bindings (Execution-Profiles); unique (org, team, consumer)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `execution_profile_revisions`         | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | published execution profile revisions (Execution-Profiles); immutable trigger; content-addressed (org, team, revision) key                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `fs_snapshots`                        | `org_id`                                    | R     | yes        | S/I/D                 | —             | —                             | —                     | S (gated)        | a session timeline's snapshots and an organization's executor-held ones ([The server's own filesystem](#the-servers-own-filesystem)): inserted when a snapshot, moment or checkpoint is created, listed, and deleted by `DELETE /api/v1/snapshots/{id}` and `POST /api/v1/sessions/{id}/fs-snapshots/reclaim` once the executor deleted the snapshot; nothing updates a row; request USAGE on `fs_snapshots_id_seq`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `history_index_segments`              | `org_id`                                    | R     | yes        | S/I/D                 | —             | —                             | —                     | S (gated)        | a coding session's index rows (migration `20261126001000_history_index_segments`): its text per class and segment, replaced whole when the session index writes the entry and read to search, never updated; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = '' OR owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `history_index_words`                 | `org_id`                                    | R     | yes        | S/I/D                 | —             | —                             | —                     | S (gated)        | the vocabulary of a tenant's coding sessions (migration `20261125006000_history_index_features`): added with a session's entry, read to expand and suggest query words, never updated; its DELETE is for a tenant data move (a draft), and no hosted path deletes a row yet; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = '' OR owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `history_sync_cursors`                | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | the content store's sync cursors (migration `20261120000100_history_content_store`), never a coding session's; RESTRICTIVE `ah_history_owner` (request, all commands, `owner_user_id = current_user_id()`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `image_gc_reconciliation_runs`        | `org_id`                                    | R     | yes        | S                     | —             | —                             | —                     | S (gated)        | written only by the local daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `imported_sessions`                   | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | imported sessions' provenance and registration state (Fleet-Session-Archive.md §3): registered, read and given new native-file values by `POST /api/v1/sessions/import`, read by the recording routes to admit an executor's `session_import` token (the key's `origin_node`) and by the session index for the provenance; the recording generation is `sessions.recording_generation` since FSA10 (this table's `recording_generation` column is unread); deleted only by the cascade of its session's deletion                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `inbound_login_mailbox_owners`        | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | owners of the inbound email bridge's login mailboxes (Email-Login-Link-Forwarding "Production Login-Mailbox Entry Point"); set up, read, rotated, given their open login's profile and revoked by `/api/v1/login-mailboxes`, all through the request login; the two tenant-less login tables it keys by `mailbox_id` (`inbound_login_addresses`, `inbound_login_requests`) are not tenant relations                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `login_requests`                      | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | request USAGE, SELECT on `login_requests_id_seq`; `ah_owner_compute_order_enrollment` (owner SELECT) and `ah_owner_compute_order_enrollment_update` (owner UPDATE of `approval`) for the gateway's compute-order definers                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `manager_session_installers`          | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | the installer of each Manager session (Manager-Agent FM-AREQ52, FM23 step 5); one row per session, written once when the Manager session is launched and read whenever its credential is minted (a dispatch, a recovered dispatch, a resume), through the request login (never the worker)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `org_executor_policies`               | `org_id`                                    | R     | yes        | S                     | —             | —                             | —                     | S (gated)        | an absent row is the default policy, so reads must be signed; no hosted writer                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `person_passkeys`                     | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | the passkeys people register to confirm themselves on a hosted deployment (Interactive-Login-Requests.md APR-AREQ6): registered, read, given an accepted assertion's counter or disabled in the signed org transaction; a disabled one stays on record, so no DELETE                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `policy_decision_log`                 | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | append-only trigger; per-org chain lock; also appended by the session search and excerpt (`data-source.read`, one record per read in the caller's organization's chain, Sensitive-Data-Sources.md § "Read budgets on a multi-tenant server")                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `resource_branches`                   | `owner_org_id` (nullable)                   | R     | yes        | S/I + U(`last_seen`)  | —             | —                             | —                     | S (gated)        | NULL owner = local or deployment row; no request DELETE (it would cascade into intents); the schema owner holds S/D + U(`last_seen`) for `org_resource_ledger_clear`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `resource_intents`                    | `owner_org_id` (nullable)                   | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | NULL owner = local or deployment row; `ah_owner_org_resource_ledger_clear` (schema owner, SELECT of every intent on the signed org's own branches)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `session_prompt_snapshots`            | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | each session's assembled prompt ([Assembled prompts](#assembled-prompts)): recorded once and read back in the signed org transaction on the request login, the dispatch to an organization's executor included; never rewritten                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `share_grants`                        | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | `ah_owner_share_grant_resolver` behind `share_grant_for_session_token`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `task_wait_events`                    | `org_id`                                    | R     | yes        | S/I/U/D               | —             | —                             | —                     | S (gated)        | events buffered for `wait` operations (Graph-Workflows GW2); insert-once per (task, event id); conditional consume (the progress driver's included, signed for the wait's organization); unique (org, task, consumer); retention purge is a request DELETE inside delivery; (task, org) foreign key; converged beside `task_operations`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `voice_call_records`                  | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | the hub's call records ([Call records](#-planned-call-records)): written whole on each change, keeping the newer write, its urgent mark set by its own UPDATE (`CallRecordStore::set_urgent_mark`), and read by the call history in the signed org transaction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `workflow_node_instances`             | `org_id`                                    | R     | yes        | S/I/U                 | —             | —                             | —                     | S (gated)        | node instances of workflow runs (Graph-Workflows GW4); inserted and updated only in the transaction that commits their run's step (the progress driver's included, signed for the run's organization); unique (org, task, operation); (org, task, run) foreign key to `workflow_runs`; converged beside `workflow_runs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `vault_devices`                       | `org_id`                                    | R     | yes        | S/I                   | —             | —                             | —                     | S (gated)        | organization vault devices (wrapped UMKs, device keys); RESTRICTIVE `ah_vault_owner` (request, all commands, `user_id = current_user_id()`); key `(org_id, user_id, device_id)`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `vault_objects`                       | `org_id`                                    | R     | yes        | S/I + U(3 columns)    | —             | —                             | —                     | S (gated)        | organization vault objects; RESTRICTIVE `ah_vault_owner` as on `vault_devices`; UPDATE of `version`, `ciphertext`, `updated_at` only; key `(org_id, user_id, object_id)`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `vault_team_members`                  | `org_id`                                    | R     | yes        | S/I + U(4 columns)    | —             | —                             | —                     | S (gated)        | organization team directory, readable organization-wide; RESTRICTIVE `ah_vault_owner_insert` and `ah_vault_owner_update` (request): a request writes only its own user's entries; UPDATE of the two keys, `is_refresher`, `updated_at` only; key `(org_id, user_id, team_id, member_id)`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `workspaces`                          | `org_id`                                    | R + L | yes        | S/I/D + U(11 columns) | —             | S (enrolled, with a revision) | —                     | S (gated)        | the workspace catalog: created, registered, enrolled, unenrolled and deleted (`DELETE /api/v1/workspaces/{id}`) by the product catalog API, and moved between teams by the platform's team management, all in the signed org transaction; UPDATE of `team_id` and the ten enrollment columns (`enrollment_state`, `source_kind`, `source_repository`, `source_path`, `source_revision`, `source_materializer`, `enrolled_by`, `enrolled_at`, `unenrolled_by`, `unenrolled_at`) only; request USAGE on `workspaces_id_seq`; the workspace feed's commit sweep reads the enrolled workspaces that accepted a revision on the background login through the SELECT-only `ah_workspace_feed_sweep` policy                                                                                                                                                                                                                                                                                                     |
| `executor_features`                   | `org_id`                                    | G     | yes        | S                     | —             | —                             | S/I/D + U(3 columns)  | S (gated)        | gateway `ah_gateway_inventory` (`true`); key `(executor_id, feature_name, org_id)`; gateway UPDATE of `health`, `health_detail`, `updated_at` only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `executor_credential_grants`          | `org_id`                                    | G     | yes        | —                     | —             | S/I/U/D                       | S + U(2 columns)      | S (gated)        | sealed single-use credential grants of credentialed commands (Batch S2); key `command_id`, deleted with the command; background login `ah_session_delivery_worker` (`true`) installs and deletes them; gateway `ah_executor_gateway_credential_redeem` (`true`), UPDATE of `sealed_bundle` and `redeemed_at` only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `executor_gateways`                   | `org_id`                                    | G     | yes        | —                     | —             | —                             | S/I/U                 | S (gated)        | gateway `ah_executor_gateway` (`true`); key `(cell_id, executor_id, org_id)`; `ah_schema_owner` SELECT policy and grant for `executor_gateway_presence`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `issued_svids`                        | `tenant`                                    | G     | yes        | S/I + U(`revoked_at`) | —             | —                             | S                     | S (gated)        | gateway `ah_executor_gateway_svid_lookup` (SELECT, `true`); `ah_schema_owner` SELECT grant for `executor_gateway_presence`; `scope` (`executor` or `session`), `session_id` and `lease_id` bind a per-session VM's identity to its session (Batch K1, migration `20261028000200`), which no placement reads as a candidate; `lease_id` is set when the VM's launcher keeps an instance lease, whose intent it commits before the token is minted (Batch K2a); the managed class and session deadline columns (Batch K2b)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `account_credential_facts`            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard (Account-Limits-Dashboard.md): per-device credential expiry facts; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `account_limit_collector_state`       | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: refresh bookkeeping; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `account_limit_device_rosters`        | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: a hub's copy of each device's registry (AL39); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `account_limit_device_status`         | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: a hub's copy of each device's collector state (AL39); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `account_limit_latest_bindings`       | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: the latest binding decision per account a remote proxy pushed to the hub (EWS10); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `account_limit_observations`          | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: the history of the usage-limit windows; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `account_limit_sync_cursors`          | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: synchronization bookkeeping; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `account_limit_sync_devices`          | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: synchronization bookkeeping; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `account_limit_windows`               | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | account limits dashboard: usage-limit windows; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `account_standings`                   | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the hub's copy of each account's standing record (Account-Onboarding.md, ASC2), served under the account-limits routes; local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `agents`                              | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | local SQLite stores only; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `cache_gap_samples`                   | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | learned prompt-cache lifetime samples (Inbox-Prioritization.md); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `chat_project_bindings`               | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | GitHub-Channel project bindings (External-Conversation-Routing.md, FHA-M4): single-owner servers only, no hosted path serves GitHub-Channel yet; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `cloud_account_records`               | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the cloud-session launcher's preflight results and usage readings (Claude-Code-Web.md, CLD-M3); open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `cloud_event_sink_checkpoints`        | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | what each sink of the cloud-session watcher received (CLD-M4); a device's own database only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `cloud_launches`                      | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the cloud-session launcher's host gate log (CLD-M3); a device's own database only; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `cloud_session_events`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the cloud-session watcher's event log (CLD-M4); a device's own database only; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `cloud_session_watch`                 | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | what the cloud-session watcher last published per session (CLD-M4); a device's own database only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `cloud_sessions`                      | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the cloud-session registry (Claude-Code-Web.md, CLD-AREQ1); open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `connector_proposal_effects`          | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the effect log of the connector proposals ([Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals)): one row per execution claim and its outcome; single-operator servers only (a multi-tenant server answers `404` on every proposal route)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `connector_proposals`                 | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | write-gated connector proposals ([Department-SaaS-Connectors.md](Department-SaaS-Connectors.md#approval-proposals)); single-operator servers only; the store scopes each statement by `org_id` outside any signed transaction                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `credential_pool_claims`              | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the claim authority's credential pool claims (Credentials-Management.md VAR-AREQ3); the claim owner's local daemon or open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `direct_session_deletions`            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | direct-session deletions their origin has not acknowledged (Session-Activity-States.md); single-user servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `direct_sessions`                     | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the device each direct session was registered from (Auto-Daemonization.md); single-user servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `email_agent_messages`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the messages agents sent from an agent mailbox (Communication-Channels.md EML-AREQ1); only a server polling a mailbox of its own                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `email_outbound_messages`             | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | an agent's first messages to new addresses (EML-AREQ2); only a server polling a mailbox of its own                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `email_suppressions`                  | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the addresses a bounce or complaint suppressed (EML-AREQ2); only a server polling a mailbox of its own                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `email_thread_replies`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the replies of each external thread (EML-AREQ3); only a server polling a mailbox of its own                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `email_threads`                       | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the external threads an agent conducts (EML-AREQ3); only a server polling a mailbox of its own                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `extension_owner_grants`              | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | an organization's Extension approvals and install records (Extensions.md); installing an Extension on a multi-tenant server is not offered yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `inbox_cursors`                       | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | each user's walk through the inbox (REST-Service/API.md); the cursor routes answer `404` on a multi-tenant server                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `llm_proxy_registrations`             | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the remote LLM proxy's CA fingerprint report (Remote-LLM-Proxy.md); open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `llm_proxy_revoked_devices`           | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the remote LLM proxy's device revocations; open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `llm_proxy_tokens`                    | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the remote LLM proxy's device and service token digests; open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `llm_proxy_usage_bindings`            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the owner each session's proxied usage was bound to (LLM-Request-Capture.md LRC-AREQ1); open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `llm_proxy_usage_records`             | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the remote LLM proxy's usage records (LLM-Request-Capture.md LRC-AREQ7); open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `manager_item_evaluations`            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the Manager's evaluation records (Manager-Agent.md); no real-hosted server installs a Manager yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `operations`                          | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | local daemon and HA harness stores only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `org_cell_route_cache`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | org→cell directory; see [below](#the-orgcell-directory-tables)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `org_cell_route_history`              | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | org→cell directory                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `org_cell_routes`                     | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | org→cell directory                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `prewarm_claims`                      | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the hub pre-warmer's warm-key claims ([Durable-Execution-State-and-HA.md § 10](Durable-Execution-State-and-HA.md#10-hub-high-availability-on-postgresql), FHA-M8); single-owner hubs only, no hosted path pre-warms                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `recording_summaries`                 | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | each recording's fold and where it stopped (Session-Activity-States.md); single-user servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `runtimes`                            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | local SQLite stores only; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `session_deletions`                   | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the sessions a server deleted (`DELETE /api/v1/sessions/{id}`); single-user servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `session_handles`                     | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the name bindings of sessions (Session-Handles.md); SQLite stores only until hosted serving lands; no grant on its sequence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `session_responsibilities`            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the responsibility labels bound to handles (Session-Handles.md SH-AREQ9); served where handles are                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `session_wait_state`                  | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | each session's projected wait state (Session-Activity-States.md); single-user deployments only, until request and delivery-worker grants are designed                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `shards`                              | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | local daemon and HA harness stores only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `spend_budget_overrides`              | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | the audit log of approved spend top-ups (Spend-Circuit-Breakers.md); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `spend_ledger_entries`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | one row per settled LLM turn (Spend-Circuit-Breakers.md); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `spend_window_rollups`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | per-scope, per-window spend totals (Spend-Circuit-Breakers.md); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `workspace_breaker_states`            | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | each workspace spend circuit breaker's state (Spend-Circuit-Breakers.md); local daemon and open server only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `workspace_feed_checkpoints`          | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | workspace feed subscriber checkpoints (EP17); no hosted subscriber yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `vcs_activity_commits`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | VCS activity metrics commit cache ([VCS-Activity-Metrics.md](VCS-Activity-Metrics.md#cost)); single-tenant daemons and servers only (a multi-tenant server refuses the consumer)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `vcs_activity_reports`                | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | VCS activity metrics last pass report; single-tenant daemons and servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `vcs_authors`                         | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | VCS activity metrics author registry, stored sources ([VCS-Activity-Metrics.md](VCS-Activity-Metrics.md#the-registry)); single-tenant daemons and servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `vcs_author_features`                 | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | VCS activity metrics author features, stored sources; single-tenant daemons and servers only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `vcs_forge_lookups`                   | `org_id`                                    | U     | yes        | —                     | —             | —                             | —                     | S (gated)        | VCS activity metrics forge import lookups ([VCS-Activity-Metrics.md](VCS-Activity-Metrics.md#forge-import-vam-m4)); single-tenant daemons and servers only (added in VAM-M4)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `start_token_uses`                    | `org_id` (nullable), `tenant_id` (nullable) | N     | **no**     | —                     | S/I/U/D       | inh.                          | —                     | S (ungated)      | worker-direct JTI anti-replay set; its tenant columns are never written                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `auth_sessions`                       | `acting_org_id` (nullable)                  | ?     | **no**     | S/I/U/D               | —             | —                             | —                     | S (ungated)      | the acting-org selection of a login session; see [Enforcement gaps](#enforcement-gaps)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

On the channel, chat, scheduled-task and `tenant_data_keys` relations the
policy keys on `org_id`; `tenant_id` is the older column name carried beside it.

### Control-plane relation without a tenant column

One relation that the gateway principal reaches carries no tenant column. It
is listed here because its posture is part of the same convergence:

| Relation       | Forced RLS | `ah_request` | `ah_executor_gateway` | `ah_maintenance` | Notes                                                                                          |
| -------------- | ---------- | ------------ | --------------------- | ---------------- | ---------------------------------------------------------------------------------------------- |
| `server_nodes` | no         | —            | S/I/U                 | —                | The replica registry. The gateway registers and heartbeats; no other principal has a consumer. |

The gateway's ownership lease, `executor_gateways`, is a class G row of the
registry above. Its `org_id` is the organization the connection's validated
SVID authorizes: the gateway copies `issued_svids.tenant` of the exact serial
it validated at the mTLS handshake, never a `Hello` claim, and the store
refuses to bind a lease to an organization that serial does not name. The
relation carries the forced tenant floor, but the request role holds nothing
on it; signed requests read their own organization's leases only through
`executor_gateway_presence()`.

### Unserved relations without a tenant column

Four relations that no hosted serving path reads or writes carry no tenant
column, so they cannot take the forced tenant floor. `ah-migrate` replaces
their complete ACL with nothing (`UNSERVED_TENANTLESS_TABLES`): every grantee
but the owner loses every table and column privilege, the request DML of the
platform's schema-wide grant included. The real-hosted boot check
`validate_real_hosted_unserved_tenantless_relation` refuses any other posture
on `chat_webhook_deliveries`; its list does not name the three hub-HA
relations yet (see [Enforcement gaps](#enforcement-gaps)).

The hub-HA relations (FHA-M8,
[Durable-Execution-State-and-HA.md § 10](Durable-Execution-State-and-HA.md#10-hub-high-availability-on-postgresql))
are read and written only by a hub's replicas, on the hub's own single-owner
database, where the hub's node login owns them. A hosted server records no
session owner and takes no lease: `replica_node_id` is set only in the
`db-claimed` coordination mode, which runs on a single-owner PostgreSQL
database alone and refuses one that carries the hosted security layer. A
hosted request that were ever given an owner node to record is refused
rather than writing `session_owners`
(`issues/2026-12-10-the-hosted-request-login-reads-and-writes-session-owners-and-the-hub-leases.org`).

| Relation                  | Forced RLS | `ah_request` | `ah_worker` | `ah_session_delivery_worker` | `ah_executor_gateway` | `ah_maintenance` | Notes                                                                                                                                                                                                                                  |
| ------------------------- | ---------- | ------------ | ----------- | ---------------------------- | --------------------- | ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `chat_webhook_deliveries` | no         | —            | —           | —                            | —                     | —                | The GitHub-Channel webhook delivery claims (migration `20261204000100_github_channel_postgres_stores`, FHA-M4). A delivery is claimed before it is routed to any organization, so the relation has no tenant column.                   |
| `session_owners`          | no         | —            | —           | —                            | —                     | —                | Which hub replica owns each session (migration `20261210100100_session_owners`, FHA-M8). Keyed by the session id alone: its rows belong to an organization only through the session they name, so it has no tenant column for a floor. |
| `singleton_leases`        | no         | —            | —           | —                            | —                     | —                | The fenced lease of each job one replica of a hub deployment runs at a time (migration `20261210100200_singleton_and_inventory_leases`, FHA-M8). Per deployment, not per organization.                                                 |
| `inventory_leases`        | no         | —            | —           | —                            | —                     | —                | The fenced lease of each cloud account's inventory worker, with the account's shared list budget (same migration; Durable-HA M17). Per deployment and cloud account, not per organization.                                             |

### User-scoped relations

The personal vault carries no tenant column, so the column predicate above
does not enumerate it. Its relations are class S: keyed by the owning user
alone, under forced row-level security with the platform's user scope. The
organization vault is the class R `vault_*` rows above; together they are the
split storage of
[Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md#hosted-vault-storage).

| Relation                  | Scope column | Class | Forced RLS | `ah_request`       | `ah_worker` | `ah_session_delivery_worker` | `ah_executor_gateway` | `ah_maintenance` | Notes                                                                                              |
| ------------------------- | ------------ | ----- | ---------- | ------------------ | ----------- | ---------------------------- | --------------------- | ---------------- | -------------------------------------------------------------------------------------------------- |
| `user_vault_devices`      | `user_id`    | S     | yes        | S/I                | —           | —                            | —                     | S (gated)        | personal devices (wrapped UMKs, device keys); key `(user_id, device_id)`                           |
| `user_vault_objects`      | `user_id`    | S     | yes        | S/I + U(3 columns) | —           | —                            | —                     | S (gated)        | personal objects; UPDATE of `version`, `ciphertext`, `updated_at` only; key `(user_id, object_id)` |
| `user_vault_team_members` | `user_id`    | S     | yes        | S/I + U(4 columns) | —           | —                            | —                     | S (gated)        | the user's own personal team directory; key `(user_id, team_id, member_id)`                        |

Each carries the PUBLIC `ah_user_isolation` policy, `user_id =
current_user_id()` for both `USING` and `WITH CHECK`, and the gated
`ah_maintenance_read`. A transaction signed for no user, or for an
organization alone, sees no personal row; a transaction signed for user X
sees and writes only X's. No principal holds DELETE or TRUNCATE on any of
the six vault relations, because nothing hosted deletes a vault row. On
PostgreSQL only the two directory relations cascade from `users`; the device
and object relations carry no foreign key, as before the split, so their rows
outlive a deleted user (and an organization's rows outlive its deletion,
which purges memberships but not vault rows).

### Badge service relations

The public telemetry badges ([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md),
"Badge Scope Across Organizations") keep one user's settings, deduplicated attribution
ledger and materialized rollup, and each organization's badge opt-out. They are class B:
the ledger, its per-organization observations and the opt-out carry `org_id`, the settings
and rollups are keyed by user alone, and the one reader of all eight is the badge service,
which works across users and across organizations by design. The owner's badge projection
carries both a user and `org_id`, and takes the tenant floor on `org_id`. _Approved
2026-12-06 by ZK (badges M9: the badge projection's isolation class)._

| Relation                        | Scope column | Class | Forced RLS | `ah_request` | `ah_badge_service` | workers | `ah_maintenance` | Notes                                                                                                                   |
| ------------------------------- | ------------ | ----- | ---------- | ------------ | ------------------ | ------- | ---------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `badge_attributed_commits`      | `org_id`     | B     | yes        | —            | S/I/U/D            | —       | S (gated)        | per-user commit ledger; `org_id` is the organization of a row's first observation; DELETE merges two rows of one change |
| `badge_attributed_prs`          | `org_id`     | B     | yes        | —            | S/I/U              | —       | S (gated)        | per-user request ledger                                                                                                 |
| `badge_commit_org_observations` | `org_id`     | B     | yes        | —            | S/I/U              | —       | S (gated)        | each organization's observation of a ledger commit; the badge counts the row under the earliest feeding one             |
| `badge_pr_org_observations`     | `org_id`     | B     | yes        | —            | S/I/U              | —       | S (gated)        | each organization's observation of a ledger request                                                                     |
| `badge_owner_orgs`              | `org_id`     | B     | yes        | —            | S/I                | —       | S (gated)        | the organizations an owner had a session in while a member; never changed or deleted, so a former member keeps them     |
| `org_telemetry_badge_settings`  | `org_id`     | B     | yes        | —            | S/I/U              | —       | S (gated)        | an organization's badge opt-out                                                                                         |
| `badge_user_rollups`            | `user_id`    | B     | yes        | —            | S/I/U/D            | —       | S (gated)        | materialized rollups; deleted on a settings save or an opt-out change                                                   |
| `user_telemetry_badge_configs`  | `user_id`    | B     | yes        | —            | S/I/U              | —       | S (gated)        | a user's badge settings, hidden organizations included                                                                  |

Each relation carries the forced floor of its scope: the PUBLIC `ah_tenant_isolation` on
`org_id`, or the PUBLIC `ah_user_isolation` on `user_id`, with the gated
`ah_maintenance_read`. It adds one policy, `ah_badge_service`, all commands, `TO` the badge
service role, `USING (true) WITH CHECK (true)`, and the badge role's exact grants. The
convergence revokes the platform's schema-wide request grant, so the request login holds no
table or column privilege, and the floor admits no row to any other principal.

The badge service is a **path**, not a login. `ah_badge_service` is NOLOGIN; the request
login is its only member, with SET but without INHERIT, so an ordinary request statement
gets "permission denied" on every badge relation, and only the badge service's own pool,
whose connections run `SET ROLE ah_badge_service` when they open, reaches them. The role
holds the floor accessors as § "The forced tenant floor" item 5 says. The badge service reads a user's
sessions in the organizations
[Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) § "Badge Scope Across
Organizations" names, each in that organization's signed transaction on the request login
(the role holds nothing on `sessions` or `tasks`).

ah-migrate converges the role (`badge_service_role_sql`) and the relations
(`converge_badge_service`); the boot checks are `validate_real_hosted_badge_service_role`
and `validate_real_hosted_badge_relation`, and the cross-path negative test is
`hosted_badge_relations_are_reachable_only_through_the_badge_service_role`
(`crates/ah-rest-server/tests/hosted_rls_boot.rs`).

### ☐ Planned: tenant-scoped history (FSA12)

Before FSA12, `chat_sessions` and `chat_blind_index` held the session
index, and a multi-tenant server answered the personal history routes
`501`. FSA12 makes the history tenant-scoped, and each member's
chats visible to that member alone
([Encrypted-Chat-History-Database.md § Tenant-scoped history](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12)).

✓ The seven sync-state relations (`chat_accounts`, `chat_backfill_cursors`,
`chat_session_aliases`, `chat_sync_account_throttle`, `chat_sync_accounts`,
`chat_sync_conversations` and `chat_sync_listings`) landed with migration
`20261117000100_chat_history_sync_state_tenancy` (FSA12's SDS3-independent
part) and are converged by a `full-current` migration:

- `REQUEST_SIGNED_TENANT_TABLES` (`crates/ah-migrate/src/lib.rs`) gives each
  the floor and the request grant, and `converge_history_owner_policy` its
  owner policy, named `ah_history_owner`
  (`ah_local_db::HOSTED_HISTORY_OWNER_POLICY`), for every command, `USING`
  and `WITH CHECK` alike;
- `REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`
  (`crates/ah-rest-server/src/dependencies.rs`) checks each at boot; the
  owner policy is checked exactly (`RelationAccess::member_owner`): dropped,
  PERMISSIVE, scoped to another role or with another predicate, it refuses
  the boot;
- the platform guardrail
  (`every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap` in
  `platform/crates/ah-migrate-hosted/tests/migration_pg.rs`) classifies them
  as forced from the catalog, with no list to extend;
- the negative tests through the real request login are
  `hosted_rls_boot::hosted_chat_history_sync_state_is_isolated_per_tenant_and_member`
  and `chat_history_sync_state_tenant_pg`.

They are class R rows of the [registry](#registry) above, with S/I/U/D for
the request role and the gated SELECT for maintenance, as are the content
relations that joined them after SDS3 (below).

They are shaped for [a database per tenant](#-planned-one-postgresql-database-per-tenant)
but land first in today's shared database. Each relation:

- has `org_id` and `owner_user_id`, the first two columns of every key.
  `owner_user_id` is never `''` (a CHECK);
- carries the forced tenant floor on `org_id`;
- carries a RESTRICTIVE owner policy for the request role,
  `owner_user_id = current_user_id()`, so that a transaction signed for the
  organization and the member (`begin_vault_tx`, as the organization vault
  does) reaches only that member's rows;
- needs no worker authority and no definer. The delivery worker, the
  gateway and the badge service hold nothing on it;
- is reached only in a transaction signed for the organization and the
  member, `Database::begin_tenant_member_tx`: the tenant-context provider
  signs the organization, then the member (`establish_member`, the
  platform's signed user context). A provider that cannot sign a member
  refuses, so no member transaction silently runs unsigned for the member;
- ships with the four items that
  [What counts as a tenant table](#what-counts-as-a-tenant-table) requires:
  its convergence (`REQUEST_SIGNED_TENANT_TABLES`, plus the owner policy),
  a boot posture check (`REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`), its
  guardrail classification, and a cross-tenant and cross-member negative
  test through the real request login.

Two more groups join the registry later:

- **After SDS3.** The content relations: `conversations` and
  `history_sync_cursors` (migration `20261120000100_history_content_store`,
  2026-11-19). They are searched with PostgreSQL full-text search, as the
  operator decided on 2026-11-17. They are class R in the same way, with
  the same four items (`REQUEST_SIGNED_TENANT_TABLES` with S/I/U/D, the
  owner policy `ah_history_owner`, `REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`
  checking it exactly, and the negative test `chat_history_tenant_scope_pg`),
  with one difference on `conversations`: its owner policy is
  `owner_user_id = '' OR owner_user_id = current_user_id()`, because a
  coding session belongs to the tenant (`''`) and the team filter scopes
  it; its CHECK admits `''` on a `session-history` row only. A coding
  session's row is written in a transaction signed for the organization
  alone, where that predicate admits exactly the tenant-wide rows.
  `history_sync_cursors` never holds a coding session, so its policy is the
  strict one of the sync-state relations and its owner is never `''`
  (amended 2026-11-19; this list first gave it the `''` predicate too).
  `conversations` replaces `chat_sessions` and `chat_blind_index`: the FSA5
  session index's entries are the tenant's `session-history` rows of it,
  and this build no longer reads or writes the two sealed relations. They
  stay in the registry above, converged as before, because an earlier
  release on the same database still writes them (a migration may not drop
  them; `docs/Database-Migrations.md` rule 8) (amended 2026-11-19).
- **With moves.** The relations of a tenant data move (`tenant_moves`,
  `tenant_move_items`, [Tenant-Data-Moves.md](Tenant-Data-Moves.md), a
  draft) would be class R as well. They arrive with the per-tenant
  database: by the operator's decision of 2026-11-17, moves from OSS into
  the commercial platform wait for it, and no import path is built into
  today's shared tables.

### ☐ Planned: call records

`voice_call_records`, the hub's call records
([Voice-Channel.md → Records](Voice-Channel.md#records)), is a request-signed
tenant relation (class R): forced row-level security keyed by `org_id`, SELECT,
INSERT and UPDATE for the request login, and nothing for either worker, since
only request traffic records a call and reads the history.

- It joins `REQUEST_SIGNED_TENANT_TABLES`, so a `full-current` migration
  converges its floor and grant;
- it joins `REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`, so a hosted server whose
  posture for it drifts refuses to start;
- `platform`'s cross-tenant test reads and writes it as another organization and
  finds nothing.

_Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 2: request-signed)._

**Status (2026-12-10).** The first two items landed with migration
`20261209180000_voice_call_records`: `REQUEST_SIGNED_TENANT_TABLES` lists it
with SELECT, INSERT and UPDATE, and so does
`REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`. It is a class R row of the
[registry](#registry) above. The `platform` cross-tenant test is still open.

**Proposed 2026-12-09, for ZK's review:** each row also names the user the call
rang (`user_id`), and an owner policy, as the history's `ah_history_owner`, shows
each member of an organization only their own calls. A call's brief and
transcript are that user's, as their chats are.

## SECURITY DEFINER resolvers

A cross-org read that a hosted request legitimately needs goes through a
resolver, never through a table grant. Every resolver is owned by
`ah_schema_owner`, pins its `search_path`, and is executable only by
`ah_request`, except the executor gateway's session-placement predicate and
compute-order definers, which only `ah_executor_gateway` executes. It reads
through an owner-only SELECT policy. Two product definers write: the
resource-ledger clearing function, organization deletion's only path to a
`resource_branches` DELETE, and the gateway's compute-order match recorder,
which updates one approved order's verification through an owner-only UPDATE
policy and the owner's UPDATE of `login_requests.approval` alone. ah-migrate creates
the product resolvers after `SET LOCAL ROLE ah_schema_owner`: under the
production migration login, `ALTER FUNCTION … OWNER` followed by REVOKE/GRANT
silently degrades to warnings.

| Resolver                                                                               | Owner of the definition | Keyed by                                                   | Returns                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| -------------------------------------------------------------------------------------- | ----------------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `share_grant_for_session_token(p_session_id, p_token)`                                 | product (ah-migrate)    | the permalink pair                                         | One live grant (not revoked, not expired in database time) as a scoped descriptor. The token, creator and revocation time are never returned. See [Session-Sharing.md](Session-Sharing.md#hosted-storage-and-resolution).                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `chat_install_for_github_installation(p_installation_id)`                              | product (ah-migrate)    | the forge installation id of an App-signed GitHub delivery | The id and organization only of every active GitHub install that names that installation, one row per install in install id order (several when several organizations link it; the handler then processes the delivery once per install, in each organization's signed transaction: operator decision 2026-11-18, "apply in each, rows decide"); none when no install names it. The webhook handler calls it only after verifying the App-level `X-Hub-Signature-256` over the raw body, which is what proves the id is GitHub's (operator decision 2026-11-18). See [External-Conversation-Routing.md](External-Conversation-Routing.md#webhook-receivers-network--us). |
| `chat_install_for_gitlab_webhook(p_install_id, p_secret)`                              | product (ah-migrate)    | the hook URL's install id and routing secret               | The install's id and organization only, when both match an active GitLab install (`install_metadata.webhook_secret`, never empty). The handler then reads the install in that organization's signed transaction and verifies the hook's signature. See [External-Conversation-Routing.md](External-Conversation-Routing.md#webhook-receivers-network--us).                                                                                                                                                                                                                                                                                                               |
| `executor_gateway_presence()`                                                          | product (ah-migrate)    | the signed org                                             | The calling org's own ownership leases: `gateway.org_id = current_org_id()`, each bound to an SVID of that org (`svid.tenant = gateway.org_id`). Both predicates are the boundary: the owner reads the relation through its own `true` policy and is a member of `ah_maintenance`, and one executor id holds one lease per org.                                                                                                                                                                                                                                                                                                                                          |
| `executor_session_placement_is_live(p_org_id, p_executor_id, p_session_id)`            | product (ah-migrate)    | the gateway's SVID-proven executor and org                 | Only whether that session is placed on that executor of that org and still live (`assigned` or `running`), for the recording-upload token the gateway issues (Self-Hosted-Fleet.md §3.5). Executable by `ah_executor_gateway` alone, which holds nothing on `hosted_executor_assignments`; the owner reads it through `ah_owner_executor_session_placement` (SELECT, `true`), and every predicate (org, executor, session, status) is the boundary.                                                                                                                                                                                                                      |
| `compute_orders_for_enrollment(p_org_id)`                                              | product (ah-migrate)    | the gateway's SVID-proven org                              | That org's completed, approved approval requests carrying a compute order, oldest first: the request id, the approval instant and the order alone (no step text, evidence or decider), so the gateway can verify an order when a machine it bought enrolls (FBAL-AREQ9, [Compute-Remedies.md](Fleet-Balance/Compute-Remedies.md) § 7). Executable by `ah_executor_gateway` alone, which holds nothing on `login_requests`; the owner reads it through `ah_owner_compute_order_enrollment` (SELECT, `true`), and every predicate (org, kind, status, approving decision, order) is the boundary.                                                                          |
| `compute_order_record_enrollment(p_org_id, p_executor_id, p_request_id, p_line, p_at)` | product (ah-migrate)    | the gateway's SVID-proven executor and org                 | Whether it recorded that executor on that line of that org's approved, unverified order, and whether the order is now verified. It locks the row, writes only the order's `verification` (through `ah_owner_compute_order_enrollment_update`, UPDATE, `true`, and the owner's UPDATE of `approval` alone), and only on a line that names a machine and still wants one, for an executor no order of the org holds yet. VOLATILE PL/pgSQL, executable by `ah_executor_gateway` alone.                                                                                                                                                                                     |
| `org_resource_ledger_clear(p_clear)`                                                   | product (ah-migrate)    | the signed org                                             | The number of the org's **blocking** intents (not terminated, or on one of its branches but owned by another org or by no org) and, with `p_clear` and nothing blocking, the number of the org's branches it deleted, their intents going by cascade. It locks the org's branches `FOR UPDATE` before counting, raises without a signed org, and is VOLATILE PL/pgSQL. See [Task-Resource-Management.md](Task-Resource-Management.md#hosted-ledger-ownership).                                                                                                                                                                                                           |
| `invitation_by_token(p_token_hash)`                                                    | platform (`rls.sql`)    | the invitation token hash                                  | The invitation an unauthenticated invitee presents.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `user_memberships(p_user_id)`                                                          | platform (`rls.sql`)    | the authenticated user                                     | The user's org memberships, read before an org context exists.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `user_team_memberships(p_user_id)`                                                     | platform (`rls.sql`)    | the authenticated user                                     | The user's team memberships.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |

The platform's pre-authentication challenge resolvers
(`mint_preauth_challenge`, `consume_preauth_challenge`) serve a relation that
has no tenant column; they are specified in
[Third-Party-Web-Integration.md](../platform/specs/Third-Party-Web-Integration.md).

## Enforcement

Four mechanisms keep the catalog at the posture above.

1. **Convergence.** `ah-migrate run --phase full-current` is idempotent. It
   revokes and re-grants the complete posture of every product-owned relation
   on every run, so drift, including stale grants, is repaired rather than
   only detected. It must behave the same under the production-shaped
   CREATEROLE, non-superuser migration login. The restricted-principal test is
   `migrator_reconciles_delivery_role_as_restricted_createrole_principal`.
2. **Platform boot assertion.** `assert_hosted_db_safe_with_user_storage_in`
   (`platform/crates/ah-platform-api/src/security.rs`) runs in the migrator
   (`migrate_hosted_database`) and in every hosted serving boot
   (`boot_prepared_hosted_serving_cell`). It refuses to start when a
   **registered** relation lacks ENABLE, FORCE or the exact
   `ah_tenant_isolation` policy. It also refuses when a serving role owns a
   relation or bypasses RLS, when a partition, view or definer escapes the
   floor, or when a worker holds authority outside the worker registries. It
   walks the registry only. For a registered relation whose request grant is
   narrower than the schema-wide one (`REQUEST_REVOKED_TABLE_PRIVILEGES`,
   today DELETE and TRUNCATE on `instance_leases` and `org_deletion_jobs`) it
   also refuses a request role that holds the withheld privilege again. On the
   worker's read-only registry (`WORKER_CROSS_ORG_READ_POLICIES`, today
   `org_deletion_jobs`) it requires exactly a SELECT grant and exactly the one
   worker policy with its registered predicate. The prepared serving boot also
   refuses a worker DSN that is another plane's login or cannot become the
   worker role.
3. **Product boot posture checks.** The real-hosted dependency builder
   (`crates/ah-rest-server/src/dependencies.rs`) refuses to start when any
   product-converged relation drifts from its exact posture. That covers RLS,
   the exact policy set and expressions, the owner, and the effective and
   direct privileges of every principal. It runs:
   - `validate_real_hosted_delivery_worker_role` and
     `validate_real_hosted_executor_gateway_role` on the two product logins;
   - `validate_real_hosted_session_delivery_posture` on the delivery journal,
     its two sources, `audit_events` and the five supervision ledgers;
   - `validate_real_hosted_task_operations_posture` on `task_operations`,
     `validate_real_hosted_task_wait_events_posture` on `task_wait_events`,
     `validate_real_hosted_workflow_runs_posture` on `workflow_runs` and
     `validate_real_hosted_workflow_node_instances_posture` on
     `workflow_node_instances`: the request authority, and exactly the
     delivery worker's SELECT-only policies with their exact expressions (on
     `task_operations`, the orphan sweep's over operations past `pending` and
     the progress driver's scan's over unsettled operations; on
     `workflow_runs`, the run scan's over runs that are running or blocked;
     on `task_wait_events` and `workflow_node_instances`, none), its
     column-level SELECT of exactly `HOSTED_BACKGROUND_OPERATION_COLUMNS` on
     `task_operations` and `HOSTED_BACKGROUND_RUN_COLUMNS` on `workflow_runs`
     and no table-wide privilege, and no worker write authority on any of
     them, nor any other column grant;
   - `validate_real_hosted_workspace_feed_events_posture` on the workspace event
     log: request SELECT/INSERT, and the delivery worker's SELECT/INSERT
     through its constant-`true` `ah_session_delivery_worker` policy;
   - `validate_real_hosted_workspace_feed_sweep_posture` on the commit sweep's
     `workspace_feed_repositories` and `workspace_feed_refs`, and on the
     repository state fetcher's `repository_remotes`,
     `repository_remote_branches`, `repository_checkout_remotes`,
     `repository_fetcher_interests` and `repository_fetcher_keeps`
     (`REAL_HOSTED_REPOSITORY_FETCHER_TABLES`): no request authority, and
     exactly the sweep's (or the fetcher's) statements for the delivery worker
     through its constant-`true` `ah_session_delivery_worker` policy;
   - `validate_real_hosted_signed_request_tenant_relation` on every class U
     relation except `prewarm_claims` (checked by none; see
     [Enforcement gaps](#enforcement-gaps)) and every class R relation except
     `task_wait_events` and `workflow_node_instances` (checked by their own
     validators above) and `approval_front_ends` (checked by none; see
     [Enforcement gaps](#enforcement-gaps)) (`REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES`,
     `REAL_HOSTED_UNSERVED_TENANT_TABLES`, `share_grants`, `resource_intents`,
     `resource_branches`, `workspaces`), including the owned sequences, the
     schema owner's exact grants and policy where a definer reads or clears
     the relation, and the delivery worker's SELECT-only
     `ah_workspace_feed_sweep` policy on `workspaces`;
   - `validate_real_hosted_unserved_tenantless_relation` on
     `chat_webhook_deliveries` (`REAL_HOSTED_UNSERVED_TENANTLESS_TABLES`): no
     role but its owner holds any table or column privilege. It does not
     check the three hub-HA relations `ah-migrate` converges the same way
     (`session_owners`, `singleton_leases`, `inventory_leases`; see
     [Enforcement gaps](#enforcement-gaps));
   - `validate_real_hosted_share_grant_resolver`,
     `validate_real_hosted_org_resource_ledger_clear` and
     `validate_real_hosted_request_definer` on the product definers;
   - `validate_real_hosted_badge_service_role` on the badge service role (NOLOGIN,
     NOINHERIT, no parent, owning nothing, exactly the request role as a SET-only member,
     and no table, sequence, view, column or default privilege on anything but the eight
     badge relations, in any schema, since "it holds the badge relations alone")
     and `validate_real_hosted_badge_relation` on the eight class B relations
     (`HOSTED_BADGE_RELATIONS`): the exact policy set, no request privilege at all, and
     exactly the badge role's and maintenance's grants;
   - `validate_real_hosted_vault_relation` on the six vault relations
     (`HOSTED_VAULT_RELATIONS`, classes R and S): the exact policy set, the
     owner policies included, and the exact table and column grants;
   - `validate_real_hosted_executor_features_relation` and
     `validate_real_hosted_executor_gateway_control_plane` on class G, the
     gateway's slice of `commands`, `executor_gateways`,
     `executor_credential_grants` and `server_nodes`;
   - `validate_real_hosted_ported_background_worker` on the worker login's
     platform registries.

   The gateway itself also refuses to start on a login that lacks its
   privileges (its startup probe, `open_fleet_database` in
   `crates/ah-cli/src/agent/access_point.rs`).

4. **Catalog guardrail test.**
   `every_tenant_column_table_is_forced_rls_or_a_reviewed_known_gap`
   (`platform/crates/ah-migrate-hosted/tests/migration_pg.rs`) enumerates every `public`
   relation that matches the tenant-column predicate after `full-current`. It
   requires each one to be one of:
   - forced, with an `ah_tenant_isolation` policy;
   - listed in `NO_REQUEST_ACCESS_TENANT_TABLES`, where it proves from the
     catalog that the relation is not forced and that the request login holds
     no table or column privilege;
   - listed in `KNOWN_TENANT_RLS_GAPS`.

   Both lists must stay sorted and carry a reviewed reason. They are disjoint.
   The gap list may only **shrink**: a listed relation that becomes forced, or
   loses all request access, fails the test until its entry is removed. A new
   unforced tenant relation fails it too. The gap list has been empty since
   Batch 9. The test also requires each class S relation, and each class B
   relation keyed by user alone (`HOSTED_BADGE_RELATIONS` with
   `HostedBadgeScope::User`), none of which has a tenant column, to be forced
   with the exact `ah_user_isolation` policy; the class B relations with an
   `org_id` are enumerated with the tenant-column relations. Each class
   R, S, G and U relation also has its own convergence test in the same file,
   and a boot-refusal test in `crates/ah-rest-server/tests/hosted_rls_boot.rs`
   that mutates the catalog and expects refusal. The class L relations are covered by the ledger and
   delivery-journal posture tests (`hosted_rls_boot.rs`, `hosted_boot_pg.rs`).

### Enforcement gaps

These are known and scheduled
([milestone M5](../milestones/Hosted-Tenant-Isolation.milestones.org)):

- **No catalog-wide boot refusal.** The rule "a tenant relation absent from
  the registry fails the hosted boot" is enforced by the guardrail test, not
  at boot. Mechanisms 2 and 3 check only the relations they list. The platform
  assertion needs a catalog scan: every relation matching the tenant-column
  predicate must be registered, product-converged, or in a reviewed exemption
  with a declared scope kind. It also needs an inverse check that the request
  login holds no DML on an unclassified relation.
- The guardrail checks that `ah_tenant_isolation` exists, not its expression.
- The product boot checks run in `ah-rest-server` only. The platform access
  point also serves the platform router, the vault and the team-management
  workspace routes included, but its boot runs only the platform assertion,
  which does not know the product-converged relations. A drift on a class R,
  S or U relation is refused when an `ah-rest-server` replica boots, not when
  an access point does.
- **Personal-vault audit rows are signed for the nil organization.**
  `audit_events` has only the organization floor, so the delivery of a
  personal-vault event's intent writes its row in a transaction signed for
  the platform's system tenant (`00000000-0000-0000-0000-000000000000`); that
  transaction executes the one audit `INSERT` and nothing else. The database cannot tell this
  signature from any other: whoever holds a nil-organization transaction
  reads the nil organization's rows of every forced relation, so the
  attributable metadata of every user's personal vault (user id, object and
  device ids, versions) shares one bucket with every other nil-organization
  row. No user-facing path signs the nil organization today (the hosted
  tenant middleware gives exempt paths the nil context, but none of their
  handlers reads `audit_events`; the admin API reads any organization by
  design). A user-keyed audit relation, or an INSERT-only SECURITY DEFINER for
  the personal events, would remove the shared bucket.
- The product boot checks do not yet cover the `start_token_uses` posture, the
  `policy_decision_log` append-only trigger, or column-only grants on every
  relation.
- No boot check lists `approval_front_ends`: `ah-migrate` converges it as a
  class R relation (`REQUEST_SIGNED_TENANT_TABLES`), but
  `REAL_HOSTED_SIGNED_REQUEST_TENANT_TABLES` does not name it, so a hosted
  server whose posture for it drifted still starts
  (`issues/2026-12-10-a-hosted-server-boots-with-a-drifted-approval-front-ends-posture-because-no-boot-check-lists-it.org`).
- No boot check lists `prewarm_claims`: `ah-migrate` converges it as a class U
  relation (`UNSERVED_TENANT_TABLES`), but `REAL_HOSTED_UNSERVED_TENANT_TABLES`
  does not name it, so a hosted server whose posture for it drifted still
  starts
  (`issues/2026-12-10-the-hosted-request-login-reads-and-writes-every-organizations-prewarm-claims.org`).
- The platform's class U convergence test
  (`migrator_forces_tenant_isolation_on_unserved_tenant_tables`) does not list
  `prewarm_claims`. Until it does, `ah-migrate`'s
  `request_login_cannot_reach_another_orgs_prewarm_claims` covers that
  relation's convergence, with the platform's half emulated (same issue).
- No boot check lists `session_owners`, `singleton_leases` or
  `inventory_leases`: `ah-migrate` converges them as unserved relations
  without a tenant column (`UNSERVED_TENANTLESS_TABLES`), but
  `REAL_HOSTED_UNSERVED_TENANTLESS_TABLES` names only
  `chat_webhook_deliveries`, so a hosted server whose posture for them drifted
  still starts. No platform test checks a relation without a tenant column;
  `ah-migrate`'s `request_login_cannot_reach_session_owners_or_hub_leases`
  covers their convergence, with the platform's half emulated
  (`issues/2026-12-10-the-hosted-request-login-reads-and-writes-session-owners-and-the-hub-leases.org`).
- `auth_sessions.acting_org_id` is unclassified. The proposal is that the
  relation is user-scoped, because the acting org is a session selection that
  every request revalidates against live membership. It should be declared
  that way in the registry rather than left to the column predicate. This
  needs owner confirmation.
- The request login holds DML with no RLS on 32 relations that carry no tenant
  column, `ah_schema_migrations` among them. Most are platform identity
  relations reached before an org exists. Each needs a review: a declared
  scope, or a revoke.
- The `audit_events` sequence ACL is converged against
  `acldefault('S', owner)`; the sequence object type is `'s'`.
- The floor-accessor grants of § "The forced tenant floor" item 5 are not
  issued yet, so the gateway's and the badge service's statements still
  depend on the planner folding `floor_predicate OR true`.

- **What a hosted workspace does not do yet (Batches E1, E2).** Task state,
  snapshots, seek, branches and the workspace inspections are served by the
  executor that holds the workspace
  ([The server's own filesystem](#the-servers-own-filesystem)), and since
  Batch E2 a task's state is kept in step across its executors
  ([Task state on more than one executor](#task-state-on-more-than-one-executor)),
  a hosted branch carries its parent's conversation, the single-task routes
  read the loop-state projections and the generic snapshot routes serve
  executor-held snapshots. Still open:
  - a hosted branch's child is restored by prompt replay, never resumed
    natively (an executor's `ExecuteAgent` takes no resume arguments):
    `issues/2026-10-20-a-hosted-branch-child-is-restored-by-prompt-replay-never-resumed-natively.org`;
  - `GET /api/v1/sessions/{id}/logs` answers `executor_unreachable` for a
    hosted session whose executor is connected (the route asks the HTTP
    replica's own presence registry, which never sees the gateway's
    executors); the session's event stream carries its log:
    `issues/2026-10-20-the-session-logs-route-answers-executor-unreachable-for-a-hosted-session.org`.

## Known gaps

| Relations                          | Why they are open                          | Closes in                                                    |
| ---------------------------------- | ------------------------------------------ | ------------------------------------------------------------ |
| every unregistered tenant relation | See [Enforcement gaps](#enforcement-gaps). | Batch 14: platform catalog-scan boot assertion; milestone M5 |

Since Batch 9 no relation is in `KNOWN_TENANT_RLS_GAPS`. The remaining row is
the enforcement gap itself: the rule holds by the guardrail test, not yet by a
boot refusal.

## Design rules for hosted data access

The registry holds only because accessors follow these rules. Each rule is
specified in the spec that owns the behavior, and listed here so that a new
accessor can find them.

1. **One signed org transaction per hosted request.** A hosted handler
   authenticates and authorizes on the pool (membership resolves through the
   `user_memberships` resolver), then opens one signed transaction for the
   path's org. The guard, every read, every write and the request's audit
   record run inside it, so the write and its audit commit or roll back
   together ([Audit in the request transaction](#audit-in-the-request-transaction)).
   A write that matches no row is a 404,
   never a silent success. The rule is specified for team management and
   workspaces in
   [Organizations-and-Teams.md](Organizations-and-Teams.md#hosted-transaction-contract),
   for the vault in
   [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md#hosted-vault-storage)
   and for the executor share in
   [Executor-Enrollment.md §3.4.1](Executor-Enrollment.md#hosted-storage-of-the-policy-and-the-decision-log).
2. **Writing handlers take their guard as a write.** A row lock taken by a
   no-op UPDATE (for example `lock_team_in_org`) stops a concurrent delete
   from committing between the check and the write under READ COMMITTED. It
   also makes the SQLite transaction write-first
   ([State-Persistence.md](State-Persistence.md#concurrency-and-locking)).
3. **A read whose absent row means "permissive default" must be signed.**
   Under forced RLS an unsigned read sees no row, so it silently answers the
   default. The executor policy read is the case in point
   ([Executor-Enrollment.md §3.4.1](Executor-Enrollment.md#hosted-storage-of-the-policy-and-the-decision-log)).
4. **Cross-org reads go through a capability-keyed resolver.** The share
   permalink resolves by `(session_id, token)`
   ([Session-Sharing.md](Session-Sharing.md#hosted-storage-and-resolution)).
   A forge webhook delivery resolves its install by an id the forge proves:
   a GitHub delivery by the `installation.id` of a payload whose App-level
   signature has been verified, a GitLab delivery by the install id and the
   routing secret of the hook URL the server registered
   ([External-Conversation-Routing.md](External-Conversation-Routing.md#webhook-receivers-network--us)).
   There is never a lookup by token alone, and never a cross-org listing.
5. **Grant the narrowest statement set.** A column-only UPDATE of just the
   columns a write changes (`issued_svids.revoked_at`,
   `resource_branches.last_seen`, and on `workspaces` the team and the
   enrollment columns, never its key or its organization). No DELETE where a cascade would cross the
   floor ([Task-Resource-Management.md](Task-Resource-Management.md#hosted-ledger-ownership)).
   INSERT-only on append-only audit chains.
6. **A principal that cannot sign gets a policy scoped to it, and the org
   predicate moves into its statements.** The gateway's policies are `true`,
   so its claims match `(executor_id, org_id)` against the tenant of the SVID
   the connection presented
   ([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
   "Command-delivery contract"), every lease statement it runs (claim, renew,
   release) names the lease's organization, and every inventory statement it
   runs (replace, clear, listing, hash, health diff) names the organization
   ([Executor-Enrollment.md §6.8](Executor-Enrollment.md#feature-set-storage)).
7. **Every nullable tenant column states what NULL means.** NULL must never
   mean "visible to every org". It means a local or deployment row
   (`resource_intents`, `resource_branches`) or an unstamped single-user row
   (`executor_features` on SQLite). It never means "owned by a user": a
   user-owned row lives in a user-scoped relation (rule 10).
8. **An executor id alone does not name an executor.** An attested executor
   id is the cloud instance id, which is not unique across organizations. So
   every hosted reader of executor state runs in the requesting org's signed
   transaction (the inventory endpoints, placement, the chat-install placement
   info and the cross-agent directory;
   [Executor-Enrollment.md §6.8](Executor-Enrollment.md#rest-endpoints)), and
   every structure or statement outside one is keyed by
   `(executor_id, org_id)`: the gateway's ownership lease, its presence rows
   and live connections, its fleet registry (heartbeat counters and the HTTP
   CONNECT relay, which refuses an id that names more than one organization's
   connected executor), the session routes it drops on a disconnect, its
   command claims and dispatch, and the inventory statements of rule 6
   ([Executor-Enrollment.md §6.7.1](Executor-Enrollment.md#671-presence-state-machine-and-connection-interrupt-handling),
   [Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways)).
   The reconciler's lease liveness reads only the presence of the lease's own
   organization in a multi-tenant deployment: the REST heartbeat lets any
   member of an organization create that organization's presence row under
   any executor id, which must not keep another organization's instance
   alive.
9. **A row the signed context cannot see is never evidence that it is
   gone.** Under forced RLS a missing row and another organization's row look
   the same. A decision that must fail closed treats both as unconfirmed.
   Organization deletion is the case in point: an executor whose host lease
   the deleting organization cannot see, or a host the substrate has not
   confirmed gone, keeps the saga at executor termination and is recorded as
   an operator-action failure; billing is not closed
   ([Platform-Commercial.md](../platform/specs/Platform-Commercial.md#organization-deletion-is-a-saga-not-on-delete-cascade)).
   The same organization-scoped lease store refuses an intent on a lease id
   another organization already holds, so a provisioning request cannot create
   a substrate resource that no lease of its own records. Absence is proven
   only by something that sees every row: an executor that **no** lease of
   any organization records is resolved by inserting a terminal lease under
   its host's lease id, which only the primary-key check can let succeed, and
   which also fences out a provisioning request still in flight
   (`LeaseStore::withdraw_unprovisioned`). Likewise the organization's
   resource ledger is cleared only by the clearing function, which sees
   every intent on the organization's branches; an intent that is live, or
   that another owner hung off one of those branches, keeps the saga at
   executor termination (or at `purging`, if it went live after the
   cutover).

10. **A user-owned row is isolated by its user, never by a NULL
    organization.** A relation whose rows belong to one user, independent of
    any organization, is keyed by `user_id` alone and forced with the
    platform's user scope (`ah_user_isolation`, `user_id = current_user_id()`),
    and every accessor signs the user (`security::set_user_context`, the HMAC
    proof `set_scoped_context('user', …)` verifies). A relation whose rows
    belong to a user inside an organization keeps the forced tenant floor and
    adds the user as a RESTRICTIVE policy scoped to the request role, so a
    request signed for the organization alone reaches none of them. The
    personal and organization vaults are the case in point
    ([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md#hosted-vault-storage)).

11. **A hosted server never runs a tenant's session, and never reads or
    writes its own disk for one.** Every path that creates a session places it
    on one of the creating organization's own executors, and the server's own
    executor claims nothing. Every route that reads or writes a session's or a
    task's workspace (task state under `.ah/`, snapshots, seek, branches,
    inspections) sends the operation to the executor that holds the
    workspace, resolved from the placement in the organization's signed
    transaction; an executor that is not connected is
    `503 executor_unavailable`, never a fallback to the server's disk. See
    [Hosted session placement](#hosted-session-placement) and
    [The server's own filesystem](#the-servers-own-filesystem).

12. **A content hash is not a capability.** The AgentHarborFS blob store is
    content-addressed and shared by every organization, so naming a hash
    proves nothing about who stored it. A tenant reads a blob only if a
    snapshot or branch of its own contains it, or an import of its own holds
    it: the upload carried it, or the import fetched it from its source and
    verified it. A hash that an import's manifest merely names is never the
    importer's, and neither are the store's presence answers for it
    ([Cross-Machine-Branch-Sharing.md](AgentHarborFS/Cross-Machine-Branch-Sharing.md#lazy-blob-fetch)).

13. **Every surface that names a hosted resource by id binds it the way the
    REST routes do.** The ACP gateway resolves its caller exactly as the REST
    tenant middleware does, membership re-verified on every method, and
    applies the REST session routes' ownership rule to every method that
    names a session. Another organization's resource answers exactly as a
    missing one ([ACP tenant binding](#acp-tenant-binding)).

14. **No durable row stores a usable credential.** A credential the server
    mints for an executor is minted at dispatch and never kept in the row that
    lets a replica recover the work. No durable command carries a credential
    value at all: the command carries a single-use reference to a grant that
    holds the credentials sealed with a key no database holds, bound to the
    command, its executor and its organization. The executor redeems it over
    its own SVID-authenticated connection when the run starts, the first
    redemption burns it, and it expires with the command
    ([Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways),
    "No long-lived secrets in durable payloads"; [Engines](#engines)).

### Audit in the request transaction

☐ M14 in
[Hosted-Tenant-Isolation.milestones.org](../milestones/Hosted-Tenant-Isolation.milestones.org).

A hosted write and its audit record commit together: no committed write is
unaudited, and no audit row describes a write that rolled back. This is the
audit half of rule 1, and every hosted handler that audits follows it.

- **Same scope: the row itself.** When the audit row belongs to the scope the
  request transaction is signed for (a team-management change and its
  `admin_audit_log` row, an organization-vault event and its `audit_events`
  row, an executor-policy decision and its `policy_decision_log` row), the
  transaction inserts the row.
- **Another scope: an intent.** When the audit row belongs to another scope
  (a personal-vault event: the transaction is signed for its user, the row
  for the platform's system tenant), the transaction inserts an **audit
  intent** into an outbox relation of its own scope: the row's fields, the
  target scope and a unique intent id. The outbox relations are
  `audit_outbox` (class R, on `org_id`) and `user_audit_outbox` (class S, on
  `user_id`); the request login holds INSERT on them, and SELECT and DELETE
  only for delivery.
- **Delivery.** A delivery step writes the audit row in a transaction signed
  for the target scope, then deletes the intent in a transaction signed for
  the intent's scope. The handler runs it right after its request commits; a
  periodic sweep lists the intents left behind through a SELECT-only policy
  of `ah_session_delivery_worker` and delivers each on `ah_request`, signed as
  above. The audit row carries the intent id under a unique key, so a
  delivery retried after its insert committed writes no second row. An
  intent is never dropped: the sweep exports the age of the oldest one as a
  metric.
- **A failed audit fails the request.** When the audit row or the intent
  cannot be inserted, the transaction rolls back with the write, and the
  request answers `5xx`.

## Hosted session placement

A hosted deployment runs every tenant session on one of the organization's
own executors, never on the server. A tenant's long-lived Manager ACP host is
such a session: it runs on one of the tenant's executors, and the server only
relays its ACP stdio
([Manager-Agent.md § The long-lived ACP agent host](Manager-Agent.md#the-long-lived-acp-agent-host-claude-code-acp-agy),
"Where"). This follows from two specs:

- Hosted executor isolation is mandatory: "a fresh VM/microVM (or equivalently
  strong sandbox) per session", with per-session credentials delivered after
  placement
  ([Platform-Commercial.md](../platform/specs/Platform-Commercial.md),
  _Hosted executor isolation is mandatory (no opt-out)_).
- The server "does NOT mutate user filesystems"; the executor spawns agent
  processes and materializes workspaces
  ([API.md §Single-topology architecture](REST-Service/API.md#single-topology-architecture-persistent-executor--server)).

The implementation is `crates/ah-rest-server/src/hosted_placement.rs`. It is
the only code that decides where a hosted session runs, and the only code that
runs a placed session's lifecycle.

### Deployment modes

| Mode          | Deployment                                                                                                    | Session creation                                    |
| ------------- | ------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| `Local`       | Single-user; multi-tenant without the platform; the hosted shape's local identity fixtures                    | The server's executor runs the session              |
| `OrgExecutor` | Multi-tenant platform deployment with `platform.byo_executor_enabled`                                         | Placed on an executor of the organization           |
| `Unavailable` | Real hosted deployment (multi-tenant, platform, no identity fixtures) without `platform.byo_executor_enabled` | Refused with `503`; nothing can run a session there |

In both hosted modes the server's `TaskExecutor` claims nothing and refuses to
start or resume a session (`TaskExecutor::with_local_execution_allowed(false)`).
This is defence in depth. A path that ever wrote an unplaced `queued` row would
leave a session nobody runs, never one the hosted server runs. Before this,
the R1 fix for O18 skipped only sessions with a placement mark or a
`hosted_executor_assignments` row, so every unplaced path ran on the server.

### Paths

| Path                                                      | Candidates                                                                                                                   | Preferred executor                                 | Nothing qualifies                                                             |
| --------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- | ----------------------------------------------------------------------------- |
| `POST /api/v1/tasks`, engine `native`                     | The org's live executors serving the active team, matching the task's `requires`                                             | `agentHarbor.executorId` pins (the only candidate) | `503` (nothing connected), `409` (unmet)                                      |
| `POST /api/v1/tasks`, engine `manager-harness`            | As `native`                                                                                                                  | As `native`                                        | As `native`                                                                   |
| `POST /api/v1/tasks`, engine `agent-harbor`               | Refused with `400`                                                                                                           | —                                                  | —                                                                             |
| `POST /api/v1/sessions`                                   | The org's live executors serving the active team                                                                             | The executor the named task already runs on        | `503`                                                                         |
| `POST /api/v1/tasks/{id}/sub-sessions`                    | The task team's executors, matching `requires` of the task AND the work                                                      | The executor the task already runs on              | `409 no_matching_executor`                                                    |
| `POST /api/v1/tasks/{id}/operations`, `script`/`workflow` | The task team's executors advertising `operations.program` (a `workflow`: its pinned `<name>@<digest>`), matching `requires` | The executor the task already runs on              | `400 unsupported_operation_kind` (none reachable), `409 no_matching_executor` |
| Task-graph nodes (`GET`/`PUT .../graph`)                  | As `POST .../sub-sessions`: a node is admitted as a sub-session                                                              | The executor the task already runs on              | The node fails, naming `unmet`                                                |
| `POST /api/v1/sessions/{id}/branch`, `/session-branch`    | The parent's executor only, forked from the parent's snapshot there; see below                                               | —                                                  | `503 executor_unavailable`                                                    |
| ACP `session/new`                                         | The org's live executors serving the caller's active team                                                                    | —                                                  | `503`                                                                         |

The candidate set is read in the organization's signed transaction: the
gateway presence resolver returns only the organization's own leases bound to
its own issued SVIDs, and the capability matcher reads only its own inventory
rows (design rule 8). Another organization's executor is never a candidate.
Neither is another person's self-enrolled executor: every connected candidate
passes the Fleet Connect M1 owner predicate
([Executor-Enrollment.md §2.4.5](Executor-Enrollment.md)), applied to the
placing principal. That principal is the task's owner for task work, and the
authenticated user for `POST /api/v1/sessions` and ACP. The predicate runs
even when the work names no requirement and the executor advertises no
inventory. Nor is a per-session VM's identity ever a candidate, pinned or
not: its issuance is session-scoped
([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)),
and the candidate set admits only a lease bound to an `executor`-scoped
issuance (`ExecutorGatewayStore::list_active_for_team_on`; the local matcher
applies the same scope). The gateway delivers such an identity nothing but
its own session's work.
A managed executor passes one more rule (Batch K2b; owner decisions of
2026-10-28,
[Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains),
"Managed executors"). "Managed" is a class the platform mints into a managed
host's enrollment token and the issuance records (`issued_svids`, D4); a
`Hello` cannot claim it. For a managed-class candidate, and only for one,
placement reads the issuance in the organization's signed transaction and
the host's own report: a host bound to a single principal takes that
principal's work only; an unbound Windows host takes nobody's (D6); an
unbound host otherwise takes work only when it runs each session in a guest
of its own (`session.shape`) or its session account cannot become root
(`session.root_access`). When the only candidates are managed hosts the rule
refuses, the placement answers `409` with the refusal's code
(`managed_windows_host_not_single_principal`,
`managed_host_sessions_not_isolated`). Every other executor (BYO, operator,
personal) is a candidate exactly as described above, and its labels are
informational.
When nothing is connected, a sub-session's `409` names the pseudo-feature
`executor.connected`. `unmet` names what is missing, never which executors were
considered
([Task-Orchestration-SDK.md §Requirements, not resources](Task-Orchestration-SDK.md#requirements-not-resources)).

The workspace path of a placed session is a path on its executor. The server
neither validates it against its own allowed prefixes nor reads it. That is
why a sub-session prefers the executor its task already runs on: the workspace
it inherits exists only there. A sub-session placed on another executor works
on a copy of the task's `.ah/` state that the server keeps in step with the
task's ([Task state on more than one executor](#task-state-on-more-than-one-executor)).

### Placement is atomic with the session

The `sessions` row, its `task_launch_params` row and its
`hosted_executor_assignments` row commit in one signed transaction of the
session's organization (`place_session`). No replica ever sees a `queued`
session without the executor it was placed on, so the R1 window closes: the
row was committed before its assignment, and only the creating replica's
memory held the placement mark. A failed placement leaves no session behind.
If a later step of the same request fails (marking the task `running`,
registering parent fan-out, caching), the request withdraws its placements:
the assignment becomes `cancelled`, so no replica dispatches it, the session
ends `failed`, and so does the task.

### Execution, finalization and recovery

A placed session is dispatched through the durable command queue to its
executor. The executor's `ExecuteAgent` result ends the **session**
(`completed` when the agent exited 0, otherwise `failed`) and its assignment
(`succeeded`/`failed`). The task is then reconciled from **all** of its
sessions by the rule the local executor applies
(`final_task_status_from_session_records`). A sub-session or
task-bound `POST /api/v1/sessions` session that finishes while the task's own
session still runs leaves the task running. A task whose sessions were all
spawned through the SDK is not reconciled from them: the manager that drives it
ends it (`ah exec` closes the task it opened on every path out), so a round
whose sessions have all ended while the manager arranges the next ends neither
the task nor its SDK credential. A task already terminal (a user
cancelled it) keeps its status. A task-less session has nothing to reconcile.

Jobs start only after the session's other records exist. For a task, that
means after the task is `running`; otherwise a session that finished first
would reconcile a final status that the handler then overwrote.

After a restart every replica resumes every incomplete assignment, task-bound
or task-less (`recover_jobs`). Enqueue is idempotent by the assignment's
command id, and terminal updates converge. A session whose task was cancelled,
or which itself ended `cancelled` or `stopped`, has its command cancelled
instead.

### Assembled prompts

A placed agent session gets the prompt Agent Harbor assembles for its role
([Enabled-Practices.md → Prompt assembly](Enabled-Practices.md#prompt-assembly))
exactly as a session the server's own executor runs: the server assembles it
through the same function (`crate::session_prompt`), records it in
`session_prompt_snapshots`, and the executor delivers it to the agent
unchanged. Assembly happens once, when the session is placed
(`hosted_placement::place_session`), before its row exists: from the request
that creates it — a task request's Extension selection, its per-role
selections (`extensions.roles.<role>`) included, is consumed there and kept
nowhere in memory — at the configuration scope the session will have (its
organization, team, workspace and repository), or from its parent's recorded
snapshot for a sub-session and its parent's snapshot for a fork. The snapshot
is recorded in the same signed transaction that writes the session's row, its
launch parameters and its placement, so no placement exists without its
prompt. Every dispatch — the first, or one a replica recovers after a restart
— reads that row and sends it in the command as `ExecuteAgent`'s
`prompt_snapshot` (the JSON document, instruction text and never a
credential), not in the request the assignment stores, and assembles nothing.
An assembly failure refuses the creating request (`422`, naming the reason)
and nothing is placed.

An executor built before the field would ignore it and run the agent without
its instructions. So a session whose role is a built-in one is placed only on
an executor that advertises `sessions.prompt_snapshot`
([Executor-Enrollment.md §6.8](Executor-Enrollment.md#68-capability-advertisement)),
on every path above that places agent work (`POST /api/v1/tasks` with engine
`native`, `POST /api/v1/sessions`, `POST .../sub-sessions` and task-graph
nodes); nothing qualifying is the path's usual refusal, naming the capability.
A role the deployment configured itself is known only once the prompt is
assembled, so placement then checks that the chosen executor advertises the
capability and refuses (`409`, naming it) otherwise; every dispatch checks it
again before it sends the snapshot, and fails the session if the executor no
longer advertises it. The executor refuses a snapshot it cannot verify
(`prompt_snapshot_refused`) before anything runs. The `manager-harness` agent
receives none.

Resumes reuse the snapshot. The continuation of an archived session that a
single-user hub places on an enrolled executor
(`POST /api/v1/sessions/{id}/continuations/launch`,
[Fleet-Session-Archive.md §5](Fleet-Session-Archive.md)) records its source's
snapshot byte for byte when it is placed, and its `ResumeAgent` carries it in
`prompt_snapshot`; when the source has one, the continuation is placed only on
an executor that advertises `sessions.prompt_snapshot`. The executor applies
the system text again on the agent's own system-prompt channel (Claude Code's
`--append-system-prompt` or `--system-prompt`), which is not part of the
transcript it resumes; what rode the source's first user turn (the task
fragments, and the system text of an agent with no such channel) is in that
transcript already, and is not repeated. A native session resumed in place
(`POST /api/v1/native-sessions/resume`, FSA7b) was never recorded by the hub,
so it has no snapshot and its `ResumeAgent` carries none (an executor refuses
one that does): Agent Harbor adds no prompt to it, and the resumed run has only
what the agent's own resume restores from its store.

`session_prompt_snapshots` is a request-signed tenant relation on hosted
PostgreSQL: forced row-level security keyed by `org_id`, SELECT and INSERT for
the request login, nothing for either worker.

### Engines

`manager-harness` is placed like `native`. The executor runs the harness as
its `manager-harness` agent (`ah_executor_control_proto::MANAGER_HARNESS_AGENT`),
against the hosted API, with credentials the command carries after placement:

- a task-scoped SDK token (`AH_SDK_TOKEN`), minted when the command is
  dispatched, by the replica that dispatches it, for the task the session's
  durable row names (`hosted_placement::dispatch_request`). It is never part
  of the request the assignment stores for recovery, and it expires with the
  dispatch (24 hours, the command's TTL). Every replica signs SDK tokens with
  the deployment's `AH_SDK_TOKEN_HMAC_KEY`, so a token verifies on whichever
  replica the front door routes the harness to, and after a restart; a hosted
  server refuses to boot without the key;
- the API base, which is the canonical front-door origin plus `/api/v1`, never
  the server's loopback (`AH_SDK_BASE_URL`);
- `AH_TASK_ID`;
- the manager session as the fan-out parent (`AH_PARENT_SESSION_ID`).

None of these is in the durable command. The dispatch seals all of them into
an executor credential grant (`executor_credential_grants`, class G) bound to
the command, its executor and its organization, with the deployment's
`AH_EXECUTOR_CREDENTIAL_KEY`; the command carries only the grant's single-use
reference (`executor_routing::seal_execute_agent_credentials`). When the
executor starts the run it redeems the reference over its own
SVID-authenticated connection; the executor gateway, which holds the same key,
releases the credentials only for that executor and organization, only while
the command is in flight and unexpired, and only once
(`ah_local_db::ExecutorCredentialGrantStore::redeem`). A dispatch recovered
after a restart re-seals and re-references a command still waiting for
delivery, and the stopped server's reference no longer redeems; a delivered
command keeps the reference its executor holds. A finished command keeps
neither its reference nor its grant. The regression is
`hosted_byo_executor_credentials_reach_the_executor_only_through_a_single_use_reference`.

The harness is an SDK client: with these credentials it spawns the task's
work as sub-sessions (`POST /api/v1/tasks/{taskId}/sub-sessions` with
`Authorization: AhSdkToken`), which are placed on the task's fleet like any
other sub-session
(`hosted_byo_manager_harness_spawns_a_placed_sub_session_through_the_sdk`).

The harness's LLM endpoint is the executor host's
(`AH_MANAGER_HARNESS_LLM_ENDPOINT`), because a hosted task request carries no
provider credentials.

`agent-harbor` runs the TypeScript loop driver inside the server process. It
is superseded
([Long-Horizon-Task-Execution.md §TypeScript Loop Driver](Long-Horizon-Task-Execution.md#typescript-loop-driver-orchestration)),
so it is not ported to executors. A hosted deployment refuses it with `400`
before any side effect, naming the workflow commands that replace it.

### The server's own filesystem

A hosted server never reads or writes its own filesystem for a tenant. A
hosted session's workspace path, and a hosted task's, name a directory on the
organization's executor and are never validated against the server. Reading
them here once handed whatever the hosted server held at that path to the
tenant (through a snapshot's manifest and blobs; measured at `853221c89`), a
seek materialized files next to it, and the task-state routes kept a shadow
`.ah/` there that two organizations naming one path shared (measured at
`8af42124e`). Batch P1 refused all of them with `501`. Since Batch E1 every
route that has an executor to ask is served by the executor that holds the
workspace (`crates/ah-rest-server/src/hosted_workspace.rs`):

- **Where the workspace is.** A session's workspace is its mount path on the
  executor it was placed on (`hosted_executor_assignments`, read in the
  session organization's signed transaction). A task's `.ah/` state is in the
  task's workspace (`tasks.workspace_path`) on the task's executor: the
  executor its earliest placed session runs on, the one its sub-sessions
  prefer because "the workspace it inherits exists only there"
  ([Paths](#paths)). Every hosted task places its root session atomically with
  the task, so a hosted task always has one; the state outlives the session,
  as the workspace directory on the executor host does.
- **The verb.** The server sends one executor-control request,
  `PullRpcRequest::Workspace { session_id, root, op }`
  ([Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations)),
  through the durable command queue to that executor. `root` comes from the
  server's own durable record, never from the request; every path is
  relative, validated lexically here and again on the executor, which
  confines it below the root without following a link out of it, and accepts
  a write only below `.ah/`. A write is a compare-and-set on the executor
  against what the route read, so a writer on another replica in between is a
  `412`, never a lost update; writes, snapshots and forks run behind the
  executor's command journal.
- **Authorization** is the route's own: the task or session is read in the
  caller's organization (and team) before anything is resolved, so another
  organization's resource answers exactly as a missing one, and organization
  B naming the same workspace path as A reaches B's own executor's workspace.
- **Availability.** An executor with no live gateway lease for the
  organization is `503 {"code": "executor_unavailable"}` before anything is
  enqueued; one that does not answer in time is the same.
- **The root is the tenant's choice, so the executor bounds it.** The
  workspace path a member names at task or session creation is checked here
  lexically only (absolute on some platform, no `..`, no control character):
  this server does not know which directories an executor serves. The
  executor serves a root only inside the directories it serves session
  workspaces from (by default only the session identity's own home and its
  default agent workspace; its operator names more), never one of its own
  directories (its enrollment state and SVID key, its database and snapshot
  stores, its recordings, its configuration) nor a directory containing one,
  checked canonically, and the same for an `ExecuteAgent` `cwd`. It runs every
  operation as the identity it runs that session's agent as, so an operation
  can never read or write what the session's own agent could not, and it
  refuses a configured session identity equivalent to the daemon itself
  ([Executor-Enrollment.md §2.3.3](Executor-Enrollment.md#233-the-identity-an-agent-session-runs-as));
  its `git` ignores the repository's configured programs; and a seek or a
  fork never writes through a link
  ([Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations)).
  Before this, naming the daemon's state directory as a workspace handed its
  SVID private key to a snapshot's blobs (read from the code at the first E1
  review, fixed before E1 landed).

The routes:

- the task state: `GET`/`PUT /api/v1/tasks/{id}/loop-state`,
  `GET`/`PUT /api/v1/tasks/{id}/graph` (and so graph-node admission),
  `GET`/`PUT`/`POST /api/v1/tasks/{id}/memory/{file}` and its search,
  `POST /api/v1/tasks/{id}/milestones/append` (the executor rewrites the
  milestone file with the server's own code),
  `/api/v1/tasks/{id}/context-files[/{name}[/append]]` (`taskContextFiles` are
  checked lexically against the workspace path at task creation), and a
  thinking assistant's report persisted to the task's context or memory file;
- the workspace inspections, each the server's own code run by the executor
  on its disk: `GET /api/v1/tasks/{id}/diff` (git), `GET
/api/v1/tasks/{id}/milestones`, `POST /api/v1/sessions/{id}/resolve-path`,
  the editor stash (below `.ah/stash/`) and a sub-session's named worktree
  (`workspace: { path }`);
- the snapshots: a session's `fs-snapshots`, `moments` and `checkpoint`, and
  the `sessionId` form of `POST /api/v1/snapshots`, are taken in the
  executor's own AgentHarborFS snapshot service, which holds them; the server
  keeps only the registry entry (`fs_snapshots`, provider
  `agentharborfs-executor`, organization-scoped), from which the session's
  timeline is built. `GET /api/v1/agentharborfs/snapshots/{id}/manifest` and a
  blob read naming the snapshot (`?snapshot={id}`; the executor releases a
  blob only from a snapshot that contains it, design rule 12) are served by
  the executor, and `POST /api/v1/sessions/{id}/seek` materializes the view
  beside the workspace on the executor. Since Batch E2 the generic snapshot
  routes resolve such a snapshot through the same registry entry:
  `GET /api/v1/snapshots` lists the organization's executor-held snapshots
  with its own (filtered by `sessionId` as the server's are), and
  `GET /api/v1/snapshots/{id}` answers the registry's record, neither asking
  the executor; `GET /api/v1/snapshots/{id}/diff` is computed by the executor
  (both snapshots must be the same session's, else `400`);
  `DELETE /api/v1/snapshots/{id}` and
  `POST /api/v1/sessions/{id}/fs-snapshots/reclaim` (after the same pinning
  guard as locally) ask the executor to delete the snapshot and then remove
  its registry entry, which is why the request role holds `DELETE` on
  `fs_snapshots` (its forced tenant floor confines that to the
  organization's own rows). A blob read without `?snapshot` is answered from
  the server's own store only (an import's blobs, say), which never holds an
  executor's content: in a hosted deployment a blob it does not hold is `404`,
  and the answer names the `?snapshot=` form, because a content hash alone is
  still not a capability (design rule 12);
- the session branches ([Branches](#branches)).

Still refused with `501`, after authorization, because there is no executor
to ask: the git-worktree fallback of the session file and diff routes (a
session with no executor placement, or an external share that skips the
executor), and the `workspacePath` filters of `GET /api/v1/snapshots` and
`GET /api/v1/branches`, which would probe this server's own directories
(`refuse_server_filesystem`). In `POST /api/v1/snapshots`, the
`workspacePath` form still admits only the root of a repository the
organization registered; no tenant-facing route writes a repository root.

The session store does not record a hosted session's Git inspection either
(`session_git`): at every status change it ran Git in the session's
workspace path on the server and pinned the captured commits there with
`git update-ref`, so a hosted session placed over a server checkout wrote
refs and objects into it.

Semantic search admits only a registered repository root, as
`POST /api/v1/snapshots` does. Feedback content for a hosted task is kept in
the server's own per-organization store, never under the task's workspace
path.

The loop-state projections of a single task (Batch E2) are read from the
task's executor: `GET /api/v1/tasks/{id}` reads `.ah/loop-state/loop-state.json`
there for `loopState`, `phase`, `executiveSummary`, `iteration` and the
loop-state session ids; `GET /api/v1/tasks/{id}/sessions` (and the sessions
`GET /api/v1/tasks/{id}/events` follows) reads the same file and
`.ah/loop-state/task-config.json` for the loop's own sessions and its startup
session; `GET /api/v1/tasks/{id}/features` reads
`.ah/loop-state/feature-catalog.json`. Only those standard files are read (a
local server's fallback to the newest loop-driver dump directory walks the
workspace, and is not offered here), each with a bounded wait
(`HOSTED_PROJECTION_TIMEOUT`, 5 s). A projection is an enrichment of a record
the server already holds, so an executor that is not connected, does not
answer in time or fails the read leaves the projection absent and the route
answers `200` with the task's own record; it never fails the read. The
listing `GET /api/v1/tasks` keeps them absent: it would fan out one executor
round trip per task and become unavailable with one executor. Nothing is ever
read from the server's own disk.

### Task state on more than one executor

A hosted task's `.ah/` state is in its workspace on the task's executor
(above). A session of the task placed on another executor works in a
workspace on _its_ executor: a sub-session or graph node whose `requires` only
another executor of the task's fleet meets ([Paths](#paths)), a task-bound
`POST /api/v1/sessions` session, or a branch of such a session. Its agent
reads and writes `.ah/` there ([Agent-Memory.md](Agent-Memory.md): memory is
edited directly as files), in a different directory on a different machine.
Since Batch E2 the server keeps the two in step: the task's state is copied
into the session's workspace when the session starts and merged back when it
ends (decided by the owner on 2026-10-16, rather than having such a session
reach the state only through the SDK routes). The implementation is
`crates/ah-rest-server/src/hosted_task_state_sync.rs`.

- **Who is synced.** A session is synced when it belongs to a task with a
  workspace path and the executor it was placed on is not the task's executor
  (the executor of the task's earliest placed session). Its **replica** is its
  workspace on that executor: the executor and the session's workspace mount
  path there. Sessions of the task on the same executor and in the same
  directory share one replica. A session on the task's own executor in
  another directory (a fork, a linked worktree) is not synced, as locally.
  Nor is a `script`/`workflow` operation's execution session
  ([Operation executions on an organization's executor](#operation-executions-on-an-organizations-executor)):
  it runs no agent, its program runs in the workspace on the executor it was
  placed on as that workspace is, and an interrupted run is retried on any
  capable executor of the fleet, which a copy-in waiting for the task's
  executor would hold back (`execute_agent_cwd` names no replica for an
  `ExecuteOperation`).
- **What is synced** is the task state: everything below `.ah/memory/`,
  `.ah/graph/` and `.ah/loop-state/` (to the listing depth limit of
  [Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations)),
  and the regular files directly in `.ah/` (the auto-discovered context files)
  except `*.toml`, which are the checkout's own recipes and configuration.
  Nothing else below `.ah/` is: not the editor stash, the AgentHarborFS
  backstore, session-git refs, nor `.ah/sync/`, where the sync keeps its own
  records. A file over the 4 MiB transfer limit is not synced; it is reported
  like a conflict (below), so its absence on the other side is visible.
- **Copied in at start.** Before the session's `ExecuteAgent` is dispatched,
  the server reconciles the replica with the task's workspace (below). The
  first reconcile of a replica is a copy: the replica's synced files become
  the task's (each task file is written there, each synced file only the
  replica has is removed, and the session's log names every path that was
  replaced or removed). A session recovered after a restart whose agent had
  already started is not copied in again. While either executor is not
  connected the copy is retried, with backoff, for up to 15 minutes; then the
  session fails with that reason, and it never starts on state it was not
  given. An answer retrying cannot change (the executor refused the path, the
  root does not exist) fails the session at once.
- **Merged back at the end.** When the agent run ends, whatever its outcome,
  the server reconciles again before it marks the session's placement
  finished. The session's status and its task's are recorded first, so a
  merge that has to wait does not hold the task open. The pending merge is
  durable: the placement (`hosted_executor_assignments`) stays `merging`
  until the merge has landed, every replica resumes a `merging` placement
  after a restart (`hosted_placement::recover_jobs`), and a merge that cannot
  reach either executor is retried with backoff (1 s, doubling to 5 minutes)
  for as long as it takes. A merge is never dropped: the first failed attempt,
  and each later one whose reason differs, is logged on the session, and so
  is the merge that lands. A merge-back never copies: with no base (below)
  it removes nothing, a file only one side has is carried to the other, and
  a file both sides hold differently is a conflict.
- **The base.** Each replica has a base: the content both sides agreed on at
  its last reconcile. It is kept on the task's executor, out of the
  session's reach, below `.ah/sync/replicas/<key>/` (`<key>` is the BLAKE3 of
  the executor id and the replica's path): `base.json` maps every synced path
  to its BLAKE3, and `base/<path>` holds the agreed content of each text file.
  A base copy whose hash is not the one `base.json` records is not trusted:
  that file is reconciled as if it had no base.
- **The reconcile.** For every synced path on either side, with `b` the
  base's hash, `t` the task's and `x` the replica's (each possibly absent):

  | Condition                 | Action                                                                                    |
  | ------------------------- | ----------------------------------------------------------------------------------------- |
  | `t = x`                   | nothing; the base becomes `t`                                                             |
  | `x = b`, `t ≠ b`          | the task changed it: the task's file is written to the replica (or the replica's removed) |
  | `t = b`, `x ≠ b`          | the session changed it: the replica's file is written to the task (or the task's removed) |
  | both changed, a text file | a three-way line merge of `b`, `t` and `x`; a clean merge is written to both sides        |
  | both changed, otherwise   | a conflict                                                                                |

  A text file is a `.md`, `.markdown`, `.txt` or `.org` file whose three
  versions are UTF-8 and whose base content is known; memory is markdown. The
  structured files (`loop-state.json`, `graph.json`, every other file) are
  never merged textually: the side that changed one wins, written with the
  compare-and-set the loop-state route's `If-Match` performs (the expected
  content's BLAKE3, which is that route's ETag), and two concurrent changes
  are a conflict. Every write and removal expects exactly the content the
  reconcile read. When another writer changed the file in between (an agent,
  an SDK route, a reconcile on another replica of the server), the reconcile
  starts over (up to five times in one attempt), so nothing written in
  between is overwritten. `base.json` is replaced the same way, last.

- **A conflict is recorded, never resolved by losing a version.** The task's
  version stays in place, and the replica is brought back to it, so the two
  sides agree again. The session's version is kept beside the task's, on the
  task's executor, as `<stem>.sync-conflict-<session>[-<n>]<extension>`; when
  the session removed the file there is no version to keep, and the removal is
  only recorded. Each conflict is logged on the session (a `warn` log event
  in its event stream, `GET /api/v1/sessions/{id}/events`, naming the path,
  what each side did and the copy). The copy is task state like any
  other file: the memory and context-file routes list it, and it is synced. A
  file over the size limit keeps each side's version where it is and is
  logged the same way.
- **Transfers.** Every transfer is a workspace operation
  ([Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations)),
  addressed through a placement read in the organization's signed
  transaction (the session's for the replica, the task's earliest session's
  for the task's workspace) and run on each executor as the identity that
  placement's agent runs as. Paths are confined below `.ah/` on both sides;
  files are listed with their BLAKE3, written and removed by compare-and-set
  behind the executor's command journal. The server holds one file at a time
  in memory while it moves it, and writes nothing to its own disk.
- **Known limits.** A replica whose executor never comes back keeps its merge
  pending, logged on the session, until it does. Two tasks naming the same
  directory on an executor share its `.ah/`, as they would locally.

The regressions are
`a_sub_session_on_another_executor_works_on_the_tasks_state_and_merges_it_back`
(two executors of one organization, the sub-session placed on the second by a
requirement only it meets: the copy before the agent starts, a clean memory
merge, a structured file, a removal, a conflict kept as a copy, a file the
sync never touches, and organization B's executor reached by none of it) and
`a_merge_that_cannot_reach_the_tasks_executor_waits_and_survives_a_restart`
(a session that ends while the task's executor is disconnected stays
`merging`, and its merge lands after a new server instance recovers it and
the executor reconnects).

### The server's own credentials

A hosted server never lends a tenant its own credentials. Wherever it acts on
a location a tenant supplies, it acts with no credential the server's account
holds, so a tenant cannot name a resource only the server can read and
receive it. The rule is the credential counterpart of
[the server's own filesystem](#the-servers-own-filesystem): a tenant's
declaration must not make the server read what only the server may read.

The repository state fetcher's multi-tenant mode, which the workspace feed
consumes, is the one such fetcher today
([Repository-State-Fetcher.md § Credentials](Repository-State-Fetcher.md#credentials),
[Workspace-Feed.md](Workspace-Feed.md#what-the-feed-carries); amended in
RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._: before RSF-M2 the feed's commit
sweep fetched for itself, under the same rules). On a multi-tenant server it
fetches the repository URLs tenants' workspace memberships declare, and every
Git process it runs, its local reads of its mirrors included, starts from an
empty environment: only `PATH`, the locale, the TLS trust anchors and the egress
proxy are kept; `HOME` and `XDG_CONFIG_HOME` are a fresh, empty, private
directory; no system or global Git configuration is read, so no credential
helper, `~/.git-credentials`, `~/.netrc` or `http.extraHeader` applies; no
Kerberos ticket cache, askpass program, prompt or SSH agent is reachable. SSH
URLs are refused, because an SSH fetch always authenticates. A private
repository the fetcher cannot be served a credential for is reported
unreachable with Git's reason, and nothing is recorded for it
(`ah_rest_server::workspace_feed`, "Whose credentials, whose network"; tested
by `a_multi_tenant_sweep_does_not_lend_the_servers_credentials` and
`a_multi_tenant_sweeps_git_processes_carry_no_ambient_credentials`).

A tenant's private repository is reachable with that tenant's own credential
(RSF-M2, decision (c) of 2026-11-26 by operator, relayed via
promotions/main-manager/fm-mgr; amended in RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._): the credential reference the tenant's workspace membership names
for the repository, whose secret the operator keeps in the organization's
own directory of the server's repository credential store
(`<project-materializer-dir>/credentials/<org-id>/`). The fetcher serves it
to one round's Git through a broker scoped to that repository's vetted URLs,
never an argument, the environment, a file or a log, and never for another
organization's remote ([Repository-State-Fetcher.md § Credentials](Repository-State-Fetcher.md#credentials),
"Per-tenant credentials"; tested by
`a_tenants_private_remote_is_fetched_with_its_own_credential_only`). It is a
credential the tenant's operator provisioned for that tenant, not the
server's, so the rule above holds. Any credential reference in the tenant's own
organization may be used; it need not be released through admission.
_Approved 2026-12-01 by ZK (which credentials a tenant's private repository may use)._ A single-tenant server's repositories are
its operator's, and it fetches them with the operator's credentials.

### The server's network position

A hosted server never lends a tenant its network position either. A fetch of a
URL a tenant supplies leaves from inside the server's network, which reaches
what no tenant should: loopback services, the private network the server runs
in, an internal anonymous Git server, the cloud instance-metadata service at
`169.254.169.254`. Letting the tenant choose that destination is a server-side
request forgery (SSRF), so a multi-tenant server connects to a destination a
tenant supplies (a URL it fetches, or a host and port it opens a connection to)
only at **globally routable** addresses, unless its operator allow-lists the
host or network. This is the network counterpart of
[the server's own credentials](#the-servers-own-credentials).

One classifier decides what is global, for every server-side connection to a
supplied destination (`ah_rest_server::outbound_address`): the repository state
fetcher below, the egress proxy of the project materializers' fetches
([Workspace-Repositories.md](Workspace-Repositories.md#project-materializer-protocol),
"Isolation of each operation"), the GitLab install flow's `platform_base_url` guard, and the chat
channels' install validation and workers, which connect to a tenant's IMAP and
SMTP hosts (Email), IRC server and Matrix homeserver. Each resolves the host
once, refuses it when any resolved address is not global and not allow-listed,
and pins the connection to the vetted address. Not global, and refused: `0.0.0.0/8`,
loopback (`127.0.0.0/8`, `::1`), private (`10.0.0.0/8`, `172.16.0.0/12`,
`192.168.0.0/16`), link-local (`169.254.0.0/16`, the metadata address
included, and `fe80::/10`), carrier-grade NAT `100.64.0.0/10`, the IETF
protocol assignments `192.0.0.0/24` and `2001::/23` (Teredo included),
documentation (`192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`,
`2001:db8::/32`, `3fff::/20`), benchmarking `198.18.0.0/15`, the 6to4 relay
`192.88.99.0/24`, multicast (`224.0.0.0/4`, `ff00::/8`), reserved
`240.0.0.0/4` and broadcast, unspecified `::`, unique-local `fc00::/7`,
site-local `fec0::/10`, discard-only `100::/64`, local-use NAT64
`64:ff9b:1::/48`, SRv6 SIDs `5f00::/16` and the deprecated IPv4-compatible
`::/96`. The IPv6 forms that reach an IPv4 address — IPv4-mapped
`::ffff:0:0/96`, NAT64 `64:ff9b::/96` and 6to4 `2002::/16` — are judged by the
IPv4 address they embed (IANA's IPv4 and IPv6 special-purpose address
registries). Any other IPv6 address outside the global unicast space
`2000::/3`, which IANA has not allocated or has reserved, is refused too.

The repository state fetcher's multi-tenant mode, which the workspace feed
consumes, applies the rule to tenant repository URLs
([Workspace-Feed.md](Workspace-Feed.md#what-the-feed-carries); amended in
RSF-M2, _Approved 2026-12-01 by ZK (RSF-M2 as built, amendments 38 to 43)._: the feed's commit sweep, which did
this before RSF-M2, now runs no fetch of its own). Before a
repository's network commands run, the fetcher resolves its host once and
refuses the repository when **any** resolved address is not global and not
allow-listed: it is reported unreachable with the host, the address and its
class and the configuration key that would admit it, the refusal is logged,
no request is sent and nothing is recorded. The fetch is then pinned to the
vetted addresses, so a DNS answer that changes between the check and the
connection (DNS rebinding) cannot reach a refused address: an `http`/`https`
fetch passes `http.curloptResolve=<host>:<port>:<addresses>`, which seeds
libcurl's resolver cache so it connects to those addresses and resolves
nothing itself (Git 2.34 or later; the sweep checks the version and refuses to
fetch with an older Git, which would ignore the option silently); a `git://`
fetch connects to the vetted address literally (the daemon then sees the
address, not the name, in its `host=` field, so a daemon that serves virtual
hosts by name is reached over HTTP(S) instead). Redirects are not followed
(`http.followRedirects=false`, which also disables `http-alternates`): their
destination is chosen by the remote after the check and would be connected
to unpinned, so a remote that redirects — a renamed repository included —
fails visibly instead. Tested by
`a_multi_tenant_sweep_refuses_a_loopback_repository_by_default`,
`allow_listing_the_address_lets_the_multi_tenant_sweep_fetch_it`,
`a_host_name_resolving_to_loopback_is_refused`,
`the_fetch_is_pinned_to_the_vetted_addresses` and
`a_redirect_to_a_refused_host_is_not_followed`.

The operator admits an internal forge with `workspace-feed.fetch-allow` in
the server's TOML configuration ([Configuration.md](Configuration.md)): host
names (trusted with whatever they resolve to), addresses and CIDR networks.
When the operator routes the sweep through an egress proxy (`https_proxy` and
the other proxy variables the sweep keeps), the proxy makes the connection and
resolves the name itself, so the pin binds direct connections only; the check
still refuses a host that resolves to a non-global address here, and the
proxy's own egress policy must refuse non-global destinations. A single-tenant
server's repositories are its operator's, and it fetches them from anywhere,
with Git's own redirect handling.

### ACP tenant binding

ACP `session/new` takes its organization from the authenticated identity only
(the JWT `org_id` claim). A client-supplied `tenantId` is ignored and logged.
In a multi-tenant deployment, an API key or an anonymous connection carries no
organization and is refused. `session/list` lists exactly what
`GET /api/v1/sessions` lists for the same caller: the caller is resolved as
below, and the listing is the caller's organization's sessions of its active
team plus the organization-level ones
(`SessionStore::list_sessions_for_team`); before Batch S2 it listed every
team's sessions
(`hosted_byo_acp_session_list_is_scoped_to_the_callers_active_team`). In a
real-hosted deployment both re-verify the caller's live organization
membership on the hosted request pool, as the REST tenant middleware does
(`ah_platform_api::middleware::get_member_role`): a token whose user has left
the organization is refused. The session belongs to the caller's active team,
resolved as below, exactly as a `POST /api/v1/sessions` session does (before
Batch S1 every ACP session was organization-level, which a plain member could
then not address).

Every other ACP method that names a session is bound the same way:
`session/load`, `session/prompt`, `session/cancel` (as a request and as a
notification), `session/pause`, `session/resume`, and the extensions
`_ah/terminal/write`, `_ah/terminal/follow` and `_ah/terminal/detach`
([ACP.extensions.md](ACP.extensions.md#policy--security-hooks)). In a
multi-tenant deployment the method resolves its caller from the authenticated
JWT exactly as the REST tenant middleware resolves a Bearer request
(`middleware::tenant::resolve_jwt_caller`: the organization from the signed
claim, the role and live membership from the hosted request pool, the active
team re-verified). The session must then pass the ownership rule of the REST
session routes (`handlers::sessions::caller_may_address_session`): it belongs
to that organization; a team-owned session needs the caller's selected team,
an organization-level one organization authority. It is read through the
organization-scoped lookup the REST routes use (`require_tenant_session`).
All of this happens before the method reads, subscribes to, writes or
controls anything. Another organization's session, or a team's session the
caller has not selected, answers exactly as a session that does not exist.
Before Batch S1 these methods looked the session up by id alone, and the
session cache returned any organization's session
(issue `2026-10-12-acp-session-methods-are-not-bound-to-the-callers-organization`, fixed in `f178026e88`,
closed by S1). The regression is
`hosted_byo_acp_session_methods_answer_another_orgs_session_as_not_found`.

A subscription that `session/new` or `session/load` opened is held to the same
rule while it lives. Before a batch of events is delivered, the caller is
resolved again and every subscribed session must still pass the ownership
rule; a session that fails, or every session when the caller no longer
resolves (its membership was revoked), loses its subscriptions and their
undelivered events (`reverify_subscriptions`). The check runs only when an
event is waiting, at most once a second per connection, so a revocation stops
the stream within a second. Before Batch S2 a subscription streamed until the
connection closed
(`hosted_byo_acp_subscription_stops_when_the_callers_membership_is_revoked`).

### Branches

A hosted branch runs on its parent's executor. Its workspace is the parent's
snapshot, which lives on that executor, and the
[TaskOrchestrationSDK `branchSession`](Task-Orchestration-SDK.md#branchsession)
inherits snapshot, fleet and sandbox from the source session. Locally the
server materializes the snapshot into a sibling of the parent's workspace;
done on a hosted server, that would write a tenant-chosen path there.

Since Batch E1 both branch routes, for a hosted parent:

1. resolve the snapshot against the parent's timeline, the registry of the
   snapshots its executor holds (a snapshot that is not the parent's is
   refused, as locally);
2. ask the parent's executor to fork it (`WorkspaceOp::SnapshotMaterialize`
   with purpose `fork`): the executor materializes the snapshot into a new
   workspace beside the parent's
   (`<parent of the workspace>/.ah-session-branches/<child>`) and registers an
   AgentHarborFS branch of its own for it;
3. place the child on that executor, and only there, atomically with its row
   (`place_session`), with `ExecuteAgent` running in the fork. The child
   inherits its parent's placement: that executor already passed the owner
   predicate for the parent's work, and it holds the snapshot.

The response's `workspaceMount` and `branchId` are the executor's. Another
organization's session is `404`; a parent whose executor is not connected is
`503 executor_unavailable`, before any session exists. The hosted server
materializes, writes and runs nothing.

The child carries its parent's agent conversation (Batch E2). Before the fork,
the parent's executor reads its own recording of the parent's run
(`WorkspaceOp::SessionConversation`: the AHR the executor's recorder wrote for
that session, located by the session id, never by a path the request names)
and answers the user turns it recorded. The child is launched with those
turns and then its own prompt (the injected message, or the parent's prompt)
replayed as its prompt, and the branch records
`contextReconstruction: "replay"` with a warning, exactly as a local branch
does for an agent launched without native resume arguments
([Agent-Time-Travel.md](Agent-Time-Travel.md)): an executor's `ExecuteAgent`
launch takes none, so a hosted child is restored by prompt replay, never
resumed. A parent with no recording on its executor, or none with a user turn
in it, leaves the child unseeded (no `contextReconstruction`), as a local
parent with no observed timeline does.

A fork is the child's alone until the child's session row exists. When a later
step of the branch fails before that (the fork's own answer lost to a timeout
or a dropped connection, the placement, or the request being dropped), the
server asks the executor to discard the fork
(`WorkspaceOp::ForkDiscard`: the AgentHarborFS branch registered for it, then
its directory, without following a link), as a local branch removes its
materialized copy; the parent's snapshot is kept. Once the row exists, the
fork is the child's workspace and goes with the child. The regression is
`a_hosted_branch_whose_placement_fails_leaves_no_fork_behind`.

### Operation executions on an organization's executor

A `script` or `workflow` task operation
([Graph-Workflows.md](Graph-Workflows.md#shared-operation-api)) runs as an
execution sub-session whose program is the operation's pinned script or
registered command, not an agent. A hosted deployment places it like any
sub-session, on the task's fleet, but only on an executor that advertises
`operations.program`, and hands that executor an `ExecuteOperation` command
rather than `ExecuteAgent`
([Graph-Workflows.md, Operation executions on an organization's executor](Graph-Workflows.md#operation-executions-on-an-organizations-executor)).
The two kinds are offered for a task only while such an executor is
reachable; otherwise `GET /sdk` lists `session` and `wait` and a request for
either kind is `400 unsupported_operation_kind` before anything is recorded.
An execution sub-session that cannot be placed is `409 no_matching_executor`
before any record, which the operation records as `blocked`.

The rules of this section hold for it. The command carries no credential and
the program's environment is built from nothing. Registered workflow commands
are the organization's own: its executors register and advertise them, the
operation pins the advertised digest, and a hosted server refuses to start
with a server-side `[operations.workflow-commands]` (its programs would be
files on the server, and its registry the operator's). The run's outcome
reaches the operation's row only through the dispatching replica's request
authority, signed for the operation's organization; the executor never
touches the database. The regressions are
`hosted_operations_run_scripts_and_workflows_on_the_orgs_executor` and
`hosted_operation_executor_crash_blocks_or_retries_like_a_local_executor`
(`crates/ah-rest-server/tests/hosted_boot_pg.rs`).

## Resolved spec conflicts

### The org→cell directory tables

[State-Persistence.md](State-Persistence.md#schema-ownership-index) lists
`org_cell_routes` among the durable-HA relations that must be tenant-registered.
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md#scaling-evolution-a-cell-based-topology-target)
says the org→cell directory holds routing and identity-discovery metadata
only, never tenant execution state.

The two statements answer different questions, and the converged catalog
satisfies both:

- The directory never holds tenant **execution** state. A directory incident
  can misroute a request, but it cannot corrupt session, lease or billing
  data. That is the HA spec's failure-domain claim, and it is unchanged.
- Every directory row is still **keyed by an org**. It reveals which orgs
  exist, their home cell, their routing epoch and any move in flight. In the
  cell database, `org_cell_routes`, `org_cell_route_cache` and
  `org_cell_route_history` are therefore class U: forced floor, gated
  maintenance SELECT, no serving authority (`UNSERVED_TENANT_TABLES`). Their
  only accessor today, `OrgCellDirectory`, runs on local SQLite and in the HA
  check harnesses, never against a converged hosted database.

**Proposal (needs owner confirmation).** The org→cell directory as global
edge infrastructure is deferred. When it ships, the edge must resolve an org
before any org context exists, so the directory will not be served through
per-org RLS. It will instead have its own principal and a declared non-org
scope in the registry, like `server_nodes`. Until then the cell-local copies
stay class U.

### `instance_leases`

The durable lease layer is product genesis DDL, and the platform schema creates
the same relation for a standalone platform deployment. Its only hosted
accessor is the platform's managed-executor orchestrator together with the
organization-deletion saga; the product's reconciler, operations worker, crash
recovery, safety controller and cloud-VM launcher open the daemon's local
SQLite database, and the REST switch-OS orchestrator is not installed in
hosted serving. The relation is therefore class P: registered in the platform's
`TENANT_SCOPED_TABLES` and converged by `rls.sql` (Batch 10).

Every lease statement of the orchestrator (provision, stop, start, terminate,
the host-lease read) and of organization deletion runs through
`ah_local_db::LeaseStore::for_org`: one transaction per store operation,
signed for the organization the caller authorized, with the store's own
`org_id` predicate on every statement as well. The auto-stop sweep scans idle
hosts across organizations through the audited, SELECT-only maintenance
context and writes each lease signed for that host's organization. No
principal holds cross-organization write authority on the relation: no hosted
reaper reconciles leases today (the reconciler runs in the local daemon), and a
future hosted reaper gets its own named worker policy when it is designed
([milestone M7](../milestones/Hosted-Tenant-Isolation.milestones.org)).

The request role holds SELECT, INSERT and UPDATE only. No accessor deletes a
lease, and a deleted lease would hide a live billable host from reconciliation
and from organization deletion.

The session-instance deadline column `expires_at` (Batch K2b, product
migration `20261102000100`; the platform schema adds it with
`ADD COLUMN IF NOT EXISTS`) is covered by the same table-level grants and
policy. A `managed_executor_host` lease leaves it NULL; the hosted relation
holds no `session_instance` lease today.

### `org_deletion_jobs`

The platform schema first kept the relation out of request row-level security
as an "operator control-plane table", while the DELETE endpoint, the status
endpoint and the background sweeper all reached it unsigned on the request
pool, so any request transaction could list, complete or delete another
organization's deletion job. The owner decided (2026-09-24) on an org policy
plus a worker-pool sweeper, which is what
[Platform-Commercial.md](../platform/specs/Platform-Commercial.md#organization-deletion-is-a-saga-not-on-delete-cascade)
now specifies and Batch 13 converged:

- The relation is class P, in the platform's `TENANT_SCOPED_TABLES`, with the
  standard forced floor on its text `org_id`. The request role holds SELECT,
  INSERT and UPDATE; DELETE and TRUNCATE are withheld
  (`REQUEST_REVOKED_TABLE_PRIVILEGES`), because a job is the durable record of
  a requested deletion and one of the retained evidence categories.
- Every job statement (enqueue, status, `requested_by`, each state
  transition, the failures list, completion) runs in a transaction signed for
  the job's organization, with the `org_id` predicate as well. Signing needs
  only a valid organization UUID, so a requester still reads the job after
  the organization's other rows are purged.
- The sweeper's scan for open jobs is the only cross-organization access. It
  runs on the worker pool, as `ah_worker`, through the SELECT-only
  `ah_worker_org_deletion_sweep` policy (`state <> 'completed'`), the one
  entry of the platform's read-only worker registry
  (`WORKER_CROSS_ORG_READ_POLICIES`). The worker writes nothing: the sweeper
  drives each job on the request pool, signed for that job's organization,
  exactly as the DELETE request does. Hosted serving therefore requires a
  third login, `AH_WORKER_DATABASE_URL`; `ah-rest-server` already had one (the
  delivery worker, which may `SET ROLE ah_worker`), and the platform access
  point now requires one too.

### The vault storage

The vault relations first held both of the spec's owner kinds in one relation
each: a NULL `org_id` meant the user's personal vault. No row-level security
policy can isolate that shape (an organization policy hides every personal row
from its owner; a user policy cannot keep two organizations apart), and the
platform registry refuses nullable scope columns. The relations had no row
security, the request login held full DML on them, and `ah-vault-sync` ran
unsigned. Every organization-vault request failed in hosted mode: its
membership guard compared the `uuid` `org_members.org_id` with a text
parameter (a server error), and unsigned it would have seen no row of the
forced relation anyway (a 403). Its audit rows were lost to `audit_events`'
row security. The owner decided (2026-09-24) on split
storage, which Batch 9 implemented:

- Migration `20261004000001_vault_storage_split` (both backends) moves every
  personal row to `user_vault_devices`, `user_vault_objects` and
  `user_vault_team_members`, keyed by `user_id`, and leaves the organization
  rows in `vault_*` with a NOT NULL `org_id` that leads each unique key. The
  directory's key, which omitted the organization, gains it.
- Product convergence owns both families, as for every product relation the
  platform router reaches (`workspaces`): the platform does not create them,
  and only the post-platform pass can narrow the platform's schema-wide
  request grant. Personal relations are class S; organization relations are
  class R with RESTRICTIVE owner policies.
- `ah-vault-sync` runs each request in one transaction signed for its user
  and, for an organization vault, its organization (`begin_vault_tx`); the
  membership guard (an active membership in an active organization) runs
  inside it, and so does each audit row: an organization-vault row directly,
  a personal-vault event as an intent delivered to the system tenant
  ([Audit in the request transaction](#audit-in-the-request-transaction)).
  It receives the platform signer through its `VaultTransactionContext` trait.
- No worker principal holds anything: no background or cross-user path reads
  or writes the vault. The product's `TeamMembershipStore` reads the
  organization directory on the local daemon's SQLite database only.

### `executor_gateways`

The HA spec's DDL for `executor_gateways` first had no organization column.
The genesis schema had added a nullable `org_id`, `team_id` and `svid_serial`,
and migration `20260928000001_executor_gateways_control_plane` removed the org
and team columns, following the owner's 2026-09-24 decision that the relation
stays pure control plane.

That left the ownership lease keyed by the executor id alone, while an
attested executor id is the cloud instance id, which is not unique across
organizations: a second organization's executor under the same id fenced the
first one's connection out on one gateway, and was refused on another. On
2026-10-01 the owner decided to key the lease by organization instead.
Migration `20261001000001_executor_gateways_org_lease` adds `org_id text NOT
NULL` and makes the key `(cell_id, executor_id, org_id)`; the HA spec's DDL
says the same. The column has the type of its authority,
`issued_svids.tenant`, and of `commands.org_id`, which the command claim
compares with it; it has no foreign key, like those two. On upgrade a row
whose `svid_serial` names an issuance of its own executor takes that
issuance's tenant (a live lease keeps its owner and epoch), and every other
row, which holds no live connection, is deleted; the SQLite relation, which a
workstation migrates when it opens its database, is rebuilt empty. The
relation is now class G
in the registry: the forced floor keyed on `org_id`, no request access, the
gateway through its constant-`true` policy, and signed requests through the
presence resolver.

## ☐ Planned: one PostgreSQL database per tenant

**Operator requirement (2026-11-17, Zahary Karadjov):** each tenant of the
commercial platform gets its own PostgreSQL database, instead of shared
tables under row-level security. The requirement applies to hosted and
on-premise deployments alike. The operator gave two reasons:

- Moving a tenant to an on-premise PostgreSQL stays simple.
- It keeps open the option of encrypting a tenant's database with keys the
  Agent Harbor team cannot read, for example a database inside an
  AgentHarborOS confidential VM
  ([Sensitive-Store-Key-Custody.md § "An AgentHarborOS confidential VM as holder"](Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).

_Observed by:_ no relation that holds one tenant's rows is reachable
through a connection to another tenant's database.

**Earlier statements.** A database per organization was proposed before,
for confidential organizations only:

- On 2026-10-09 a decision record proposed a database per organization,
  run inside a per-organization TEE, to give both operator-zero-knowledge
  and easy on-premise migration (`platform` repo,
  `specs/Confidential-Per-Org-Databases.decisions.md`, status "Draft"; and
  its plan `specs/Confidential-Per-Org-Databases.milestones.org`, CPO.M0 to
  CPO.M9).
- In this repo it appeared as milestone M25 of
  `milestones/Credential-Automation.milestones.org` (commit `e72f3290f23d`),
  which was then moved to the platform repo (`7782da47769d`).
- The decision record asks this spec to "note the per-org-DB option". This
  spec did not do so until now.
- The 2026-11-17 requirement differs in scope: it covers every tenant, not
  only confidential ones.

It is not implemented. Everything else in this spec describes the shared
database that runs today. The plan below is what changes, and where the
current design conflicts with the requirement.

**The two planes.** The relations divide by what they hold:

- **Tenant databases.** Each holds every relation whose rows belong to one
  organization: today's classes R and L, the organization's part of P, and
  its slices of G.
- **A shared-plane database.** It holds everything that spans
  organizations or must be read before an organization is known: users,
  organizations and memberships, invitations, the personal vault (class S),
  the badge relations (class B), the org→cell directory (class U),
  the replica registry (`server_nodes`) and routing indexes.

The decision record calls these the confidential per-org plane and the
content-free shared plane. Inside a tenant database `org_id` stays as a
constant column. The forced floor stays as defense in depth, with every
connection signed for that database's tenant
([Encrypted-Chat-History-Database.md § Tenant-scoped history](Encrypted-Chat-History-Database.md#-tenant-scoped-history-fsa12),
"`org_id` in a tenant's own database", gives the reasons).

### Conflicts with the shared-table design

Each item names a part of this spec, or of the code it describes, that
assumes one shared database:

1. **The premise.** The [Summary](#summary) says every replica, worker and
   gateway shares one database, and that the database enforces isolation
   by forced row-level security. Under the requirement, the physical
   database is the primary boundary, and row security is defense in depth.
   The platform's invariants that rest on the forced-RLS floor (the
   `platform` repo's Platform-Threat-Model.md §4, AC-1 and AC-2; its
   Enterprise-Control-Plane.md, "What this spec preserves (do not weaken)")
   must be restated: the floor moves from a row predicate to a
   database boundary, and stays as a predicate inside each database.
2. **The signed org context.**
   - Today a request selects its tenant's rows inside one database with
     `ah_security.set_org_context` / `current_org_id()`
     (`Database::begin_tenant_tx`, 297 call sites in `crates/`; the
     platform's `security::begin_org_tx`).
   - Under the requirement the tenant chooses a database, and so a
     connection pool, before any transaction begins. `TenantContext`
     (about 2,800 references in `crates/`) becomes a database selector
     first and a signed context second.
   - The signing key and the GUC protocol remain, with one constant tenant
     per database.
3. **The forced tenant floor.** `converge_forced_tenant_isolation` and the
   platform's `rls.sql` apply `ah_tenant_isolation` in one catalog. Under
   the requirement:
   - they run in every tenant database, where the floor admits one
     constant tenant;
   - they run in the shared-plane database for its remaining tenant-keyed
     relations;
   - the boot assertion `assert_hosted_db_safe_with_user_storage_in` and
     `ah-migrate`'s checks run against each database.
4. **What counts as a tenant table.** The catalog guardrail
   (`TENANT_SCOPE_COLUMNS` in `platform/crates/ah-migrate-hosted/tests/migration_pg.rs`)
   classifies relations by column name in one catalog. It must also assign
   each relation to a plane. In the shared-plane database, a relation with
   a tenant column becomes an exception that needs a stated reason.
5. **The class registry.** The [Registry](#registry) assumes one catalog
   where principals cross organizations through policies:
   - Class L lets the delivery worker cross organizations through named
     policies: the orphan sweep and the progress driver's scans of
     `task_operations` and `workflow_runs`, and the workspace feed's commit
     sweep.
   - Class G gives the executor gateway constant-`true` policies across
     organizations.
   - Class B gives the badge service one user's sessions in every
     organization.
   - `ah_maintenance` reads across tenants through the gated policy.

   Under the requirement each of these becomes either iteration over
   tenant databases or a projection in the shared plane. The registry
   splits into a tenant-database registry and a shared-plane registry.

6. **Principals.** PostgreSQL roles are per cluster, but grants, policies
   and connections are per database:
   - `ah_request`, `ah_worker`, `ah_session_delivery_worker`,
     `ah_executor_gateway`, `ah_maintenance`, `ah_badge_service` and
     `ah_schema_owner` need their grants converged in every tenant database;
   - a database a tenant encrypts with keys the team cannot read is out of
     the maintenance role's reach entirely, which changes the audited
     support path (Customer Lockbox).
7. **SECURITY DEFINER resolvers.**
   - `user_memberships`, `user_team_memberships` and `invitation_by_token`
     read before an organization is known, so they move to the shared
     plane.
   - `share_grant_for_session_token(p_session_id, p_token)` resolves a
     permalink with no organization in hand. It needs a shared-plane
     routing index (token to organization) or the organization in the
     permalink.
   - `chat_install_for_github_installation(p_installation_id)` and
     `chat_install_for_gitlab_webhook(p_install_id, p_secret)` resolve a
     forge webhook delivery with no organization in hand. They need a
     shared-plane routing index (forge installation id, or install id, to
     organization).
   - `executor_gateway_presence`, `executor_session_placement_is_live`,
     `compute_orders_for_enrollment`, `compute_order_record_enrollment` and
     `org_resource_ledger_clear` move into each tenant database.
8. **Cross-database references.** PostgreSQL has no foreign keys or joins
   across databases. Several tenant relations join or cascade from
   shared-plane relations: memberships and teams (`org_members`, the team
   directory), `users` (the vault directory cascades), and `orgs`. Each
   such join becomes two queries, and each such cascade becomes an
   explicit step of user or organization deletion.
9. **Lookups by id alone.**
   - Several paths find the tenant from an id: the gateway resolves an
     SVID's tenant (`authoritative_executor_tenant`, `issued_svids.tenant`);
     executor ids are cloud instance ids and are not unique across
     organizations; session-scoped tokens and permalinks are looked up by
     id.
   - Each of these needs a shared-plane index from the id to the tenant
     before the tenant's database can be opened.
   - Ids that are unique today only because one table holds every tenant
     (`sessions.id`, `chat_sessions.session_id`) become unique per tenant
     only. A tenant data move writes only into the target tenant's own
     database, so it resolves ids within that tenant
     ([Tenant-Data-Moves.md](Tenant-Data-Moves.md#identity-mapping)).
10. **Migration posture.**
    - Today `ah-migrate run --phase full-current` migrates and converges
      one database, before and after the platform pass, under one advisory
      lock.
    - Under the requirement it migrates the shared-plane database and every
      tenant database. A rollout then runs with tenants at different
      versions, a failed tenant must be retried without blocking the rest,
      and a new organization's database is created and migrated when the
      organization is created.
    - The single PostgreSQL migration set
      (`crates/ah-local-db/migrations/postgres/`) splits into a tenant set
      and a shared-plane set. Each set needs its own tracking table
      ([Database-Migrations.md § Tracking-table rule](../docs/Database-Migrations.md#tracking-table-rule-for-shared-databases)).
    - The data steps of `migrate_postgres_to_current` run in each tenant
      database.
    - The `dev` gate's fixture tests need both sets.
11. **`ah-migrate`'s convergence order.** The post-platform pass exists to
    narrow the platform's schema-wide grant
    (`GRANT … ON ALL TABLES IN SCHEMA public TO ah_request`, `rls.sql`).
    With tenant databases, the platform pass must either run in each tenant
    database or not touch them; the order of the two passes is decided
    again per plane.
12. **Pooling.** A server holds one serving pool (`state.db.pool()`).
    - PostgreSQL connections belong to one database, so a server needs one
      pool per tenant database it serves, or a pooler that routes by
      database.
    - Connections then scale with tenants times replicas, against
      `max_connections`. Idle tenants' pools must be closed, and a tenant's
      first request pays for connecting.
    - In-process caches keyed by store identity become per tenant: the
      session index's single store slot (`state.session_index.store`) and
      `ChatModelFacetCache`.
13. **Cross-organization background work.** Each of these iterates tenant
    databases, or reads a shared-plane projection, instead of one scan:
    - the delivery worker's sweeps;
    - the instance-lease reaper;
    - the organization deletion saga (`org_deletion_jobs`; deletion itself
      becomes simpler, because it can drop the tenant's database);
    - scheduled tasks;
    - per-tenant catch-up indexing;
    - usage metering (`usage_ledger`).
14. **The org→cell directory.** A tenant database becomes the unit of
    placement, and moving an organization between cells becomes moving its
    database
    ([Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)).
    This fits the requirement, but the versioned org-move record must name
    the database.
15. **Single-tenant PostgreSQL deployments.** The single-tenant open path
    (`migrate_postgres_to_current` on a single-tenant deployment) is today
    the shared schema with one tenant. It becomes one tenant database plus
    a shared plane of one organization. Whether those two may be one
    physical database on-premise is open.
16. **The vault.** The organization vault (`vault_*`, class R) moves into
    the tenant database. The personal vault (class S, keyed by user across
    organizations) stays in the shared plane.
17. **Tests.** `hosted_rls_boot.rs` and every cross-tenant negative test
    run two organizations through one request login in one database. They
    remain valid for the shared plane and as defense in depth. Each also
    needs the case where two tenants are two databases, in a harness that
    creates several databases.

The plan this conflicts with most is the platform's
`Confidential-Per-Org-Databases.milestones.org`: CPO.M3 ("Per-org physical
database + TenantContext refactor") and CPO.M8 ("On-prem migration as
sealed-DB lift"). Those milestones assume confidential organizations only.
Under the 2026-11-17 requirement they apply to every tenant. By the
operator's decision of 2026-11-17, lifting a tenant's database between
commercial deployments is specified in the platform repo's
`specs/Platform-On-Prem-Migration.md`, not in
[Tenant-Data-Moves.md](Tenant-Data-Moves.md), which covers only moves
between OSS and commercial deployments. The lift for every tenant is drafted
there, awaiting approval, in § "Tenant database lift" (platform `7ca1f49e`,
2026-11-18), with CPO.M8 widened to every tenant.

## Open decisions

- **How the shared database becomes tenant databases.** See
  [One PostgreSQL database per tenant](#-planned-one-postgresql-database-per-tenant).
  Still open: how today's shared tenants migrate (a copy per tenant, or
  dual writes); whether an on-premise single-tenant install may keep both
  planes in one database; and pooling at scale.
- **Where `access_epoch` lives and who bumps it.** See
  [Executor-Enrollment.md §3.4.1](Executor-Enrollment.md#open-decision-where-access_epoch-lives).
- **Classification of `auth_sessions.acting_org_id`** and of the untenanted
  relations with request DML. See [Enforcement gaps](#enforcement-gaps).
- **Serving model of the global org→cell directory.** See
  [The org→cell directory tables](#the-orgcell-directory-tables).
- **Who may resolve an organization deletion that stays blocked.** The saga
  holds a job at executor termination while a host lease is hidden from the
  organization (held under another organization) or a host is never
  confirmed gone by the substrate, and neither the organization nor an
  operator can release it: the maintenance plane is SELECT-only and the
  operator write role (`ah_operator_mutation`) is specified but not built.
  The same holds for a job held by the resource ledger once the organization
  can no longer act on it: at `purging` (the organization is suspended by
  then), or by an intent another organization or no organization owns on one
  of its branches.
  Needs an owner decision; see
  [milestone M10](../milestones/Hosted-Tenant-Isolation.milestones.org).

## Cross-references

- [State-Persistence.md](State-Persistence.md): the tenant-registration rule and schema ownership.
- [Durable-Execution-State-and-HA.md §4](Durable-Execution-State-and-HA.md#4-ha-team-sharded-ownership--executor-gateways): the gateway principal and the command claim.
- [Executor-Enrollment.md](Executor-Enrollment.md): the policy and the decision log (§3.4.1), inventory storage (§6.8).
- [Platform-Commercial.md §7](../platform/specs/Platform-Commercial.md#tenant-isolation-defense-in-depth-all-planes): the role model, the signed org context and the platform boot assertion.
- [Platform-Threat-Model.md](../platform/specs/Platform-Threat-Model.md): `SECURITY_SCOPED_TABLES` and the declared scope kinds.
- [PostgreSQL-Deployment.md](../docs/PostgreSQL-Deployment.md): the logins and their environment variables.
- [Database-Migrations.md](../docs/Database-Migrations.md): schema changes are new append-only migrations; posture changes are convergence.
