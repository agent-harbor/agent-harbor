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

**Inventory once per provider account/region**, not per team shard —
running a full `list` per owned shard duplicates calls and hits provider
rate limits. A single inventory worker per `(provider, account, region)`
lists resources filtered by `ah-owner=<deployment-id>` and feeds them to
the relevant team's reconcile logic. Then, per lease:

- **lease present, resource present, session alive** → renew
  `last_seen_at`; ensure `state=running`.
- **lease `desired=terminated`** (session ended/cancelled) → delete the
  resource with the lease's provider idempotency token (§4), then set
  `state=terminated` only after a later inventory confirms it is gone (I3).
- **lease in `creating` past a TTL, no matching resource** → resolve via
  the operations ledger (§4): if the create operation is `uncertain`, do
  **not** issue a blind second create — let the next inventory adopt it by
  tag; only `failed` operations release the lease for retry.
- **lease `running`, session gone/abandoned** (no live executor within the
  salvage window, §6) → `desired=terminated`; reap.

**Unknown resources are quarantined, never deleted on first sight.** A
tagged resource with no matching lease can be the legitimate result of a
DB restore to an earlier point, an eventually-consistent provider `list`,
a delayed/partial tag write, an in-progress import/migration, a
temporarily-unreachable DB, or a deliberate recovery. So:

1. record the unknown resource durably and verify deployment ownership;
2. require it to persist across **≥2 successful inventory scans** and meet
   a **minimum age**;
3. honor restore/migration markers (skip while set);
4. **alert** an operator;
5. delete only after the quarantine threshold elapses.

We do **not** claim "leaks are impossible": invalid credentials, provider
outages, account suspension, or incomplete `list` APIs can all block
deletion. The achievable guarantee is that **every resource is durably
tracked or detected, deletion is retried continuously, and anything
unresolved past an SLO raises an alert** — not that cleanup always
succeeds.

## 4. HA: team-sharded ownership + executor gateways

Target topology: **N AH server replicas** behind a load balancer, all
reading/writing **one shared, highly-available Postgres** (the
`sqlx-postgres` path; SQLite remains the single-node/local default). The
fleet is **active-active**, but it has **two independent sharding axes**,
because an executor may serve **multiple teams** (Glossary; one executor =
one long-lived QUIC connection, Executor-Enrollment) and therefore its
connection cannot belong to any single team owner:

1. **Team/session ownership — sharded by team.** Each team (groups
   workspaces; a user may belong to several) is owned by exactly one
   replica at a time, the *single writer* for that team's sessions and
   instance leases. This avoids per-session distributed coordination; a
   team's load is human-bounded, so one replica suffices (sub-shard by
   `(team, workspace)` only if one ever outgrows a replica).
2. **Executor-connection ownership — sharded by `executor_id`.** An
   **executor gateway** owns the QUIC connection for each executor it
   holds, independent of which teams that executor serves. Gateways are a
   role, not a separate process: in an org-dedicated-pool deployment the
   gateway and the team owner can be co-located; the separation exists so
   shared multi-team pools, connection migration, and independent scaling
   all work without forcing a connection to belong to a team owner.

> This reverses the earlier "team owner also holds the connection"
> simplification: that only held when executors were team-bound. With
> multi-team executors a **durable command queue** between team actors and
> executor gateways is required (and reintroduced below).

**Shard leases + fencing (both axes).** A durable `shards` row (team) and
`executor_gateways` row (executor) each carry `owner_node`, a monotonic
`epoch`, and a `lease_deadline` the owner renews by heartbeat. Replicas
claim unowned/expired rows leaderlessly with `SELECT … FOR UPDATE SKIP
LOCKED` (bumping `epoch`); on owner death a peer claims and runs reconcile
+ salvage (§3, §6). `SKIP LOCKED` is used only for this queue-style
claiming, not for general reads.

**Fencing external side effects — the operations ledger (Finding from
review).** A shard `epoch` checked *inside a DB transaction* does **not**
prevent a paused ex-owner from calling the cloud after its shard was
reassigned (epoch valid → pause → lease expires → peer claims → both
provision). So every state-changing substrate call goes through a durable
**operations** outbox, made exactly-once at the provider with a
provider-native idempotency token:

- The owning replica writes the `operations` row **in the same
  transaction** as the lease/state change (epoch stamped on it).
- A worker executes it **only while its shard epoch is still current**,
  using a **stable provider idempotency token derived from `operation_id`**
  (AWS `ClientToken`, GCP `requestId`, etc.) — *never* a freshly generated
  value — so a duplicate call from a stale owner is a no-op at the
  provider, not a second VM.
- An ambiguous timeout sets the op `uncertain`; reconciliation resolves it
  (adopt-by-tag or retry), and we never blindly re-create.
- **Executor-side validation:** every executor RPC carries
  `{team_id, shard_epoch, operation_id}`, and the executor **rejects any
  epoch lower than the highest it has accepted** — so a buffered command
  from an old owner cannot execute even if it reaches the executor.

