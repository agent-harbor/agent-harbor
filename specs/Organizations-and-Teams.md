---
title: Organizations and Teams
status: Draft
last_updated: 2026-07-22
---

# Organizations and Teams

## Summary

Agent Harbor distinguishes two entities: the **organization** and the **team**.
The organization is the customer entity — the billing account and the unit of data
isolation. ("Tenant" is that same organization in its _isolation role_; **org**
names the entity, **tenant** names the isolation mechanism — see
[Glossary.md](Glossary.md#organizations-teams--tenancy). "The organization is the
tenant.") A team is a first-class sub-unit within an organization that owns the
working resources (workspaces, dashboards, the repository catalog, sessions) and
to which executors are made available. Users are global and may belong to multiple
teams across multiple organizations. Most dashboard and list data is fetched on
the basis of the user's currently-selected team.

This spec defines that model, how it maps onto the existing organization
isolation, and how it interacts with [configuration](Configuration.md),
[org-context authority](Organizational-Context.md),
[workspaces](Workspaces.md), and the commercial platform.

## Goals

- Separate the **billing/isolation** concern (organization) from the **working
  resource ownership** concern (team), which are conflated in the single entity
  today.
- Settle the vocabulary: the entity is the **organization** (`orgs` table,
  `org_id` ownership columns); **tenant** is retained only for the isolation
  mechanism (`TenantContext`, "multi-tenant" deployment, RLS). See
  [Terminology](#terminology).
- Make **teams first-class**, realizing the model [Workspaces.md](Workspaces.md)
  already specifies ("workspaces and executors are team resources … the team is
  determined by the authenticated user's membership").
- Preserve the existing **organization isolation** (row-level security) unchanged —
  the organization remains the hard isolation boundary; team is an intra-org
  access/ownership sub-scope.
- Support **global users** with membership in multiple teams across multiple
  organizations, and an **active-team** selection that scopes the dashboards.
- Keep **billing at the organization**, with usage rolling up from teams.

## Non-Goals

- Re-keying organization isolation or introducing a second hard isolation
  boundary. The organization (`org_id`, scoped in code by the `TenantContext`
  isolation primitive) stays the RLS key; team is a sub-scope, not a security
  boundary.
- Per-team billing entities. Billing stays at the organization.
- Replacing org-context authority ([Organizational-Context.md](Organizational-Context.md))
  — team membership composes with it (see [Membership and access](#membership-and-access)).

## Terminology

Two registers of one entity, split by interpretation (see
[Glossary.md](Glossary.md#organizations-teams--tenancy)):

- **Organization / org** — the customer entity (company interpretation): the
  account, billing, membership, and the owner of teams. This is the **one noun**
  for the entity, used in specs, UI, API, and DB ownership columns. Code/DB:
  `orgs` table, `org_id` foreign keys (the product's legacy `tenant_id` ownership
  columns are renamed to `org_id`, unifying with the platform, which already uses
  `org_id`).
- **Tenant** — the same organization in its **isolation role** (SaaS
  interpretation): "multi-tenant" (PostgreSQL + RLS) vs "single-tenant" (SQLite)
  deployment, and the RLS-scoping context. Code: `TenantContext` / `TenantId`
  (`crates/ah-local-db/src/tenant.rs`) are **kept** — the isolation mechanism is
  where "tenant" is the right word; they carry the org id in its isolation role,
  so no ~1300-site rename. Never used as a noun for the entity.
- **Team** — the intra-org owner of workspaces/dashboards/sessions. `team_id` is
  an ownership **sub-scope**, never an isolation key.
- **Personal profile** — a member's own place in an organization: the owner of the
  resources that member places there rather than in a team (`owner_user_id`). See
  [Resource Ownership](#resource-ownership).

## Current State

Agent Harbor has a single organizational entity, the `tenants` table. It is
simultaneously the billing entity (subscriptions, plan, seats, `org_members`), the
isolation boundary (`TenantId` scopes every Store; RLS keys on `tenant_id` /
`org_id`), and the owner of every workspace, repository, session, and task (all
carry `tenant_id`). "Team" is not first-class: the only team construct is
`vault_team_members`, a credential-vault membership directory keyed by
`(tenant_id, team_id, member_id)` where `team_id` is a free-form string.

[Workspaces.md](Workspaces.md) already specifies the intended model — workspaces
and executors are _team_ resources, determined by membership, with executors
shared across teams — but the implementation lags: `tenant_id` is the only scope
and there is no teams table.

## Entity Model

- **Organization** (the `orgs` entity): the billing and isolation boundary. Owns
  the subscription, plan, seats, invoices, organization membership and
  organization roles (`owner` / `billing_admin` / `operator` / `viewer`), and
  organization-level settings. Remains the hard **RLS isolation key** (`org_id`,
  scoped in code by `TenantContext`). An **org admin** creates and manages the
  organization's teams.
- **Team**: a first-class entity that belongs to exactly one organization. Owns
  workspaces, dashboards, the repository catalog, and sessions/tasks (via their
  workspace). Team membership determines access to these resources. A member may
  instead place a resource in their personal profile
  ([Resource Ownership](#resource-ownership)).
- **User**: global. A user may hold organization membership in several
  organizations and team membership in several teams across them.

A team belongs to exactly one organization and cannot be re-parented across
organizations.

## Isolation and Access

The organization (`org_id`, scoped in code by the `TenantContext` isolation
primitive) stays the hard RLS/isolation boundary. **Team is an intra-org
ownership/access sub-scope**, expressed as a `team_id` column on team-owned
resources (a resource that is not a team's belongs to a personal profile; see
[Resource Ownership](#resource-ownership)). This preserves the existing
defense-in-depth organization isolation and avoids re-keying RLS, while making
"team resources" real.

Team membership is an access check _within_ an organization, never a cross-org
grant: a user may only reach a team's resources when they are a member of that
team, and the team's organization is the one whose isolation boundary applies.

## Resource Ownership

Every working resource (workspace, repository, session, task, draft, starting
point) is owned **either by a team or by one member's personal profile** in the
organization, chosen when it is created, as an organization's and a user's
repositories are on GitHub. There is no team-less organization resource.

- **Choosing the owner.** A create names its owner: a team the caller is an active
  member of, or the caller's own personal profile. A create that names neither is
  refused (`400`); one that names a team the caller cannot use is refused (`403`),
  as an explicit team selection is ([Identity and Active Team](#identity-and-active-team)).
  Clients offer the choice, preselecting the active team (or the personal profile
  when there is none). A resource created from another one (a task's sessions, a
  continuation, a fork, an imported session placed under a session) takes its
  parent's owner unless the create names one.
- **Who reaches it.** A team-owned resource is reached through membership of that
  team ([Membership and Access](#membership-and-access)). A personal-profile
  resource is reached by its owner, and by **organization operators** (the
  organization roles `owner` and `operator`, or a custom role that may operate the
  organization); any other member reaches it only through a share
  ([Session-Sharing.md](Session-Sharing.md)). Org-context grants and the share/RBAC
  checks compose with both, as for team resources.
- **Lists.** A list returns the rows of the caller's active team and the caller's
  own personal-profile rows: `AND (team_id = ? OR owner_user_id = ?)` (the second
  term alone when there is no active team). An organization operator's list adds
  other members' personal-profile rows only when it asks for them (an explicit
  owner filter); they are never mixed into a team's list.
- **Moving.** Transferring a resource to another team or to a personal profile is
  an explicit action by someone who reaches it at the destination too, as a
  GitHub transfer is; nothing moves a resource implicitly.

In a single-user deployment with no teams, every resource is the local owner's
personal-profile resource, so nothing is hidden there.

## Membership and Access

- **Organization membership** (`org_members`) maps a global user to an
  organization with an organization role. This already supports a user belonging
  to multiple organizations.
- **Team membership** (a general `team_members` relation, distinct from the
  crypto-specific `vault_team_members`) maps a global user to zero-or-more teams,
  with team roles (e.g. team admin / member / viewer) resolved independently of
  organization roles. A single user may belong to multiple teams across multiple
  organizations.
- **Composition with authority.** Access to a team-owned resource requires team
  membership **in addition to** any org-context grant
  ([Organizational-Context.md](Organizational-Context.md)) and share/RBAC
  ([Session-Sharing.md](Session-Sharing.md)) check. Team membership never widens
  org-context authority; it gates which team's resources are reachable.
- **The viewer-or-above gate.** Observing a team's sessions (the fleet monitoring stream,
  `list`, `show`; [Fleet-Monitoring.md](Fleet-Monitoring.md) § Session visibility) requires
  membership of the session's team at `viewer` or above. A session in a personal profile passes
  the gate for its owner and for organization operators
  ([Resource Ownership](#resource-ownership)). For a team with custom roles, a role counts as
  "viewer or above" when it grants at least the access of the built-in `viewer`. The gate is
  the first of three: the org-context grant `session.observe` and the `data_sources` scope
  follow it.

### Roles that only read

The organization roles `viewer` and `billing_admin` read. What they may read is decided by
the checks above and by each route; that they change nothing, but for two short lists, is
decided once, before any route:

- **Only reads.** A request of a caller whose role in the acting organization is `viewer` or
  `billing_admin` is refused with `403 Forbidden` unless its method is `GET` or `HEAD` or the
  request stands on one of the two lists below. This holds for every route of the server that
  acts in an organization, and for a route added later without anybody naming it. The role is the one
  of the organization the request acts in: a viewer of one organization still acts in another
  as their role there allows.
- **The person's own things.** Both roles set their own preferences (`PUT /user/preferences`,
  `PUT /notification-preferences`), acknowledge a notification that is addressed to them as a
  user, and register and remove their own push subscriptions (not send a
  test push, which makes the server call the address they registered). Another person's
  notification, or one addressed to a role or a session, is not theirs to acknowledge. What is
  the person's own in another sense stays refused: a proxy token, an enrolled machine, a vault
  device, a public badge. So does the read mark of a Manager conversation, which the
  organization shares.
- **The billing.** A `billing_admin` changes and ends the subscription, opens the checkout and
  the billing portal, adds and removes a payment method and sets the default one, and buys an
  extra. A `viewer` does not.
- **WebSockets.** A WebSocket is refused as well, on every path and before it opens, because
  what is sent on it is no request of its own: a session's terminal, a call's audio, a
  browser or desktop shown for remote control, and the ACP gateway, which judges the role
  again before each session method of an open connection.
- **Reads that change something.** A `GET` route that changes something is refused as well, and its `HEAD` with
  it. The server keeps these routes on one list (`CHANGING_GET_ROUTES` in
  `crates/ah-rest-server/src/read_only_roles.rs`); a new one is added there in the change that
  adds it. A route changes something when the caller can use it to alter a stored record, what
  a session or another person has, or what an outside service holds. A read after which the
  server only keeps its own books (an audit line, a cache, a counter, an entry whose time had
  run out) is a read.
- **The answer.** The refusal is a sentence for the person: it names the role, says that the
  request was not carried out, and says who can help.

A request that acts in no organization has no organization role, and these rules do not
apply to it: signing in and out, the account itself, creating an organization, accepting an
invitation. A credential of a machine or of a session carries no organization role either; what
it may do is its own rule. A single-user server has one user, its owner.

The lists are `OWN_CHANGES` and `BILLING_CHANGES` in the same file; each entry is one method
and one path. A member who starts sessions needs the role `operator`.

## Executors

Executors are enrolled at one of two scopes:

- **Org-enrolled** — automatically considered available to _every_ team in the
  organization. This lets an organization run a shared executor pool without
  per-team wiring.
- **Team-enrolled** — enrolled for a specific team. A team may still enroll its
  own team-specific executors, and a team-scoped executor may be authorized to
  serve more than one team ([Workspaces.md](Workspaces.md) §"team resources").

An executor can be enrolled for a team only when it is one of the org's own:
a managed executor of the org, or an executor whose enrollment record names the
org, in any status. See
[Hosted transaction contract](#hosted-transaction-contract).

## Identity and Active Team

Because a user spans organizations and teams, the client carries an **active
team** selection — effectively an (organization, team) pair, since the active team
fixes its organization and thus the isolation boundary. The server resolves a
default active team from membership; the client can switch among the user's teams
(across organizations).

Most dashboard and list queries — workspaces, repositories, sessions/tasks — are
**scoped to the active team**. The TUI and WebUI dashboards fetch on the basis of
the currently-selected team and offer a team switcher for users who belong to
several teams. Resources in the user's personal profile are listed with the active
team's ([Resource Ownership](#resource-ownership)).

A request with **no active team** (the user has no team in the resolved
organization, or none that passes the live membership check) addresses the
caller's personal profile only: lists return the caller's personal-profile rows
and never a team's rows, and a create may name only the caller's personal
profile.

An **explicit selection** is never a hint. A request whose `X-AH-Team` header or
`?team=` parameter names a team the caller is not an active member of is refused
`403`, whatever credential it carries, as a different `X-AH-Tenant` is
([Plugin-Framework.md](Plugin-Framework.md)); it is not narrowed to the caller's
personal profile or moved to another team. Only the stored
`acting_team_id` hint and a signed team claim fall back (to the user's first
team in the resolved organization, else to no active team), so a script never
acts in a team it did not name.

## Configuration Tiers

The [configuration system](Configuration.md) resolves values from layered sources
including database layers. Organization/team separation makes the database
org/team layer **two distinct tiers**:

- an **organization** tier (broader; lower ordinary precedence but higher
  pin-trust), and
- a **team** tier (more specific; higher ordinary precedence, subordinate to
  organization pins).

Organization pins bind the team tier
([non-overridable pins](Configuration.md#non-overridable-pins-generalized)). The
`config_fragments.scope` vocabulary is `org | team | workspace | repo` (the config
reform's `tenant` scope value is renamed to `org`), and the `ah-db://$org/…` vs
`ah-db://$team/…`
[file-reference schemes](Configuration.md#file-references-and-virtual-files)
resolve to the caller's current organization and active team respectively.

## Billing and Usage

Billing (subscription, invoices, seats) stays at the **organization**; there is no
per-team billing entity. Usage — seats and executor-hours — **rolls up from teams
to the organization** for metering, with per-team attribution available for
reporting. Commercial team management (create/rename/delete teams, assign members
and team roles, move a workspace between teams, enroll org- or team-scoped
executors) lives in the platform submodule
([Platform-Commercial](../milestones/Platform-Commercial.milestones.org)), gated platform-only,
with an OSS stub.

## Migration

**The schema is authored, not migrated.** There are no production deployments, so existing local
databases are discarded and the migration history is **flattened** rather than
extended. The `orgs` / `teams` / `team_members` tables, the `org_id` ownership
columns (renamed from the legacy product `tenant_id`), and the owner columns
(`team_id`, `owner_user_id`) are authored **directly** into the flattened schema. There is no
default-team backfill, no `vault_team_members` / `instance_leases` reconciliation,
and no in-place column rename to sequence — the schema is simply written in its
target shape.

**Placing rows that have no owner.** Unlike the schema above, rows that have
neither owner column set are migrated forward, not discarded: each such row moves
to its creator's personal profile (`owner_user_id` from the row's recorded
creator, such as `tasks.created_by_user_id` for a task and its sessions). A row
with no recorded creator is marked `placement_pending` and listed for an
organization owner to place in a team or a personal profile; until then only
organization operators reach it.

The **spec vocabulary migration** (a documentation sweep, not a data migration) is
described under [Implementation Scope → Spec vocabulary migration](#spec-vocabulary-migration).

## Implementation Scope

This section pins the concrete work, grounded in the current code. The guiding
shape: **team is a `team_id` ownership sub-scope added alongside the organization
isolation key (`org_id`, carried in code by the unchanged `TenantContext`)**,
resolved into an active-team request context and applied as an application-layer
filter — never as a new RLS boundary. The schema is authored in its target shape
(flattened migrations); the one data migration is the placement of rows that have
no owner ([Migration](#migration)).

### Core model and request plumbing

- **Team context type** — `crates/ah-local-db/src/tenant.rs`. Add a `TeamId`
  newtype and a `TeamContext { tenant: TenantContext, team: Option<TeamId> }`
  that **wraps** `TenantContext` (recommended over adding a field to
  `TenantContext`, which would touch ~1300 call sites and entangle the RLS key).
  Re-export from `lib.rs`.
- **Claim + token** — add `active_team_id` (and/or `team_ids`) to `Claims`
  (`crates/ah-rest-server/src/auth.rs` ~L283) and to the SDK token claims
  (`sdk_auth.rs`). A signed team claim is re-verified against live membership,
  exactly like the tenant claim.
- **Resolution + injection** — `crates/ah-rest-server/src/middleware/tenant.rs`.
  Widen `resolve_tenant_request` / `resolve_tenant_from_request_credentials` to
  also return the resolved `TeamContext`, and inject it as a request extension
  alongside `TenantContext` (including the default/exempt paths so extractors do
  not 500). Mirror the existing org pattern: an `acting_team_id` UI hint on
  `auth_sessions` (analog of `acting_org_id`) validated against live membership,
  falling back to the user's first team within the resolved org via a new
  `user_team_memberships($user)` SQL function (analog of `user_memberships`).
- **Client selection** — add an `X-AH-Team` header / `?team=` param mirroring the
  existing `X-AH-Tenant` (`crates/ah-rest-server/src/plugin_frames.rs`), send it
  from `crates/ah-rest-client`, and let the CLI/config pick a default team. How
  the server answers a selection of a team the caller has lost is owned by
  [Identity and Active Team](#identity-and-active-team) (☐ OT11 in [Org-Team.milestones.org](../milestones/Org-Team.milestones.org)).

### Database schema and migrations

Authored (flattened) in each set where the table lives — SQLite
(`crates/ah-local-db/migrations/`), Postgres product
(`crates/ah-local-db/migrations/postgres/`, currently a strict subset — many
product tables are SQLite-only and gain a Postgres definition here for hosted
use), and the platform schema (`platform/crates/ah-platform-api/src/schema/`).

- **Rename the entity** — `tenants` table → **`orgs`**; the product's ownership
  column `tenant_id` → **`org_id`**, unifying with the platform tables (which
  already use `org_id`). The code isolation primitive `TenantContext` / `TenantId`
  stays (it carries the org id in its isolation role). "multi-tenant"/RLS wording
  is unchanged.
- **New `orgs`** = the renamed `tenants` (the organization entity; billing/plan/
  seats columns).
- **New `teams`** — `(id, org_id → orgs(id), name, slug, status, created_at, …)`,
  `UNIQUE(org_id, slug)`; a team belongs to exactly one org (no re-parenting).
- **New `team_members`** — `(id, team_id → teams(id), org_id (denormalized),
user_id → users(id), role, status, …)`, partial-unique `(team_id, user_id)
WHERE status='active'` — modeled on `org_members`. Distinct from the crypto-only
  `vault_team_members` (which FKs its `team_id` to `teams(id)`).
- **Owner columns** `team_id` and `owner_user_id` on the owned tables, exactly
  one of them set unless the row is `placement_pending` (a `CHECK`; see
  [Resource Ownership](#resource-ownership) and [Migration](#migration)): `workspaces`,
  `repos`, `repository_catalog`, `sessions`, `tasks`, `drafts`, `starting_points`,
  session/task satellites, the scheduling/delegated tables, and the executor
  tables (see Executors). Org/billing/isolation tables (`orgs`, `org_members`,
  `subscriptions`, invoices, audit, vault, control plane, `share_grants`) stay
  org-only (no `team_id`).
- **RLS stays org-keyed** — `platform/…/schema/rls.sql`. Add `teams`/`team_members`
  to the `tenant_tables[]` array so they inherit the `org_id = current_org_id()`
  policy (hence the denormalized `org_id`). Do **not** add a `team_id` RLS
  predicate or a `current_team_id()` GUC — team filtering is `WHERE team_id = …`
  in application queries only.
- **No backfill** — the schema is written in target shape (see
  [Migration](#migration)); `instance_leases.team_id` becomes a real
  `teams(id)` reference rather than the org-id placeholder it holds today.

### Resource scoping and dashboards

Add the owner to the filter/params with the list predicate of
[Resource Ownership](#resource-ownership), and stamp the owner the create names.

- **REST list/create** — sessions (`handlers/sessions.rs` `list_sessions`/
  `create_session`), tasks (`handlers/tasks.rs` `list_tasks`/`create_task` — the
  canonical owning-scope assignment via `CreateTaskParams` + `TaskStore::create`,
  propagated to task-spawned sessions), repositories (`handlers/projects.rs`),
  workspaces (`handlers/workspaces.rs`, currently a placeholder — needs a real
  table + store + list), scheduled tasks, drafts. The backing filters live in the
  `Store::list` SQL in `crates/ah-local-db/src/models.rs`.
- **Dashboards** — TUI: `crates/ah-core/src/rest_task_manager.rs`
  (`list_sessions`) + the repositories enumerator. WebUI:
  `webui/app/src/lib/server-data.ts` (`getSessions`/`getTasks`) and the
  `index.ssr.tsx` tenant-resolution seam, where the **active-team selection and
  switcher** thread in. Extend the `crates/ah-rest-client` `list_*` methods to
  carry the active team.

### Executors (two subsystems, both org-only today)

Managed (`managed_executors`, platform) and BYO/self-hosted (`enrollment/*`,
`issued_svids`, `executor_gateways`, `hosted_executor_assignments`).

- **Enrollment scope** — add a nullable team scope to the enrollment records
  (`issued_svids`, `managed_executors`) and the `BootstrapTokenScope`; **NULL ⇒
  org-enrolled (available to every team)**. Add an `executor_team_authorizations
(executor_id, org_id, team_id)` table so a team-enrolled executor can serve
  several teams. Enrollment/provision gates additionally verify team membership.
- **Selection filters** — the capability matcher
  (`crates/ah-local-db/src/placement.rs`) currently enumerates `executor_features`
  with **no org/team filter** (a documented gap at
  `handlers/executor_features.rs`); add org+team filtering there. Extend the
  hosted path `executor_gateways.active_for_tenant` → `active_for_team` with an
  "org-enrolled OR authorized-for-team" predicate; record `team_id` on
  `hosted_executor_assignments`.
- **Leases** — stop overloading the org id into `instance_leases.team_id`
  (`crates/ah-rest-server/src/switch_os.rs`); set the real active team.

### Membership, roles, and authority composition

- **Team roles** — a `TeamPermission` matrix + resolver mirroring the org
  `role_grants` in `platform/crates/ah-platform-api/src/middleware.rs`, resolved
  per-request from `team_members` (roles resolved independently of org roles).
- **Membership store** — a first-class store over `team_members`, distinct from
  the crypto `vault_team_members` (`crates/ah-local-db/src/team_membership.rs` is
  the interim authority to model on).
- **Composition** — insert a team-membership AND-gate at the resource-access seam
  (`crates/ah-rest-server/src/grantee_resolver.rs`): access =
  `team_member ∧ org-context authority ∧ share/RBAC`. Do **not** fold team
  membership into `OrgContextAuthority2` (that would widen authority).
- **Naming trap** — three unrelated "team" concepts coexist: (a)
  `platform/…/team_handlers.rs` + `platform/src/team/*` are actually an
  **org-member** manager (consider renaming to "Members"); (b)
  `vault_team_members` is a crypto key directory; (c) the spec's real team is
  net-new. Keep them separate.

### Commercial WebUI team management

Additive to the existing platform seam (`@agent-harbor/platform-contract/*` +
`<PlatformOnly feature="teams">` + capability flag). New platform-submodule
surfaces + OSS stubs + new `/api/v1/orgs/:org_id/teams…` routes for: team CRUD
(org-admin gated), member/role assignment, move-workspace-between-teams,
org-vs-team executor enrollment, and a team switcher fed by an extended
`/api/v1/user/me` + `PlatformContext` (wire the existing account-menu team-list
placeholder to real data).

#### Hosted transaction contract

In hosted mode `teams`, `team_members`, `executor_team_authorizations`,
`managed_executors`, `org_members`, `workspaces` and `issued_svids` are
forced-RLS on the org
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry)). The serving
pool is the non-owner request role, which sees nothing outside a signed org
transaction. Every team-management route therefore follows the same shape:

1. **Authenticate and authorize on the pool.** Org membership and the
   `AdminOrg` check resolve through the `user_memberships` SECURITY DEFINER
   resolver, which needs no org context.
2. **Open one signed org transaction for the path's org** (platform
   `security::begin_org_tx`). The team guard, every read and every write run
   inside it. No statement of the request runs on the bare pool after this
   point.
3. **A writing handler's guard is a write.** `lock_team_in_org` is a no-op
   `UPDATE teams SET status = status` on an active team of the org. It row-locks
   the team until commit, so a concurrent rename or delete cannot commit
   between the guard and the write under READ COMMITTED. It also makes the
   SQLite transaction write-first
   ([State-Persistence.md](State-Persistence.md#concurrency-and-locking)).
   Another org's team, a missing team and a deleted team all match no row,
   and all answer 404.
4. **A write reports its real outcome.** A rename, delete, role change, member
   removal, workspace move or enrollment revoke that matches no row answers
   **404**, never a silent 204 or 200. Creating a team is one
   `INSERT … ON CONFLICT (org_id, slug) DO NOTHING`, and a suppressed row is a 409.
5. **Audit inside the transaction.** The `admin_audit_log` row is inserted
   inside the transaction, so the change and its audit commit or roll back
   together
   ([Audit in the request transaction](Hosted-Tenant-Isolation.md#audit-in-the-request-transaction)).
   An early refusal drops the transaction, which rolls it back.

The workspace list and the workspace move (`GET /api/v1/orgs/:org_id/workspaces`,
`PATCH …/workspaces/:workspace_id/team`) follow the same contract. The request
role may read the org's workspaces and write only the `team_id` of a workspace
and of the rows it owns: it can neither rename a workspace nor re-home it to
another org.

**A move takes the workspace's resources with it.** A team owns sessions and
tasks through their workspace ([Entity Model](#entity-model)), so the move sets
the destination `team_id` on the workspace and, in the same transaction, on
every row the workspace owns: its sessions and tasks with their satellites,
drafts and starting points, and the scheduled and delegated work that launches
into it. Team access is checked per request against live membership, so from
the commit the destination team's members reach the workspace's sessions,
running ones included, and the source team's members no longer do. A move never
leaves a workspace's resources under two teams.

**Enrolling an executor for a team** accepts only one of the org's **own**
executors. The executor id must name either a `managed_executors` row of the
org, or an `issued_svids` enrollment record whose `tenant` is the org, whatever
its revocation status (`require_org_executor`). Anything else is a 404 that
writes no authorization and no audit row. A foreign id cannot be told apart
from a missing one. `executor_team_authorizations.executor_id` has no foreign
key, because an executor id names a row in one of two relations, so this
check is the only thing that stops an admin from authorizing an arbitrary
string. The `issued_svids` read runs in the signed transaction and compares the
`tenant` text against the org's canonical lowercase UUID.

**Accepting an invitation that names a team** runs in the invitee's signed
transaction for the invitation's org:

- The seat check locks the org row `FOR NO KEY UPDATE`. `FOR UPDATE` would also
  block the `FOR KEY SHARE` lock that every foreign-key check on an
  `orgs`-referencing INSERT takes, and would deadlock with a concurrent
  team-management write.
- The team step locks the team row with the same write guard
  (`try_lock_team_in_org`), so a concurrent team delete either waits for the
  accept or has already committed.
- **If the team is gone** (deleted, or never in this org), the accept still
  succeeds with **200**. It applies the org membership only, adds no team
  membership, consumes the invitation and logs the skipped team. The invitee
  joined an org, and the missing team is not an error on their side.

### Configuration tier split

Split the config reform's combined org/team layer into distinct organization
and team tiers, and rename the `config_fragments.scope` value `tenant` → `org`
(final vocabulary: `org | team | workspace | repo`; `ah-db://$org/…` vs
`ah-db://$team/…` already anticipate the split). Depends on the config reform's
DB-source milestone.

### Spec vocabulary migration

A documentation sweep, in impact order: `Proposed-Database-Schema.md` (the
structural source: rename the ownership column `tenant_id` → `org_id` and ADD
`team_id` on repos/workspaces/tasks/sessions/…), then `Configuration.md` +
`Organizational-Context.md` (split the org/team layer; `scope` value `tenant` →
`org`), `REST-Service/API.md` (resource-listing scope), `WebUI-PRD.md` +
`Scheduled-Tasks.md` (dashboard/list scope), `Executor-Enrollment.md` (org-vs-team
enrollment), `CLI.md` (`--tenant` selection → active team). The vocabulary settles
into a clean three-way split (see
[Glossary.md](Glossary.md#organizations-teams--tenancy)): the customer **entity →
org** (billing, membership, ownership columns `org_id`, the `orgs` table);
**team-owned resources → team**; and **tenant** is retained only for the isolation
mechanism (`TenantContext`/`TenantId`, "multi-tenant" deployment, RLS, per-tenant
quotas) — never as an entity noun. The four previously-ambiguous scope-tier specs
are **resolved toward team** (see [Resolved decisions](#resolved-decisions)).
`platform/specs/` is the **anchor** that defines org — not a migration target;
only additive team-management work touches it. Leave false positives alone
(cloud-provider tenancy, illustrative examples).

### Resolved decisions

- **Context type — `TeamContext` wrapper.** `TeamContext { tenant: TenantContext,
team: Option<TeamId> }`; the `TenantContext` isolation primitive is unchanged.
- **The four ambiguous scope-tier specs resolve toward team** (the RLS isolation
  key and org-level billing/installs are the only exceptions):
  - `Notification-Routing.md` — the "tenant-wide default" precedence tier becomes
    a **team-wide** tier (`owner_scope='team'`, `?scope=…team`); `recipient`
    isolation stays org.
  - `External-Conversation-Routing.md` — the `(tenant, workspace)` binding pair →
    **`(team, workspace)`**, and "Pick a tenant" onboarding → **active-team**
    selection; the org-level chat _installs_ and tenant DEK stay org.
  - `Delegated-Agent-Layer.md` — delegated-agent **ownership** (workspaces/
    sessions, `delegated_agents`) and the `delegated_agent.admin` authority →
    **team**; isolation key stays org.
  - `Inbound-Agent-Policies.md` — "tenant-scoped rule" → **team-scoped rule**.
- **Team roles — `team_admin | member | viewer`**, resolved independently of org
  roles. No org-role→team-role backfill mapping is needed (no existing data — the
  schema is authored fresh; see [Migration](#migration)).
- **No data backfill** — existing databases are discarded and migrations
  flattened; `orgs`/`teams`/`team_members`/`org_id`/`team_id` are authored directly
  in target shape.

## Cross-References

- [Workspaces.md](Workspaces.md) — workspaces and executors as team resources.
- [Configuration.md](Configuration.md) — configuration tiers, pins, and the
  `ah-db://` file-reference schemes; the org/team layer split.
- [Organizational-Context.md](Organizational-Context.md) — org-context authority
  that team membership composes with.
- [Session-Sharing.md](Session-Sharing.md) — share/RBAC that gates resource
  access alongside team membership.
- [Platform-Commercial.milestones.org](../milestones/Platform-Commercial.milestones.org) —
  commercial organization/team management and billing.
