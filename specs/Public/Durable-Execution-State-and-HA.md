<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Durable Execution State, Reaping, and Active-Active HA
status: design
last_updated: 2026-06-18

---

## Summary

The AH server provisions execution substrate on demand — ephemeral
cloud VMs (one per session, via the SC13 Cloud-VM-Adapters), devcontainers,
local VMs, and (for k8s/Nomad) pods/jobs. Today the binding between a
session and the instance it provisioned lives **in memory** and is, per
[State-Persistence.md](State-Persistence.md), *"volatile by design — lost
on server restart or crash."* That creates three coupled problems:

1. **Leaked instances.** If the server crashes (or is hot-upgraded)
   between "instance created" and "instance destroyed", the instance
   keeps running — and, on a paid cloud, keeps billing — with nothing in
   any durable store that remembers it exists.
2. **No high availability.** Runtime state (session→instance bindings,
   fleet membership, the launcher) is single-process and in-memory, so a
   server is a single point of failure and cannot be run as a redundant
   set.
3. **Upgrades are a special-cased crash.** A hot upgrade tears the old
   process down and brings a new one up; without durable instance state
   the new process cannot adopt in-flight work or reap what it can't.

This document specifies the shared fix: a **durable instance-lease
layer** with crash-safe write-ahead invariants, a **tag-based
reconciler/reaper**, and a **team-sharded active-active HA** topology —
an active-active fleet in which each team is owned by a single replica at
a time, which keeps the durable state safe without per-row distributed
consensus.
It also records the decision to **not build a custom node autoscaler**
and to delegate node scaling to standard substrate tooling while AH owns
session *placement* and an optional predictive *warm pool*.

The adapter substrate for the reconciler already exists: the
[Cloud-VM-Adapter-Protocol](Cloud-VM-Adapter-Protocol.md) defines a
tagged `list` returning `{vm_id, cloud_resource_uri, state, tags,
session_group_id}` with AND-combined tag filters, and mandates (exit code
`47`) that the daemon "treat the state as unknown and reconcile via
`list` on the next opportunity." What is missing is the server-side lease
table, the reconcile loop that consumes it, and the fencing discipline.

## Goals / non-goals

**Goals.**

- No orphaned billable resource survives a crash/upgrade undetected:
  every instance that might cost money or need cleanup has a durable
  record *before* it is created, and is provably reaped if abandoned.
- Multiple AH server replicas run **active-active** against one shared
  state store; ownership is **sharded by team** (each team owned by one
  replica at a time), so no two replicas ever double-act on the same
  session/instance, and a replica failure is handled by reclaiming its
  shards.
- Crash recovery and hot-upgrade recovery are the **same** reconcile
  path, with a tunable salvage window that re-adopts still-reachable
  executors instead of killing them.

**Non-goals.**