**Command delivery — durable queue between team actors and gateways.** A
team actor enqueues a `commands` row (idempotent on `command_id`); the
gateway that owns the target executor's connection consumes it (`FOR
UPDATE SKIP LOCKED`), dispatches over QUIC, and records the result. On
gateway failover the executor reconnects (load-balanced), the new gateway
adopts it and drains pending commands; redelivery is safe (idempotent).

**Routing.** Team-scoped mutations + live session control route to the
team owner (LB hash on team/workspace, or any replica proxies/`307`s —
team traffic is low-volume). Executor QUIC connections route to a gateway
**by `executor_id`** (not team — the team may not even be visible during
the QUIC handshake). Cross-team reads ("list my teams") are served by any
replica off the shared DB.

```sql
CREATE TABLE server_nodes (             -- replica registry + liveness
  node_id TEXT PRIMARY KEY, version TEXT NOT NULL, endpoint TEXT NOT NULL,
  started_at TEXT NOT NULL, heartbeat_at TEXT NOT NULL
);
CREATE TABLE shards (                   -- team/session ownership (axis 1)
  shard_id TEXT PRIMARY KEY,            -- team_id (or team_id:workspace_id)
  team_id TEXT NOT NULL,
  owner_node TEXT REFERENCES server_nodes(node_id),  -- NULL = claimable
  epoch INTEGER NOT NULL DEFAULT 0, lease_deadline TEXT NOT NULL
);
CREATE TABLE executor_gateways (        -- connection ownership (axis 2)
  executor_id TEXT PRIMARY KEY,
  owner_node TEXT REFERENCES server_nodes(node_id),
  epoch INTEGER NOT NULL DEFAULT 0, lease_deadline TEXT NOT NULL
);
CREATE TABLE operations (               -- outbox: exactly-once external side effects
  operation_id TEXT PRIMARY KEY, team_id TEXT NOT NULL, lease_id TEXT,
  shard_epoch INTEGER NOT NULL, op_type TEXT NOT NULL,      -- create|delete|stop|snapshot|exec
  provider_idempotency_key TEXT NOT NULL,                  -- derived from operation_id
  state TEXT NOT NULL,                                     -- queued|running|succeeded|uncertain|failed
  attempt INTEGER NOT NULL DEFAULT 0, next_attempt_at TEXT,
  provider_handle TEXT, result TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE commands (                 -- team actor → executor gateway delivery
  command_id TEXT PRIMARY KEY, executor_id TEXT NOT NULL, team_id TEXT NOT NULL,
  shard_epoch INTEGER NOT NULL, verb TEXT NOT NULL, payload TEXT,
  state TEXT NOT NULL, claimed_by TEXT, created_at TEXT NOT NULL
);
```

`instance_leases.team_id` is its (team) shard key; per-lease
`owner_node`/`fence` are dropped — ownership/fencing live on `shards`, and
external-effect fencing lives on `operations`.

### Database is the consistency authority — make it actually HA (Finding)

"Postgres behind replicas" is **not** HA unless Postgres itself is. The
production database requirements are therefore explicit:

- **Multi-AZ Postgres** with automated failover; **PITR** + periodically
  **rehearsed restores**; documented **RPO/RTO**.
- **Connection admission** limits (the shared DB is the scarce resource).
- **Migration compatibility across rolling upgrades** (new + old replicas
  run concurrently during deploys/hot-upgrades).
- Read routing: **primary/strong reads** for authorization, membership,
  shard ownership, lease/operation state, and anything read-after-write;
  **read replicas** only for explicitly stale-tolerant history/analytics;
  object storage for recordings/artifacts; **time-partition** high-volume
  append tables (session events, usage events, audit). We do **not**
  create a schema/partition per tenant by default — only for very large or
  regulated tenants once workload justifies it.

## 5. CloudVmSessionLauncher writes through the lease layer

The missing server-side launcher (a sibling of the existing
`TartVmSessionLauncher`) implements
`VmSessionLauncher` for the cloud orchestrators and is the first writer
of the lease layer:

1. **I1**: insert lease `creating` + an `operations` row (`op_type=create`,
   shard epoch + a `provider_idempotency_key` derived from `operation_id`)
   in **one transaction**, commit.
2. The operations worker — only while the shard epoch is current — builds
   the orchestrator (`create_vm_orchestrator`) and calls
   `create_vm_with_bootstrap(opts, payload)` with the `lease_id` +
   `ah-owner` tags (**I2**) **and** the provider idempotency token, so a
   stale-owner retry is a provider no-op; persist `vm_id`/`cloud_resource_uri`.
3. `wait_for_enrollment` (already in `ah-cloud-vm`); on success set
   `state=running`, link `executor_id`.
4. Run the agent over the enrolled channel — dispatched to the executor's
   **gateway** via a `commands` row (§4), carrying `{team_id, shard_epoch,
   operation_id}`; on completion set `desired=terminated`.
5. `delete_vm` via an `operations` row (same idempotency discipline);
   confirm gone on a later inventory; set `state=terminated` (**I3**).

`RoutingVmSessionLauncher` routes cloud orchestrator ids to it; the
daemon installs it on Linux (today non-container VM requests fall through
to `UnconfiguredVmSessionLauncher`). Every step is crash-resumable because
intent is recorded before action and external effects are fenced through
the operations ledger.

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