- A custom node/VM autoscaler (see [§7](#7-autoscaling-decision)).
- Cross-region active-active with a globally-distributed database; the
  initial target is a single regional shared Postgres with multiple
  server replicas. Multi-region is future work.
- Replacing the existing per-substrate launchers; this layer wraps them.

## 1. The durable instance-lease model

An **instance lease** is the durable record of "AH asked a substrate to
create something that must eventually be destroyed." One lease per
provisioned unit (cloud VM, devcontainer, pod, Nomad alloc, local VM). It
is the single source of truth for cleanup and the join key for
reconciliation.

```sql
CREATE TABLE instance_leases (
  lease_id            TEXT PRIMARY KEY,          -- ULID; also stamped into the substrate as a tag
  tenant_id           TEXT NOT NULL,
  session_id          TEXT REFERENCES sessions(id) ON DELETE SET NULL,
  session_group_id    TEXT,                      -- batch/fleet grouping (adapter `session_group_id`)
  orchestrator        TEXT NOT NULL,             -- aws-ec2|gcp-compute|…|kube-pod|nomad-job|devcontainer|tart
  -- lifecycle state machine (see §2)
  state               TEXT NOT NULL,             -- intended|creating|running|draining|terminating|terminated|failed
  desired             TEXT NOT NULL,             -- running|terminated   (the goal the reconciler drives toward)
  -- substrate identity, learned as it becomes known (may be NULL right after intent)
  cloud_resource_uri  TEXT,                      -- provider-canonical id/ARN/self-link
  vm_id               TEXT,                      -- adapter-level id
  executor_id         TEXT,                      -- SPIFFE id once enrolled (joins `executors`)
  region              TEXT,
  -- shard key (see §4): the lease is owned by whichever replica currently
  -- owns this team's shard. Ownership + fencing live on the `shards` row,
  -- not per-lease.
  team_id             TEXT NOT NULL,             -- shard key (joins shards.team_id)
  -- bookkeeping
  cost_estimate_usd_per_hr REAL,
  last_seen_at        TEXT,                      -- last time the reconciler confirmed it alive via `list`/heartbeat
  attributes          TEXT,                      -- JSON: instance type, image ref, starting-point id, etc.
  created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX idx_leases_team ON instance_leases(team_id);
CREATE INDEX idx_leases_session ON instance_leases(session_id);
```

The lease carries **both** the desired terminal goal (`desired`) and the
observed lifecycle `state`. The reconciler's only job is to drive `state`
toward `desired` for every row, idempotently — exactly the
controller/reconcile pattern Kubernetes and Nomad use, but for the small
set of resources AH itself provisions.

## 2. State machine and crash-safe invariants

```
        intent (DB commit)                create OK                 enrolled
intended ───────────────▶ creating ───────────────▶ running ◀───────────────┐
   │                          │  (create may have                            │
   │  desired=terminated      │   succeeded on the                           │ re-adopt after
   ▼                          │   substrate even if                          │ crash/upgrade
 failed                       │   we crashed here)                           │ (salvage window)
                              ▼                                              │
                         (reconcile via tagged `list`)                       │
                                                                             │
running ──▶ draining ──▶ terminating ──▶ terminated   (DB terminal ONLY      │
                                          after substrate confirms gone) ────┘
```

Three invariants make this crash-tight:

- **I1 — Intent before action (write-ahead).** Insert the lease with
  `state=creating, desired=running` and **commit** *before* calling the
  adapter's create. A crash during create therefore always leaves a
  durable trace.
- **I2 — Tag idempotency (close the create race).** The create may
  succeed on the substrate and then we crash *before* recording the
  returned id. So the server **stamps `lease_id` into the create request
  as a tag** (the adapter protocol's `tags` map). Reconciliation then
  matches a discovered substrate resource back to its lease via the tag
  even when `cloud_resource_uri`/`vm_id` were never persisted. Every
  resource AH creates also carries an `ah-owner=<deployment-id>` tag so
  the reconciler can enumerate "everything this AH deployment owns."
- **I3 — Confirm before terminal.** A lease moves to `terminated` **only
  after** the substrate confirms the resource is gone (delete returned
  success, or a subsequent `list` no longer shows it). Never optimistic.
  Likewise `running` is only entered once enrollment/health is observed.

Corollaries: all create/delete operations are **idempotent**, keyed by
`lease_id`; an adapter that exits abnormally (protocol exit `>4`/signal)
leaves the lease in its current non-terminal state for the reconciler to
resolve.

## 3. The reconciler / reaper

A control loop — running on each replica **for the team shards it owns**
(see §4) — closes the gap between `desired` and `state`:

- **Startup pass.** On boot (cold start, crash restart, or post-upgrade),
  before serving new launches, each replica runs reconciliation so the
  fleet's durable state is re-established.
- **Periodic pass.** On an interval, and on adapter-protocol exit `47`
  ("state unknown — reconcile via `list`").

Each pass, per orchestrator:

1. `list` substrate resources filtered by `ah-owner=<deployment-id>`.
2. Diff against `instance_leases`:
   - **lease present, resource present, session alive** → renew
     `last_seen_at`; ensure `state=running`.
   - **lease `desired=terminated`** (session ended/cancelled) → delete
     the resource, then set `state=terminated` (I3).
   - **resource present, no lease** (orphan: created-but-not-recorded, or
     a previous deployment) → adopt by tag if `lease_id` tag resolves to
     a known lease; otherwise it is unowned ⇒ terminate.
   - **lease in `creating` past a TTL, no matching resource** → the create
     never landed ⇒ mark `failed`; the session may retry under a new
     lease.
   - **lease `running`, session gone/abandoned** (no live executor within
     the salvage window, §6) → `desired=terminated`; reap.

This makes leaks **eventually impossible**: every billable resource is
owner-tagged, and anything not backed by a live lease+session is GC'd.

## 4. HA via team-sharded ownership (single-writer per shard)

Target topology: **N AH server replicas** behind a load balancer, all
reading/writing **one shared Postgres** (the existing
`sqlx`/`sqlx-postgres` path; SQLite remains the single-node/local
default). The fleet is **active-active** — every replica serves traffic —
but ownership is **sharded by team**: each team (the unit that groups
workspaces; a user may belong to several) is owned by **exactly one
replica at a time**, which is the *single writer* for that team's
sessions, instance leases, and executor connections.

This is deliberately simpler than per-row distributed consensus. A team's
activity is bounded by human factors, so one replica can always handle a
whole team; partitioning by team therefore avoids the hardest part of
true active-active — two replicas contending for the same session — while
still giving fleet-level HA and horizontal scale across teams. (If a team
ever outgrew a single replica, the *same* machinery sub-shards by
`(team, workspace)`; not needed initially.)

Because the owning replica holds a team's executor connections **and** is
the only actor on them, there is **no cross-node command queue and no
per-lease fencing** — both collapse into shard ownership:

- **Shard map + shard lease.** A durable `shards` row per team records its
  `owner_node`, a monotonic `epoch`, and a `lease_deadline`. The owner
  renews the deadline on a heartbeat. Fencing is **per shard, not per
  lease**: every mutating action re-checks the shard `epoch`, so a
  partitioned ex-owner whose shard lease expired and was reclaimed loses
  the compare-and-swap and cannot double-act.
- **Leaderless claim + failover.** Replicas claim unowned/expired shards
  with `SELECT … FOR UPDATE SKIP LOCKED` on the `shards` table (bumping
  `epoch`, setting `owner_node`). No elected cluster leader. When an
  owner's heartbeat expires (crash/upgrade), a peer claims its shards and
  runs the reconcile + salvage path (§3, §6) for those teams' leases.
  Rebalancing on scale-up/down moves shards by releasing + re-claiming.
- **Routing.** Requests and executor QUIC connections for a team must
  reach its owner. The shard map (`team → owner endpoint`, published in
  the DB) drives this two ways, pick per deployment: (a) the load balancer
  hashes/looks up on the team/workspace in the request, or (b) any replica
  accepts the request, looks up the owner, and proxies or `307`-redirects
  — cheap because team traffic is low-volume. On owner failure the
  executor redials (load-balanced); the new owner has already claimed the
  shard, so it adopts the connection and reconciles. The reconciler runs
  **per owned shard** on the owning replica (not a global work queue).

Net: any replica admits traffic (active-active), each team is single-
writer (no contention), failover is "reclaim the dead owner's shards,"
and the executor↔server channel needs no DB command relay — the owner is
always both the connection holder and the actor.

> Cross-team reads (e.g. "list the teams I belong to") are served from any
> replica directly off the shared DB; only team-scoped *mutations* and
> live session control route to the owner.

```sql
CREATE TABLE server_nodes (             -- replica registry + liveness
  node_id      TEXT PRIMARY KEY,
  version      TEXT NOT NULL,           -- build/version (for upgrade coordination)
  endpoint     TEXT NOT NULL,           -- routable address for proxy/redirect
  started_at   TEXT NOT NULL,
  heartbeat_at TEXT NOT NULL
);
CREATE TABLE shards (                   -- one row per team (or (team,workspace) if sub-sharded)
  shard_id       TEXT PRIMARY KEY,      -- team_id (or team_id:workspace_id)
  team_id        TEXT NOT NULL,
  owner_node     TEXT REFERENCES server_nodes(node_id),  -- NULL = unowned/claimable
  epoch          INTEGER NOT NULL DEFAULT 0,             -- fencing token, bumped on each claim
  lease_deadline TEXT NOT NULL,                          -- owner must renew before this
  updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_shards_owner_deadline ON shards(owner_node, lease_deadline);
```

`instance_leases` carries `team_id` (its shard key); a replica only acts
on leases whose shard it currently owns, and stamps the owning shard
`epoch` into each mutating action for the fence check. The per-lease
`owner_node`/`fence` columns from §1 are therefore redundant under
sharding — ownership and fencing live on the `shards` row — and may be
dropped in favor of `team_id` + the shard epoch.

## 5. CloudVmSessionLauncher writes through the lease layer

The missing server-side launcher (a sibling of the existing
`TartVmSessionLauncher`) implements
`VmSessionLauncher` for the cloud orchestrators and is the first writer
of the lease layer:

1. **I1**: insert lease `creating`, commit.
2. Build the orchestrator (the wired `create_vm_orchestrator` path),
   `create_vm_with_bootstrap(opts, payload)` with `lease_id` + `ah-owner`
   tags (**I2**); persist `vm_id`/`cloud_resource_uri` when returned.
3. `wait_for_enrollment` (already in `ah-cloud-vm`); on success set
   `state=running`, link `executor_id`.
4. Run the agent over the enrolled channel; on completion set
   `desired=terminated`.
5. `delete_vm`; confirm gone; set `state=terminated` (**I3**).

`RoutingVmSessionLauncher` routes cloud orchestrator ids to it; the
daemon installs it on Linux (today non-container VM requests fall through
to `UnconfiguredVmSessionLauncher`). Every step is crash-resumable
because the lease records intent before action.

## 6. Upgrade interaction (a planned crash)

A hot upgrade (see [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)) is
the cooperative case of crash recovery: the old process exits, a new one
starts, both share the durable lease store, and the new process runs the
**same reconcile path** on startup. The one nuance is **salvage vs.
reap**:

- The reconciler must **not** kill a `running` instance merely because
  the server bounced and lost its in-memory connection handle.
- "Salvageable" is defined by the executor being **reachable / re-
  heartbeating within a grace window** (`salvage_window`, default e.g.
  90s — tunable, and longer during a coordinated upgrade). Within the
  window the new owner (which has claimed the team's shard and bumped its
  `epoch`) **re-adopts** the executor connection and the lease; past it,
  the executor is presumed dead and the lease is reaped.
- A coordinated upgrade publishes the new version in `server_nodes` and
  extends the salvage window for the drain interval so in-flight agent
  sessions ride through the restart untouched.

Thus crash and upgrade differ only in the salvage-window setting, not in
mechanism.

## 7. Autoscaling decision

**AH does not build a custom node/VM autoscaler.** Rationale:

- **VPS / cloud-VM-per-session.** The on-demand launcher *is* the scaler:
  one instance per session, scale-to-zero when idle, capacity supplied by
  the cloud provider. Nothing to add.
- **Kubernetes.** Delegate node scaling to **Karpenter** (or Cluster
  Autoscaler). AH creates pods/Jobs per session; the substrate adds/removes
  nodes.
- **Nomad.** Delegate client-node scaling to the official **Nomad
  Autoscaler**.

What is genuinely AH-specific is **placement + admission + an optional
predictive warm pool** — decisions a generic, reactive node autoscaler
cannot make because it lacks AH's signals:

- **Predictive pre-warm** from the [Scheduled-Tasks](Scheduled-Tasks.md)
  queue — AH knows tasks fire at time *T* and can warm capacity before
  pods go pending, hiding cold-start latency.
- **Starting-point/snapshot locality** — prefer capacity that already has
  the repo's [Session-Starting-Points](Session-Starting-Points.md)
  snapshot cached.
- **Session resource + duration profiles** from AHR history → instance-type
  selection and bin-packing.
- **Per-tenant cost budgets + multi-cloud placement** → cheapest substrate
  satisfying constraints.
- **Heterogeneous fleets** — macOS/Windows pre-provisioned executor
  accounts that cannot k8s-autoscale.

Accordingly, the [Multi-Tenant-Access-Point](Multi-Tenant-Access-Point.plan.org)
plan's CPU-threshold `ah-autoscaler` (a stub: NixOS module pointing at a
non-existent binary) is **retired** in favor of (a) standard substrate
autoscalers for node count and (b) an AH **session-placement / warm-pool
policy** inside the server scheduler. The warm-pool/predictive part is
later work; durable leases + active-active HA come first.

## 8. What is in this (open-source) repository

This repository is the **AGPL-3.0 standard server / CLI / dashboard**. The
work in this document that lives here is the part every self-hosted
deployment needs for **correctness and single-server operation**:

- durable instance leases (M1), the cloud-VM session launcher (M2), the
  reconciler/reaper (M3), and the hot-upgrade salvage window (M6);
- the team/workspace data model and **single-server multi-team operation**
  — one replica serving several internal sub-teams, which is sufficient
  because a team's load is human-bounded.

Pluggable behavior is isolated behind in-process traits with working
open-source defaults, following the existing pattern (`VmSessionLauncher`
in `ah-rest-server`; `IdentityProvider` = files/vault/exec):

- `ShardCoordinator` — default **`SingleNodeCoordinator`** (this node owns
  all shards; no clustering).
- `UsageSink` — default no-op (sessions still run; nothing is metered).
- `TenantDirectory` — default local config.

With these defaults the open server is fully functional standalone. The
**multi-replica clustering coordinator and the managed-service layer are
not part of this repository**; their design, milestones, and commercial
positioning are maintained separately and are out of scope here.
Contributions to the core are accepted under the project CLA.

## Cross-links

- [State-Persistence.md](State-Persistence.md) — the schema home for the
  lease/shards/server-node tables; session→instance binding is now
  durable, not "volatile by design."
- [Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) — the
  tagged `list` + `session_group_id` + exit-`47` reconcile contract this
  layer consumes; the server's obligation to stamp `lease_id`/`ah-owner`.
- [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md) — the salvage-window /
  re-adoption handoff.
- [Executor-Enrollment.md](Executor-Enrollment.md) §3.7 — ephemeral
  cloud-VM enrollment; the lease links `executor_id` once enrolled.
- [REST-Service/API.md](REST-Service/API.md) — session/VM launch records
  intent before creation; any active-active replica serves any request.
- [VM-Orchestration/VM-Orchestration-Overview.md](VM-Orchestration/VM-Orchestration-Overview.md)
  — the `VmSessionLauncher` hook the `CloudVmSessionLauncher` plugs into.
- Plan: [Durable-Execution-State-and-HA.milestones.org](Durable-Execution-State-and-HA.milestones.org).
