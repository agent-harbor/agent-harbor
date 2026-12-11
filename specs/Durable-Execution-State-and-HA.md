<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Durable Execution State, Reaping, and Active-Active HA
status: design
last_updated: 2026-07-15

---

## Summary

The AH server provisions execution substrate on demand — ephemeral
cloud VMs (one per session, via the SC13 Cloud-VM-Adapters), devcontainers,
local VMs, ZFS/Btrfs/AgentHarborFS filesystem resources created for isolated
workspaces, and (for k8s/Nomad) pods/jobs. Today the binding between a
session and the instance it provisioned lives **in memory** and is, per
[State-Persistence.md](State-Persistence.md), _"volatile by design — lost
on server restart or crash."_ That creates three coupled problems:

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
session _placement_ and an optional predictive _warm pool_.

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
  record _before_ it is created, and is provably reaped if abandoned.
  This includes non-billable but capacity-consuming local resources such
  as ZFS clone datasets and snapshots.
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

**Local resources follow the same invariants via a general model.** The
abstraction behind I1–I3 — persist intent before allocation, make every resource
self-describing for substrate-native discovery, and confirm before terminal —
applies to every substrate AH provisions, not just cloud VMs. It is specified
substrate-independently in
[Task-Resource-Management.md](Task-Resource-Management.md); this section is the
cloud/HA instantiation of that model. Two local provider families implement its
substrate mechanisms today, with the ZFS end-to-end lifecycle gap called out
below:

- **ZFS and Btrfs isolated workspaces** create substrate resources that can
  consume disk indefinitely after a crash. ZFS allocation now stamps five
  ZFS-only durable ownership,
  closure, lease, and lifecycle metadata atomically and provides strict
  inventory/deletion primitives. However, the normal non-AgentHarborFS production
  `ah branch create` path does not yet commit a matching write-ahead
  `ResourceIntent` before it enters `WorkspacePrepareArgs`; this critical gap is
  recorded below. The separate operator surface, `ah gc zfs-snapshots`, previews
  by default and authorizes `--apply` from locally-set properties, exact clone
  origin/closure identity, lease expiry, and creation age, never from an
  AH-looking name.
- **AgentHarborFS on macOS FSKit** additionally owns a _shared, crash-fragile control
  plane_ (`fskitd`) that one bad teardown can wedge for every mount; its
  resources (disk-image attachments, `livefsd` mount registrations, descriptor
  pins) and the gated reboot-free `recover()` (reset `fskitd`) are specified in
  [AgentHarborFS/FsKit-Resource-Management.md](AgentHarborFS/FsKit-Resource-Management.md).

The local privileged daemon runs the same startup + periodic reconcile against
local inventory for these providers.

### ZFS resource-lifecycle handoff (2026-07-24)

**Completed substrate hardening.** Every new ZFS allocation made through the
owned daemon operations atomically stamps five locally validated user
properties in the allocating `zfs snapshot -o` or `zfs clone -o` command:

- `ah:owner=<deployment-id>`
- `ah:branch=<branch-or-session-id>`
- `ah:lease-id=<shared-idempotency-id>`
- `ah:lease-expires=<positive-Unix-epoch-second>`
- `ah:lifecycle=ephemeral-workspace|retained-snapshot`

Those are the only lifecycle values. Temporary workspace snapshots/clones and
branch clones use `ephemeral-workspace`; user-visible `SnapshotRef` snapshots
use `retained-snapshot`. Validation rejects empty/control-bearing fields,
non-positive or out-of-range expiry, and any other lifecycle before invoking
ZFS. Properties are part of allocation, not a fallible post-create `zfs set`.

**Automatic reconciliation.** Startup and periodic inventory register ZFS even
without `AH_ZFS_BASE_DATASET`; when set, that variable limits recovery inventory
to the configured dataset tree. Allocation uses the separate durable plan API.
Inventory and automatic destruction fail closed on missing, inherited,
malformed, duplicate, unknown, or changed properties. Every ZFS intent-match
route requires `ah:branch` and `ah:lease-id` to match the intent branch and
idempotency token before recorded identity, planned name, or branch matching can
succeed. Reconciler teardown validates exactly one clone plus one origin
snapshot, complete matching closure identity, positive creation evidence, and
the clone's exact `origin`. The daemon deletes only the literal validated target
with non-recursive `zfs destroy <target>`; the client orders clone before origin
and does not attempt the origin after clone deletion fails.

Generic independently selectable inbox cleanup and age-only
`ah gc resources` deliberately exclude ZFS. `ah branch rm` may include ZFS only
as a complete deployment-scoped clone/origin closure; the provider revalidates
identity, creation evidence, and exact origin before mutation. Legacy unowned
daemon mutation selectors remain wire-decodable at their original SSZ
discriminants, but the privileged dispatcher rejects them. Exact existence and
confirmation probes propagate control-plane failures rather than treating them
as absence.

An unknown ZFS resource with no matching durable intent is held indefinitely by
automatic reconciliation. A future expiry protects it; an expired lease is
evidence of possible abandonment, not deletion authority. It is **not** advanced
through generic quarantine and then automatically deleted. Restore/migration
markers therefore do not turn expiry into authority either.

**Manual GC is separate authority.** `ah gc zfs-snapshots` is preview-only by
default. An operator must pass `--apply`; the command still requires the local
deployment owner, all five locally-set valid ZFS properties, expired lease,
valid creation evidence, and the configured age gate. An
`ephemeral-workspace` candidate additionally requires an exact clone/origin pair
with complete matching closure identity, with one exception: an
`ephemeral-workspace` **orphaned origin**, a snapshot whose clone is gone (a
teardown that destroyed the clone and then failed, a crash between the two
destroys), is a standalone candidate. Nothing names it in the inventory as an
origin, and it must carry both names AH plans for a branch's private origin
before creating it: the snapshot name `<dataset>@ah_snapshot_<ah:branch>` and
the lease id `zfs-workspace:<ah:branch>`. A snapshot with AH properties under
any other name, a starting point for example, stays protected. Its native ZFS
`clones` property must be empty both when it is reported and again just before
its destroy. That is ZFS's own record, independent of a `--dataset-prefix`
that narrowed the inventory, so a clone created from it in between stops the
destroy. A `retained-snapshot` is instead a
standalone manual-GC candidate: it requires `--include-session-snapshots` but no
clone/origin pair. That flag does not bypass the exact owner, lease, creation, or
age gates. Pair deletion is exact and non-recursive, clone before snapshot, and
preserves the origin when clone deletion fails; standalone retained and
orphaned-origin deletion is one exact non-recursive snapshot destroy.

Historical untagged resources are never adopted or deleted by production name
matching. `scripts/cleanup-test-filesystems.sh` has a pair-level name-based
backstop for complete interrupted workspace clone/origin pairs under the
configured shared test dataset; clone failure preserves the paired snapshot.
The script separately tears down the configured native test dataset or
file-backed test pool. Both are test-residue cleanup, not production
reconciliation or authority.

**Production lifecycle.** M19 closes the end-to-end workspace lifecycle around
the substrate rules above:

1. Every production non-AgentHarborFS ZFS workspace allocation first commits one
   exact `ResourceIntentPlan`, including ordinary isolated/CoW workspaces,
   restored starting points, branch creation, agent/task/review/sandbox launch,
   session fork, and REST resume. The shared raw `FsSnapshotProvider` allocation
   methods fail closed for ZFS.
2. The immutable branch, token, lifecycle, and exact snapshot/clone names flow
   unchanged into atomic ZFS properties. An uncertain replay adopts only the
   same complete locally-set identity and clone/origin relation.
3. Cleanup first fences the matching intent into `terminating`, deletes the
   exact clone before its private origin without recursive destroy, confirms
   absence through the privileged daemon, and only then calls
   `mark_terminated(confirm_gone=true)`. Partial or observational failure leaves
   the intent retryable.
4. The launch owner heartbeats for the complete session/branch lifetime. The
   reconciler renews the substrate lease while that durable owner remains fresh,
   stops renewal once termination wins, and reclaims an abandoned ephemeral
   closure only after both the bounded owner salvage interval and lease expiry.
   Persistent user branches and retained snapshots are not expiry-deletion
   candidates.

A hard-crash object without a matching intent remains held for operator review
or explicit manual GC. Automatic deletion is never substituted for missing
write-ahead ownership.

**Production files and call paths.** The M19 implementation spans:

- `crates/ah-cli/src/rest_branch_cmd.rs`: `BranchCreateArgs::run_local` and the
  non-AgentHarborFS branch lifecycle own durable branch creation and cleanup.
- `crates/ah-cli/src/agent/workspace.rs`: `WorkspacePrepareArgs::prepare` and
  `WorkspaceCleanupArgs::run` are the shared allocation/cleanup core.
- `crates/ah-cli/src/agent/start.rs`, `crates/ah-core/src/local_task_manager.rs`,
  and the REST executor (`crates/ah-rest-server/src/executor.rs`, including the
  workspaces an orchestration-SDK spawn asks for — `ah review`'s reviewers among
  them) spawn the shared `ah branch create` path.
- `crates/ah-fs-snapshots/src/zfs.rs`: immutable allocation plans, fail-closed
  raw allocation, exact cleanup tokens, partial cleanup guard, and retained
  snapshots.
- `crates/ah-local-db/src/resource_intents.rs`: M1 write-ahead provision,
  identity write-back, owner `last_seen`, terminating, and confirmed terminal
  state.
- `crates/ah-fs-snapshots-daemon/src/{types,client,server,operations}.rs`: owned
  ZFS protocol, five-property validation/allocation, and privileged authority
  checks.
- `crates/ah-fs-snapshots/src/resource_provider/zfs_identity.rs`: strict local
  identity/creation/origin reads, inventory, replay, and exact closure teardown.
- `crates/ah-fs-snapshots/src/{reconciler,reestablish}.rs` and
  `crates/ah-cli/src/daemon/runtime.rs`: centralized intent matching,
  lease/stale-owner policy, and startup/periodic scheduling. Runtime owns only
  orchestration and lifetime wiring.
- `crates/ah-cli/src/gc.rs`: separate operator-authorized ZFS GC.

**Verification ground truth.** Current deterministic runs are:

- `just test-rust-package ah-fs-snapshots`: 178 passed, 0 failed, 0
  nextest-skipped. Four root-only tests (`test_zfs_snapshot_integration`,
  `test_btrfs_snapshot_integration`, `test_zfs_provider_matrix`, and
  `test_btrfs_provider_matrix`) self-reported graceful skips and returned
  success, so they are not acceptance evidence.
- `just test-rust-single zfs_gc`: 26 passed, 0 failed, 0 ignored.
- `just test-rust-package ah-fs-snapshots-daemon`: 133 passed, 0
  failed, 0 nextest-skipped. Six pre-existing optional live-daemon tests
  returned early because no daemon socket was present and are not acceptance
  evidence; the owned-operation and dispatcher regressions executed normally.
- `just test-zfs-cleanup-scope`: passed with no skipped cases.

The existing fake-provider OOM regression is also not live acceptance: it
backdates a heartbeat in-process and does not SIGKILL a process after real ZFS
allocation. Acceptance remains pending until a root-capable test kills the
production allocator after a real closure exists, starts a fresh production
reconciliation process, verifies bounded recovery, and asserts zero ZFS residue
from before/after inventory. See M19/M20 in
[Task-Resource-Management.milestones.org](../milestones/Task-Resource-Management.milestones.org).

```sql
CREATE TABLE instance_leases (
  lease_id            TEXT PRIMARY KEY,          -- ULID; also stamped into the substrate as a tag
  tenant_id           TEXT NOT NULL,
  session_id          TEXT REFERENCES sessions(id) ON DELETE SET NULL,
  session_group_id    TEXT,                      -- batch/fleet grouping (adapter `session_group_id`)
  orchestrator        TEXT NOT NULL,             -- aws-ec2|gcp-compute|…|kube-pod|nomad-job|devcontainer|tart
  lease_kind          TEXT NOT NULL,             -- session_instance | managed_executor_host (see §2)
  -- lifecycle state machine (see §2)
  state               TEXT NOT NULL,             -- intended|creating|running|stopping|stopped|draining|terminating|terminated|failed
  desired             TEXT NOT NULL,             -- running|stopped|terminated   (the goal the reconciler drives toward)
  -- substrate identity, learned as it becomes known (may be NULL right after intent)
  cloud_resource_uri  TEXT,                      -- provider-canonical id/ARN/self-link
  vm_id               TEXT,                      -- adapter-level id
  executor_id         TEXT,                      -- SPIFFE id once enrolled (joins `executors`)
  region              TEXT,
  -- shard key + fencing identity (see §4 canonical tuple): the lease is owned
  -- by whichever replica currently owns `(cell_id, shard_id)`. Ownership +
  -- epoch live on the `shards` row, not per-lease. `(cell_id, shard_id)` is the
  -- fencing key; `org_id` is scoping/authorization only.
  cell_id             TEXT NOT NULL,             -- cell scope
  org_id              TEXT NOT NULL,             -- scoping/authorization only (never a fencing key)
  shard_id            TEXT NOT NULL,             -- org_id:shard_kind:partition_id (joins shards)
  -- bookkeeping
  cost_estimate_usd_per_hr REAL,
  last_seen_at        TEXT,                      -- last time the reconciler confirmed it alive via `list`/heartbeat
  resource_generation INTEGER NOT NULL DEFAULT 0,-- §4 fencing generation for the safety-descriptor / degraded-stop path
  attributes          TEXT,                      -- JSON: instance type, image ref, starting-point id, VM name (`vm_name`), etc.
  expires_at          TEXT,                      -- session_instance: hard deadline (§2, K2b D5); NULL ⇒ created_at + max session lifetime
  created_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  updated_at          TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  FOREIGN KEY (cell_id, shard_id) REFERENCES shards(cell_id, shard_id)
);
CREATE INDEX idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX idx_leases_shard ON instance_leases(cell_id, shard_id);
CREATE INDEX idx_leases_session ON instance_leases(session_id);
```

The lease carries **both** the desired terminal goal (`desired`) and the
observed lifecycle `state`. The reconciler's only job is to drive `state`
toward `desired` for every row, idempotently — exactly the
controller/reconcile pattern Kubernetes and Nomad use, but for the small
set of resources AH itself provisions.

The lease also carries **`resource_generation`**, the monotonic counter
that fences the emergency-stop path (§4): the `SafetyDescriptorStore`
and the safety controller reject any action whose expected
`resource_generation` does not match the lease's current value. It
starts at `0` and is **bumped in the same Postgres transaction as any
change to the substrate identity the descriptor points at** — a fresh
create/replace, an in-place restore/rebuild or disk swap that keeps the
lease row but swaps the underlying resource, or an executor-id reissue —
so a stop minted against a superseded resource can never target the
resource that reused the id (the `descriptor_pending` outbox in §4 is
written from this same transition).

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
  `state=creating, desired=running` and **commit** _before_ calling the
  adapter's create. A crash during create therefore always leaves a
  durable trace.
- **I2 — Tag idempotency (close the create race).** The create may
  succeed on the substrate and then we crash _before_ recording the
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

**Two lease kinds — don't conflate them (Finding from review).** A managed
executor is a customer-visible host that can be **stopped and later
restarted** (it has a stable `stopped` state and per-second billing while
provisioned); a session sandbox is a **disposable** boundary created fresh
per session. A single `running|terminated`-only model cannot represent a
provisioned-but-stopped host, so the lease carries a `lease_kind`:

- **`managed_executor_host`** — tenant-dedicated capacity with the full
  lifecycle: `running ⇄ stopped` (via `desired=stopped`, observed `stopped`,
  start back to `running`) and `→ terminated`. Provider lifecycle, region,
  machine class, and pricing live here. The platform machine identity,
  enrollment daemon, cloud credentials, and management sockets run on the
  **host**, outside any session sandbox.
- **`session_instance`** — the ephemeral per-session VM/microVM (or
  cloud-per-session capacity). It only ever goes `running → terminated`;
  `desired=stopped` is **invalid** for this kind. Untrusted agent code runs
  here and never shares the host machine-identity credential namespace or a
  writable filesystem with it. A session instance that enrolls itself (its
  own enrollment daemon runs inside it, as a per-session cloud VM's does)
  holds one identity only, and it is **session-scoped**: never a placement
  candidate, delivered nothing but its own session's work, renewed only while
  the session is live, and revoked when the instance is torn down
  ([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)).
  I1 reaches back to that identity's token: the launcher commits the lease's
  `creating` intent **before** the bootstrap token is minted
  (`VmSessionLauncher::reserve_instance_lease`, Batch K2a), the token names
  the lease, and the issuance records it (`issued_svids.lease_id`). The
  create op that follows reuses the reserved intent, and a reservation that
  was torn down before its launch never gets a substrate resource
  (`CloudLaunchError::LeaseNotCreatable`), nor does one torn down after the
  launch enqueued its create: the operations worker runs a create op only
  while its lease is still `creating` with goal `running`. A reservation that is never
  launched is the crash-after-intent case: `creating` with nothing on the
  substrate, resolved by the reconciler's tagged `list`.
  **A session instance ends** (Batch K2b, owner decision D5 of 2026-10-28).
  A `session_instance` lease has a hard deadline, `expires_at`: its start plus
  the maximum session lifetime, the server's `max_session_lifetime_secs`
  (`AH_MAX_SESSION_LIFETIME_SECS`; the NixOS fleet-hub module's
  `maxSessionLifetime`), 24 hours by default and capped at 366 days.
  `/vm-sessions/launch` fixes the
  deadline once; the cloud launcher records it on the lease, the VM's
  bootstrap token carries it, and the session-scoped SVID's `not_after` is
  that deadline, or the configured SVID lifetime when that is earlier
  ([Identity-Lifetimes.md](Identity-Lifetimes.md)); no renewal reaches past
  it. A `session_instance` lease recorded without one (a producer that names
  none, such as a sandbox job or a switch-OS target, or a lease from before
  the column) is held to its `created_at` plus the maximum lifetime. Past the
  deadline the reaper ends the lease and revokes its SVIDs (§3). The lease's
  `session_id` is the session the instance runs (the id the token names);
  the resource's own name is `attributes.vm_name`, which the operations
  worker creates the resource under (a lease recorded before K2b, whose
  `session_id` held the VM name, still creates under that name).

`desired=stopped` and the `stopping`/`stopped` states apply **only** to
`managed_executor_host` leases; the reconciler rejects them for
`session_instance`.

## 3. The reconciler / reaper

A control loop — running on each replica **for the team shards it owns**
(see §4) — closes the gap between `desired` and `state`:

- **Startup pass.** On boot (cold start, crash restart, or post-upgrade),
  before serving new launches, each replica runs reconciliation so the
  fleet's durable state is re-established.
- **Boot reconnect-grace (protects against mass-reaping after an outage).** A
  prolonged Postgres/replica outage (longer than the salvage window) expires
  every durable `last_seen_at` at once even though the cloud VMs are healthy and
  their executors are merely mid-backoff. If the startup pass reaped on that
  signal it would mass-terminate healthy customer workloads the instant the DB
  came back. So on boot the reconciler enters a **reconnect-grace window of
  `salvage_window + max_executor_backoff`** measured **from replica start** (not
  from `last_seen_at`): during it, it **adopts** `running` leases and renews
  presence as executors reconnect, but **suppresses destructive reaping of
  otherwise-healthy `running` leases** whose only defect is a stale heartbeat.
  Reaping of leases explicitly `desired=terminated`, and quarantine of unknown
  resources, continue normally; only the "stale heartbeat ⇒ abandoned" reap is
  deferred until the grace window closes and executors have had a full backoff
  cycle to refresh their presence.
  - **Admission/quota treat grace-window leases as live.** Suppressing the reap is
    not enough on its own: if new-launch admission counted these stale-but-healthy
    `running`/`creating` leases as dead, the server would admit fresh paid sessions
    against capacity/budget those leases still occupy and overshoot both. So during
    the reconnect-grace window **all non-terminal leases count as live** for
    admission, quota, and budget accounting even though their heartbeat is stale —
    the same leases the reaper is protecting are charged against capacity. A
    deployment MAY additionally **shed or defer new launches** for affected tenants
    until the window closes, trading launch latency for a hard guarantee against
    transient over-commit; it MUST NOT count a protected lease as free.
- **Periodic pass.** On an interval, and on adapter-protocol exit `47`
  ("state unknown — reconcile via `list`").

**Only configured orchestrators are inventoried.** Orchestrators without
configured credentials are simply not inventoried. One orchestrator resolves
with no configuration at all: `nomad-job` falls back to the local agent's
default address `http://127.0.0.1:4646` when `NOMAD_ADDR` is unset or empty
(as the Nomad CLI does), so a launch on a host with a local agent needs no
setup. The periodic pass inventories an orchestrator that resolved only
because of such a built-in default endpoint **only once the lease store holds
a lease for it, in any state**, decided afresh each pass: a lease a launch
writes after startup brings it in on the next pass, and it stays in from then
on. Until then the reconciler skips it quietly instead of polling an endpoint
nobody configured and warning every pass on a host that runs no Nomad (issue
[2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled](../issues/2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled.org)).
Terminal leases count because a terminal lease does not prove its resource is
gone: a provider can bring a job up after its create was settled `failed`,
and only the inventory finds it. What the gate
accepts is that a deployment whose lease store has never named `nomad-job`
does not look for unknown jobs on a local agent it never configured; resources
on it are found once any launch has used it, or once `NOMAD_ADDR` is set,
which makes the endpoint configured and its inventory unconditional. The
DB-restore runbook below does **not** apply the gate: a restored database
lacks exactly the post-horizon leases the gate would consult, and the runbook
must inventory every provider account, so an unreachable default endpoint
there defers and blocks completion like any other un-inventoried account.

**Inventory once per provider account/region**, not per team shard —
running a full `list` per owned shard duplicates calls and hits provider
rate limits. A single inventory worker per `(provider, account, region)`
lists resources filtered by `ah-owner=<deployment-id>` and feeds them to
the relevant team's reconcile logic.

That single-worker property is enforced **durably across replicas**, not by
convention: an inventory worker must hold a **durable inventory lease** keyed
`(provider, account, region, deployment_id)` — a **separate ownership axis** from
team shards (axis 1) and executor gateways (axis 2), because inventory is scoped
to a cloud account, not to a tenant. Replicas claim it leaderlessly (`SELECT …
FOR UPDATE SKIP LOCKED`, DB-time `lease_deadline`, monotonic `epoch`) exactly
like a shard lease; the holder is the **only** process that calls that account's
`list`, and it draws from a **shared per-`(provider, account, region)`
rate-limit budget** so concurrent reconcile passes across replicas cannot
collectively exceed the provider's API quota. On holder death a peer reclaims
the lease and resumes.

```sql
CREATE TABLE inventory_leases (          -- single inventory worker per cloud account (not per tenant)
  provider TEXT NOT NULL, account TEXT NOT NULL, region TEXT NOT NULL,
  deployment_id TEXT NOT NULL,
  owner_node TEXT REFERENCES server_nodes(node_id),  -- NULL = claimable
  epoch INTEGER NOT NULL DEFAULT 0,
  lease_deadline TIMESTAMPTZ NOT NULL,   -- DB time, never host clocks
  rate_budget_per_min INTEGER,           -- shared provider-API budget for this account/region
  PRIMARY KEY (provider, account, region, deployment_id)
);
```

Then, per lease:

- **lease present, resource present, session alive** → renew
  `last_seen_at`; ensure `state=running`.
- **lease `desired=terminated`** (session ended/cancelled) → delete the
  resource with the lease's provider idempotency token (§4), then set
  `state=terminated` only after a later inventory confirms it is gone (I3).
- **lease in `creating` past a TTL, no matching resource** → resolve via
  the operations ledger (§4). While the create operation is `uncertain` the
  lease stays `creating` and no second create is issued for its session: the
  next inventory adopts the resource by tag, or the provider's conclusive
  answer (the operation's status, or a lookup by its idempotency token, §4)
  settles the operation `failed`. Only a `failed` operation makes the lease
  `failed` and releases it for retry. A resource that turns up later tagged
  with a terminal lease is reaped under that lease (`desired=terminated`),
  not quarantined as unknown.
- **lease `running`, session gone/abandoned** (no live executor within the
  salvage window, §6; on a hub of several replicas the executor's own
  `executor_gateways` row, `(cell_id, executor_id, org_id)`, live in
  database time on any replica counts as live, § 4 "Requests for a
  connection another hub replica holds") → `desired=terminated`; reap.
- **`session_instance` lease past its hard deadline** (§2, K2b) →
  `desired=terminated` and every SVID issued for the lease
  (`issued_svids.lease_id`) revoked, whether or not its executor is live, and
  before the inventory, so an unavailable provider `list` defers the delete
  but never the end of the session's identity; the resource is then reaped by
  the `desired=terminated` rule.
- **hosted session past its hard deadline** (placed plus the maximum session
  lifetime, the deadline the server sends in `ExecuteAgent`; Batch K2c-2) →
  its executor is told the session ended (`EndSession`, one per session,
  [Executor-Enrollment.md §6.3](Executor-Enrollment.md#63-service-definition-pattern)),
  whether or not it has a `session_instance` lease: a session placed on a
  managed host has none, and its guest must not outlive the deadline.

**Unknown resources are quarantined, never deleted on first sight.** A
tagged resource with no matching lease can be the legitimate result of a
DB restore to an earlier point, an eventually-consistent provider `list`,
a delayed/partial tag write, an in-progress import/migration, a
temporarily-unreachable DB, or a deliberate recovery. So:

1. record the unknown resource durably and verify deployment ownership;
2. require it to persist across **≥2 successful inventory scans** and meet
   a **minimum age**;
3. skip while the restore barrier below is closed;
4. **alert** an operator;
5. delete only after the quarantine threshold elapses.

We do **not** claim "leaks are impossible": invalid credentials, provider
outages, account suspension, or incomplete `list` APIs can all block
deletion. The achievable guarantee is that **every resource is durably
tracked or detected, deletion is retried continuously, and anything
unresolved past an SLO raises an alert** — not that cleanup always
succeeds.

**Database restore is a special, dangerous case.** Restoring Postgres to an
earlier point (PITR) while cloud resources keep running produces resources
that are valid at the provider but absent from the restored DB — exactly the
"unknown resource" the reaper would otherwise delete. The operational
restore procedure is therefore a guarded runbook, not an automatic reap:

1. close the **restore barrier** — destructive reconciliation is disabled
   cluster-wide (below);
2. **inventory every provider account/region** before re-enabling deletion;
3. compare each resource's **creation time against the restored DB
   horizon** (resources newer than the horizon are expected to be unknown);
4. **reconstruct leases** wherever ownership can be proven from tags/handles;
5. require **operator approval** for the remaining unknown set;
6. resume normal reaping **only after** reconciliation completes.

Quarantine-only is a durable, cluster-wide state, not a per-process
setting, because replicas and workers restart independently during a
restore. The barrier is one row in the restored database, written before
any replica serves (the restore tooling writes it as part of the restore
itself): `restore_id`, the restored horizon, per-account inventory
progress, and a `deletion_enabled` generation. Every worker that would
delete or stop a provider resource (the reaper, the unknown-resource
quarantine, the operations worker for a destructive operation) reads the
barrier in the same transaction as its claim and makes no destructive
provider call while it is closed. The safety-action importer makes no
provider call; its `desired=terminated` follow-on is held back by the
reaper, which is gated. Only the
audited operator approval of step 5, recorded with the `restore_id` once
steps 2-4 are complete, opens it by advancing `deletion_enabled`; a
replica that starts while it is closed runs quarantine-only whatever its
local configuration says.

**The barrier row and its lifecycle (plan milestone M20; approved by the operator (relayed
by agent-upgrades), 2026-12-10, with its exclude and exit-code addenda).** The barrier is a
`restore_barriers` row: `restore_id` (the key), `restored_horizon` (`latest`,
or RFC-3339 UTC with microseconds, fixed width), `raised_at`,
`inventory_progress` (one entry per provider account/region: inventoried,
deferred with the last deferral's reason, or excluded by an operator with
who and the note; each with when), `reconciled_at`,
`approved_by`, `approved_at`, and the `deletion_enabled` generation, which
starts at 0 and advances when the row is approved. The barrier is **closed**
while any row has no `approved_at`, and open when every row has one; no row
at all is the normal, open state. That is safe only because the restore hook
gates leadership: the database manager runs `raise` on the restored, promoted
database before the node takes the leader key, so no hub reaches a restored
database before its row exists. A deployment that restores without that hook
gets no barrier at all, and must not rely on "no row" meaning a restore was
reconciled.

- **Raise.** The restore tooling runs `ah server restore-barrier raise`
  ([CLI/server.md](CLI/server.md)) against the restored database before any
  replica serves. It first applies the hub's normal migrations, the ones a
  server start applies, so a backup taken before the barrier table existed
  can still be raised (otherwise it would stay out of service). It then
  writes the row closed. The horizon is the restored point in time, or
  `latest` when every archived change was replayed (then no resource counts
  as newer than the horizon). The hook passes the point in time as the
  restore's recovery target names it, so `raise` reads it with PostgreSQL's
  `timestamptz` input rules (`2026-12-01 10:15:00+00` as well as RFC 3339)
  and records it in UTC; two spellings of one instant are the same horizon.
  The database manager may run the hook again
  after a failure: raising the same `restore_id` with the same horizon
  changes nothing, with another horizon it is refused, and raising another
  restore while one is closed is refused, naming the open one.
- **Reconcile.** While the barrier is closed, the reconciler's singleton
  holder runs steps 2-4 instead of a destructive pass (§ 10 FHA-AREQ8 keeps
  it to one replica): it inventories every provider account/region it
  resolves, records each one's progress in the row, compares creation times
  with the restored horizon and reconstructs the leases it can prove. A
  deferred account is recorded with the deferral's reason and logged at
  warn with the account and the reason. When every account it resolves is
  inventoried or excluded, it sets `reconciled_at`. A replica restarted
  halfway resumes from the recorded progress.
- **Exclude.** An account that cannot be inventoried keeps the restore
  unreconciled, whatever the reason. That includes an orchestrator that
  resolves only to its built-in default endpoint (`nomad-job` without
  `NOMAD_ADDR`): the restore ignores the lease gate that skips it in a
  normal pass, because a lease made after the horizon is exactly what the
  restored database lacks, so "no lease names it" cannot excuse it. When the
  operator knows the deployment has nothing there, `ah server
restore-barrier exclude` records the account as excluded on the closed
  row, with the operator, the time and a note. An excluded account counts
  toward `reconciled_at` and stays excluded on later passes. Exclusion is
  the operator's decision, recorded on the row like the approval; nothing
  excludes an account by default. It is refused for a restore id that is
  not the closed row, once the row is approved, and for an account the
  reconciler has not recorded on the row; excluding an account that was
  inventoried changes nothing.
- **Approve.** `ah server restore-barrier approve` records the operator
  (step 5) with the `restore_id`, refuses while `reconciled_at` is unset (so
  while any account is deferred and not excluded), and
  in one transaction sets `approved_by`, `approved_at`, the note and
  advances `deletion_enabled`. The row is the approval's durable audit
  record (`approved_by`, `approved_at`, `approval_note`); the hub keeps no
  separate audit table for operator approvals, and the command also logs
  the approval as an `ah_audit` event on its stderr. Normal reaping resumes
  on each worker's next claim.
- **Workers read it in the claim's transaction.** The reaper, the
  unknown-resource quarantine's deletion and the operations worker for a
  destructive operation read the barrier in the same transaction as their
  claim; while it is closed they make no destructive provider call and
  report the claim deferred by the barrier. Creating, starting and renewing
  are not destructive and continue. The safety-action importer is not among
  them: it makes no provider call, and the `desired=terminated` it records
  is acted on only by the reaper, which is gated.

This is the operational counterpart of the `db_restore_with_live_cloud_resources`
release gate in the milestones.

## 4. HA: team-sharded ownership + executor gateways

Target topology: **N AH server replicas** behind a load balancer, all
reading/writing **one shared, highly-available Postgres** (the
`sqlx-postgres` path; SQLite remains the single-node/local default). The
fleet is **active-active**, but it has **two independent sharding axes**,
because an executor may serve **multiple teams** (Glossary; one executor =
one long-lived QUIC connection, Executor-Enrollment) and therefore its
connection cannot belong to any single team owner:

1. **Team/session ownership — sharded by a splittable partition key.** Each
   shard is owned by exactly one replica at a time, the _single writer_ for
   that partition's sessions and instance leases. This avoids per-session
   distributed coordination. The shard key is **not** the raw team id; it is

   ```text
   shard_id = org_id : shard_kind : partition_id
   ```

   so the unit of ownership is splittable **from day one** without changing
   any API contract. A small org maps to a single partition (`partition_id`
   = `0`/`default`); a large or hot org is subdivided by workspace, project,
   or stable hash bucket — its first heavy customer must not become an
   un-splittable noisy neighbour. Splitting and merging shards are
   themselves **durable state machines with a cutover epoch**: the old owner
   quiesces at epoch _e_, the new partition owners start at _e+1_, and any
   in-flight operation carrying epoch ≤ _e_ is fenced exactly like an
   ordinary stale-owner operation (see the operations ledger below). We
   start every org at one partition and split only when DB load or session
   concurrency justifies it; the routing and schema never assume one
   partition per org.

2. **Executor-connection ownership — sharded by `(executor_id, org_id)`.**
   An **executor gateway** owns the QUIC connection for each executor it
   holds, independent of which teams that executor serves. An executor id
   alone does not name one executor: an attested id is the cloud instance
   id, which is not unique across organizations, so the unit of ownership is
   the executor id together with the organization its validated SVID
   authorizes (see "Connection ownership is keyed by `(executor_id,
org_id)`" below). Gateway is a
   _role_ (it may share the binary), but in **hosted production it runs as a
   separate deployment pool** from the HTTP/API replicas (Finding from
   review): long-lived QUIC gateways and stateless HTTP have different
   scaling, network, rollout, and graceful-drain needs, and co-locating them
   couples an ordinary web rollout to thousands of executor reconnections.
   Operations/command/reconciler workers likewise run as their own pools with
   **separate DB connection budgets** so a busy queue cannot starve
   authorization or safety operations. A small self-hosted deployment may
   still co-locate everything in one process.

> This reverses the earlier "team owner also holds the connection"
> simplification: that only held when executors were team-bound. With
> multi-team executors a **durable command queue** between session workflows
> and executor gateways is required (and reintroduced below).

**First release defers team-actor ownership (Finding from review).** The two
axes are not equally necessary. Axis 2 (executor-connection ownership) is
**unavoidable** — a QUIC connection physically terminates at exactly one
replica. Axis 1 (a long-lived in-memory _actor_ that single-writes a team's
sessions) is only needed for actor locality or serialization _beyond_ what
durable DB state transitions already give. So the **first production
release** runs the simpler model:

- any API replica may transactionally mutate a session workflow;
- conflicting transitions are prevented by **optimistic concurrency** —
  compare-and-swap on a row `version` (or the `shard_epoch`), not a
  long-lived owner lease;
- the replica appends a durable `operations`/`commands` row; workers claim
  those from Postgres (`FOR UPDATE SKIP LOCKED`);
- **only executor connections have gateway ownership** (axis 2).

This removes shard-lease churn, owner lookups, internal request proxying for
ownership, and an entire split-brain axis from the launch surface. The
`shard_id` column and the splittable key stay in the schema so a
demonstrably hot org can later be given actor ownership (a
`PostgresShardCoordinator`) **without an API change** — but that coordinator
is added only when load measurements justify per-org serialization, not at
launch. The fencing machinery below (epochs, the operations ledger,
executor-side epoch checks) applies to _both_ models; under the first-release
model the "epoch" is simply the CAS `version` rather than an owner-lease
epoch.

**Deployment-mode matrix (which process writes, and whether owner routing is
live).** Exactly one write model is active per deployment, and each is a
coherent point on the same schema — the columns and fencing tuple never change
between them:

| Mode                                                               | Who writes a session/shard row                | Concurrency control                                                   | `OwnerRouter` (internal owner routing)                                                       |
| ------------------------------------------------------------------ | --------------------------------------------- | --------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| **single-node** (`SingleNodeCoordinator`, open-source default)     | the one replica                               | none needed (no peers)                                                | inactive                                                                                     |
| **db-claimed active-active** (first hosted release)                | **any** API replica                           | **optimistic CAS on `shards.epoch`** — the CAS version _is_ the epoch | implemented + tested, not on the live REST path (no concurrent in-process actor to proxy to) |
| **actor-owned shard** (`PostgresShardCoordinator`, load-triggered) | the shard's owning replica (in-process actor) | single-writer owner lease + epoch                                     | **live**                                                                                     |

There is no single-writer _owner lease_ in the first hosted release: correctness
comes from the CAS, not from one replica holding a long-lived shard lease. The
owner-lease + actor model is a later, load-justified addition, not the launch
posture.

**Shard leases + fencing (both axes).** A durable `shards` row (team) and
`executor_gateways` row (one organization's executor) each carry
`owner_node`, a monotonic
`epoch`, and a `lease_deadline` the owner renews by heartbeat. Replicas
claim unowned/expired rows leaderlessly with `SELECT … FOR UPDATE SKIP
LOCKED` (bumping `epoch`); on owner death a peer claims and runs reconcile

- salvage (§3, §6). `SKIP LOCKED` is used only for this queue-style
  claiming, not for general reads.

Lease deadlines are computed and compared in **database time, never on
application-host clocks** (Finding from review) — VM suspension, NTP
corrections, or clock skew between replicas would otherwise cause premature
failover or split ownership. Renewal is a conditional update fenced on
owner + epoch:

```sql
UPDATE shards
   SET lease_deadline = transaction_timestamp() + $ttl
 WHERE cell_id = $cell AND shard_id = $id AND owner_node = $node AND epoch = $epoch;
```

A claim treats a row as expired only when `lease_deadline < transaction_timestamp()`
evaluated on the database. (A paused process can still wake after losing its
lease — that is exactly why side effects are additionally fenced by
operation identity and downstream validation, below; lease timing alone is
never the safety boundary.)

**Fencing external side effects — the operations ledger (Finding from
review).** A shard `epoch` checked _inside a DB transaction_ does **not**
prevent a paused ex-owner from calling the cloud after its shard was
reassigned (epoch valid → pause → lease expires → peer claims → both
provision). The guarantee we actually provide is **at-least-once delivery with
idempotent or reconciled effects** — not unconditional exactly-once
execution, which no cloud provider offers. Every state-changing substrate
call goes through a durable **operations** outbox, made _effectively_ once
at the provider via a provider-native idempotency token plus reconciliation:

- The owning replica writes the `operations` row **in the same
  transaction** as the lease/state change (epoch stamped on it).
- A worker executes it **only while its shard epoch is still current**,
  using a **stable provider idempotency token derived from `operation_id`**
  (AWS `ClientToken`, GCP `requestId`, etc.) — _never_ a freshly generated
  value — so a duplicate call from a stale owner is a no-op at the
  provider, not a second VM.
- An ambiguous timeout sets the op `uncertain`; reconciliation resolves it
  (adopt-by-tag or retry), and we never blindly re-create.
- **Adapters advertise their idempotency capability.** Provider idempotency
  windows and features differ, so each cloud adapter declares whether an
  operation supports a native idempotency token (and its retention
  duration), deterministic resource naming, lookup by operation/resource
  tag, and safe retry after an ambiguous timeout. Where native idempotency
  is weak or absent, the operation **must** use deterministic naming + a
  durable operation tag + inventory lookup + operator quarantine instead of
  a blind retry. An editable cloud tag alone is never treated as proof a
  resource is safe to delete. Each adapter also derives a
  **`safe_for_crash_recovery`** capability flag — `true` only when it exposes at
  least one crash-durable discovery path: native provider idempotency (a token
  that survives a create/crash race) **or** a durable-tag inventory whose `list`
  reliably returns the resource by its `lease_id`/`ah-owner` tag. Providers that
  offer neither (e.g. no server-side idempotency token _and_ no queryable
  creation tag — the OVH / no-tag orphan case) report `false`.
- **Launch admission for a `session_instance` lease (paid per-session
  substrate) MUST reject any orchestrator whose adapter reports
  `safe_for_crash_recovery = false`.** A crash between "create returned on the
  substrate" and "id persisted in the lease" would otherwise leak a billing VM
  with no way to rediscover it, defeating the I1/I2 write-ahead guarantee. Such
  adapters are admissible only for non-billable or explicitly best-effort kinds
  where an undiscoverable orphan cannot cost money. This flag is derived from the
  per-field idempotency declaration in the
  [Cloud-VM-Adapter-Protocol §3.2.4](Cloud-VM-Adapter-Protocol.md) idempotency
  descriptor (`idempotency_key` / `provider_client_token` / canonical
  ownership tags) and the §4 capability bits.
- **Executor-side validation:** every executor RPC carries the canonical
  tuple `{cell_id, shard_id, shard_epoch, operation_id}`, and the executor
  **rejects any `shard_epoch` lower than the highest it has accepted _for
  that `(cell_id, shard_id)`_**. The accepted-epoch state is persisted
  keyed by `(cell_id, shard_id)` — never by team and never as one global
  value — so a buffered command from an old owner of shard A cannot execute,
  while shard B's independent epoch is unaffected.
- **Shard split/merge retires the old `shard_id` (Finding from review).** Because
  the executor's accepted-epoch counter is keyed by `(cell_id, shard_id)`, a
  split — which creates **new** `shard_id`s (partition 0 → partitions 1 and 2) —
  would otherwise leave the retiring `shard_id`'s counter frozen: a paused
  ex-owner of partition 0 could later dispatch a non-idempotent command under the
  **old** `shard_id`, and the executor, having seen no newer epoch for that
  now-defunct shard, would accept it — split-brain against a session the new
  partition owner now safely holds. So the split/merge state machine, gated by
  `shards.split_state` / `split_cutover_epoch`, retires every old `shard_id`
  with a **tombstone epoch bump to `MAX_INT`**. A retired `shard_id` is
  permanently fenced: any later command under it is rejected as below-epoch, and
  the session's authority lives only under the new `(cell_id, shard_id)`.

  Because an executor can be **offline** at the instant of the split, a live
  broadcast can never be the fence — an offline executor could never confirm it.
  Retirement is therefore **durable**, not broadcast-gated: the split/merge state
  machine writes a **retirement tombstone** to `shard_retirements` keyed
  `(cell_id, retired_shard_id, retire_epoch)` **in the same transaction** that
  advances `split_state`, and:
  - new partition owners may begin dispatching once the tombstone is **durably
    committed** and a **bounded drain** of in-flight commands under the old
    `shard_id` has completed (or the drain deadline elapsed) — **not** after every
    executor has ack'd, which an offline recipient could never do;
  - a live `RetireShard` broadcast to currently-connected executors is a
    best-effort fast path only;
  - on **every executor reconnect / `Hello`**, the gateway syncs the set of
    retirement tombstones for shards that executor has ever accepted **before it
    dispatches any command**, so an executor that missed the broadcast still
    learns the shard is retired;
  - the executor **persists** retired `shard_id`s (alongside its per-`(cell_id,
shard_id)` accepted-epoch state) and rejects any command under a retired
    `shard_id` as below-epoch even if it never saw the live broadcast;
  - the `offline_reconnect_after_split` gate proves an executor disconnected
    across the split rejects a buffered old-`shard_id` command on reconnect and
    accepts work only under the new `(cell_id, shard_id)`.

**Gateway database principal (hosted).** The gateway pool connects to the
shared database as its own product-owned login, `ah_executor_gateway`
(`AH_GATEWAY_DATABASE_URL`), never as the HTTP request role or a background
worker. `ah-migrate` creates it with every privileged attribute disabled and
no parent role — in particular not the platform worker, whose
cross-organization authority spans sessions, tasks, channel secrets and tenant
data keys — and grants it exactly the control plane it runs: `server_nodes`
(register and heartbeat), `executor_gateways` (ensure, claim, renew,
release, and rebinding a live lease to a renewed serial of the same
identity), read-only `issued_svids` lookups of the serial a connection
presents (at `Hello`, periodically and before everything it delivers on the
connection; [Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)),
`commands` claiming (SELECT, DELETE for retention, and UPDATE of the
claim/result columns only — it never enqueues and cannot retarget a command),
and `executor_features` writes stamped with the organization of the SVID it
validated (replace and clear, plus UPDATE of `health`, `health_detail` and
`updated_at` only, for a heartbeat's health diff). It reads no placement:
to issue an executor its session's recording-upload token it executes one
SECURITY DEFINER predicate, `executor_session_placement_is_live()`, which
answers only whether that session is placed on that SVID-proven executor of
that organization and still live
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#security-definer-resolvers)).
It reads and writes no login request either: to verify a compute order when a
machine the order bought enrolls (FBAL-AREQ9) it executes two SECURITY
DEFINER functions, `compute_orders_for_enrollment()`, which lists the
SVID-proven organization's approved orders, and
`compute_order_record_enrollment()`, which records that executor on one line
of one of them.
`executor_gateways` is control plane, keyed by `(cell_id, executor_id, org_id)`: `org_id` is the
organization the connection's validated SVID authorizes, copied from
`issued_svids.tenant` of the exact serial the gateway validated (never a
`Hello` claim), and the gateway refuses to bind a lease to any other. It
carries no team column. It takes the forced tenant floor keyed on `org_id`,
but no request traffic is served from it: the request role holds no
privilege on it, and the gateway reaches it through a constant-true policy
scoped to its login, so every gateway statement names the organization
itself. Hosted placement and the executor inventory read their own
organization's leases through a SECURITY DEFINER presence resolver
(`executor_gateway_presence()`), inside the requesting organization's signed
transaction; it returns a lease only when its `org_id` is the signed
organization and its bound `svid_serial` is an issuance of that organization.
`issued_svids` itself is forced row-level security keyed on `tenant`. The gateway's policies on the
forced-RLS relations it shares with tenant traffic are constant `true`, so the
tenant predicate (whose signed-context verifier only the request, worker and
maintenance roles may execute) is folded out of the gateway's plans. The
hosted REST server refuses to boot when any of this posture drifts, and the
gateway itself refuses to start on a login that lacks it.

**Command delivery — durable queue between session workflows and gateways.** A
session workflow enqueues a `commands` row (idempotent on `command_id`); the
gateway that owns the target executor's connection consumes it (`FOR
UPDATE SKIP LOCKED`), dispatches over QUIC, and records the result.

**Gateway failover is reconnect + reassignment + redelivery, not connection
"adoption" (Finding from review).** A live QUIC connection terminates at one
server instance and cannot be handed to a peer — packets keep reaching the
instance holding connection state (QUIC LB deployments route by connection
id; client migration ≠ moving server-side state). So the failover sequence is
explicit and distinct steps, not "a peer adopts the connection":

1. the owning gateway dies;
2. the **executor detects connection loss**;
3. it **reconnects and re-authenticates** to another gateway (load-balanced);
4. **gateway ownership** of that `(executor_id, org_id)` lease is reassigned
   (lease claim);
5. **expired command claims** are reclaimed by the new owner;
6. **executor-side durable dedupe** prevents double execution on redelivery.

The acceptance tests name these as separate properties (reconnect, ownership
reassignment, command redelivery) rather than asserting a single "adopt".

**Transport + drain requirements** (so a gateway loss isn't a thundering
herd): executor reconnect uses backoff `1,2,5,10,30,60`s with **full jitter
(0.5×–1.5×)**; gateways may return a signed `RetryAfter`; each gateway
**rate-limits new handshakes independently** of its active-connection count;
**ownership is committed only after successful executor auth + `Hello`**;
during a Postgres outage a gateway may hold _provisional in-memory presence_
but **does not dispatch newly-created normal commands**. Rollout **drain**:
mark draining → remove from new-connection LB → notify ~5% of executors every
10s (they reconnect with jitter) → wait for streams to quiesce → force-close
only after the drain deadline.

**Routing — any-replica ingress + internal owner routing (Finding from
review).** Correctness must **not** depend on sticky load-balancer sessions
or client-facing `307` redirects: redirects break SDK requests with bodies,
auth headers/cookies, SSE/WebSocket reconnects, idempotency behaviour, and
private replica endpoints, and they race ownership changes mid-redirect. So
**any replica may accept any request**:

1. the receiving replica authenticates and authorizes the request;
2. it looks up the current shard `owner_node` + `epoch`;
3. if it is not the owner, it **proxies over authenticated internal RPC**
   to the owner (not a client redirect);
4. on a stale-owner response it refreshes ownership and **retries once**.

Sticky LB hashing on the shard key is allowed only as an _optimization_ to
reduce proxy hops — never as the reliability mechanism. SSE/WebSocket
consumers reconnect to any replica and resume from a **durable event
cursor**; stickiness is not a substitute for durable cursors. Executor QUIC
connections route to a gateway **by `executor_id`** (not by team — the team
may not even be visible during the QUIC handshake). Cross-team reads ("list
my teams") are served by any replica off the shared DB.

The internal forward is itself authenticated: the proxied call carries a
**signed service principal + the original authorization context**, not a
user-controlled forwarded header. For **destructive or privileged**
actions the receiving owner **re-checks current membership and permissions
against the DB** rather than trusting a cached role or the forwarded claim —
a forwarded request is an authenticated _hint_, never the authorization.

**Load-balancer-to-replica transport.** 🚧
([gap](../issues/2026-12-07-the-load-balancer-proxies-to-any-backend-over-plain-http.org))
The hop from the load balancer to a replica carries every client's bearer
tokens, session cookies and request bodies, and the replica takes the
client's address and scheme from the forwarding headers the load balancer
writes. A backend is therefore reached over one of three transports, and the
load balancer module (`services.agent-harbor.load-balancer`,
[nix/nixos-modules/README.md](../nix/nixos-modules/README.md#servicesagent-harborload-balancer))
refuses at evaluation any backend that is on none of them:

1. **Loopback.** The backend address is `localhost`, in `127.0.0.0/8`, or
   `::1`: the replica runs on the load balancer's host, and the hop is plain
   HTTP. This is the single-host hub (`ah-fleet-hub`), whose REST listener
   binds loopback.
2. **Mutual TLS.** The load balancer connects over TLS 1.3 and verifies the
   replica's certificate against a backend CA that the operator names (never
   the system trust store) and against the backend's name. It presents a
   client certificate issued by the same CA. The replica serves its REST
   listener over HTTPS (`--rest-tls-dir`) and requires a client certificate
   that chains to that CA (`--rest-tls-client-ca`,
   [CLI/server.md](CLI/server.md)); a handshake without one fails. The
   backend CA is the deployment's own and is separate from the certificate
   the load balancer presents to clients.
3. **A named WireGuard network.** The backend address lies within the
   `allowedIPs` of a peer of a WireGuard interface that the operator names
   for that backend and that is declared on the load balancer's host.
   WireGuard authenticates both ends by their keys and encrypts the hop, so
   the hop inside the tunnel is plain HTTP. The replica binds its REST
   listener to its address on that interface only.

A network the module cannot name and check (a cloud VPC, a VLAN, a firewall
rule) is not one of these transports: a backend on it uses mutual TLS. On
every transport the replica reads the forwarding headers only from the load
balancer's address on that transport (`webui.trusted-proxies`,
[WebUI-PRD.md](WebUI-PRD.md) WSIGN-AREQ5).

**First-release status (implementation note).** The internal owner-routing
mechanism (`OwnerRouter`/`OwnerHandler`: authenticated internal proxy, signed
service principal, stale-owner retry-once, owner-side membership re-check) is
implemented and exercised by the durable-HA test suite, but in the
**first-release db-claimed active-active model it is not yet on the live REST
request path** — correctness is provided by **optimistic compare-and-swap on
`shards.epoch`** (the epoch _is_ the CAS version, per the deployment-mode
matrix above), so concurrent writers landing on different replicas are
serialized by the CAS rather than by routing to a single owner, and a second
replica never needs to proxy a concurrent writer. The router activates when
**axis-1 in-process actor ownership** (`PostgresShardCoordinator`) lands
(multiple replicas holding live actors for distinct shards); until then the
library + its tests guarantee the mechanism is correct and ready, not that it is
on the hot path. This is the intended staging, not a
gap. Either way, the **no-client-`307`** invariant holds: the first-release path
never redirects clients across replicas.

**Requests for a connection another hub replica holds (§10, FHA-AREQ7;
plan milestone FHA-M9).** Writes need no owner routing, but a daemon's reverse
stream and an executor's QUIC connection end on one replica, and a request on
another replica that needs them must reach that one. In a hub's `db-claimed`
mode ([CLI/server.md](CLI/server.md) § "ENVIRONMENT (hub replicas)") the
owner routing above is therefore on the live path for those requests, keyed
by a **presence row** rather than a shard:

- **Presence rows.** An executor's connection is its `executor_gateways`
  lease (axis 2 below), renewed by the gateway that terminates it. A daemon's
  reverse stream
  ([Auto-Daemonization.md § Daemon as local proxy](Auto-Daemonization.md#daemon-as-local-proxy-and-fleet-connection-broker-for-connected-servers),
  item 6) is a `daemon_channels` row `(org_id, device_id, owner_node,
generation, lease_deadline)`: written when the stream opens, replacing the
  row of an older stream as the stream replaces it; renewed at the node
  lease's cadence (a third of `AH_NODE_LEASE_TTL_SECS`) while the stream
  stays open; deleted when the stream closes if the row is still its
  generation. A row whose `lease_deadline` has passed in database time names
  no connection.
- **Route rows name a session's executor.** A session that runs on an
  executor is routed by the replica that terminates the executor's
  connection, which records the route as an `executor_session_routes` row
  `(session_id, org_id, executor_id, executor_session_id)`. The replica's
  router writes the row whenever it routes the session to an executor,
  replacing the session's earlier row (an executor that reconnects to
  another replica re-registers its routes there, overwriting the rows a
  dead replica left), and deletes it when the route is dropped; the
  session's end and the reconciler's reap of its lease delete it too, so a
  row never outlives its session. A route row names only the executor,
  never a replica: which replica holds the executor is decided by the
  executor's own live `executor_gateways` row, and a route row whose
  executor has no live gateway row is answered `503 origin_unreachable` at
  once, never forwarded to a replica that is gone. A replica serving a
  forwarded pull RPC serves it only when the route row's `org_id` is the
  forwarded caller's organization. A route registered without an organization has no `org_id`;
  it is served only to a forwarded caller that has none either, which is a
  single-owner hub's case. An absent organization never matches a present
  one, in either direction.
- **Calls with a deadline are forwarded.** A request answered within the
  client's call (attaching to a session, its diff, logs, files,
  participants, snapshots, a prompt or a claim relayed to the daemon, and
  an executor's pull RPCs) is forwarded to the replica the presence row
  names, at the internal endpoint it registered in `server_nodes.endpoint`,
  over mutual TLS. That replica serves it as it serves a local request and
  streams the answer back, an attachment for as long as it lasts. When the
  named replica no longer holds
  the connection (it moved), the caller reads the row again and retries
  once.
- **What a replica trusts in a forward.** It accepts a forward only on its
  internal listener, and only from a peer that presents a certificate the
  deployment's internal CA signed (mutual TLS); nothing forwarded is
  accepted on the public listener. The forward carries the original
  caller's authorization context, which the receiving replica treats as the
  caller's identity: it applies the same organization scoping as to a local
  request from that caller, and re-checks a destructive action against the
  database as above, never trusting a forwarded role.
- **Commands go through the durable queue.** A command to an executor that
  is not answered within the call is enqueued as an M5 `commands` row on
  whichever replica receives it, for every executor, not only BYO ones; the
  gateway holding the connection dispatches it (below).
- **A daemon's answer finds its request, and only its request.** The
  daemon answers on `POST /api/v1/daemon-channel/{requestId}`, which can
  reach any replica. The replica that receives an answer authenticates the
  posting device as for any request, before it forwards anything. The
  request id names the replica awaiting it, and a replica that receives an
  answer it is not awaiting forwards it there, with the posting
  `(org_id, device_id)`. The awaiting replica accepts it only when that
  request id was issued to that `(org_id, device_id)` and is still pending,
  and refuses anything else. The id is unguessable: it names a replica, but
  knowing it grants nothing, and an answer from another device, even one
  of the same organization, never reaches the request.
- **No live row: unreachable at once.** A request whose daemon or executor
  has no live presence row is answered `503 origin_unreachable` as on a
  single node; nothing waits for a reconnect.
- **The reconciler counts a peer's connection.** An executor is live for
  the reconciler's salvage rule (§3) when its own `executor_gateways` row,
  the lease's `(cell_id, executor_id, org_id)`, is live in database time,
  whichever replica holds it, as well as when this replica's own presence
  registry says so. Another executor's row, even one of the same
  organization, says nothing about it. A reconciler therefore never reaps
  an executor connected to a peer while that executor's own row is live.
- **A dead replica's connections move.** Its daemons and executors
  reconnect through the hub's address to a surviving replica, which takes
  the presence row over: a daemon's at once, by its newer generation; an
  executor's when the dead replica's gateway lease expires (axis 2). A
  request in flight on the dead replica fails, and its client retries it.

```sql
CREATE TABLE server_nodes (             -- replica registry + liveness
  node_id TEXT PRIMARY KEY, version TEXT NOT NULL, endpoint TEXT NOT NULL,
  started_at TEXT NOT NULL, heartbeat_at TEXT NOT NULL
);
CREATE TABLE shards (                   -- team/session ownership (axis 1)
  cell_id TEXT NOT NULL,
  shard_id TEXT NOT NULL,              -- org_id : shard_kind : partition_id (splittable)
  org_id TEXT NOT NULL, partition_id TEXT NOT NULL,
  owner_node TEXT REFERENCES server_nodes(node_id),  -- NULL = claimable
  epoch INTEGER NOT NULL DEFAULT 0,     -- the shard_epoch: meaningful ONLY for this (cell_id, shard_id)
  -- lease_deadline is set/compared in DB time, never host clocks (see below)
  lease_deadline TIMESTAMPTZ NOT NULL,
  split_state TEXT, split_cutover_epoch INTEGER,  -- non-NULL during a split/merge
  PRIMARY KEY (cell_id, shard_id)       -- composite: the fencing key is (cell_id, shard_id)
);
CREATE TABLE executor_gateways (        -- connection ownership (axis 2)
  cell_id TEXT NOT NULL,
  executor_id TEXT NOT NULL,
  owner_node TEXT REFERENCES server_nodes(node_id),
  epoch INTEGER NOT NULL DEFAULT 0,     -- meaningful ONLY for this (cell_id, executor_id, org_id)
  lease_deadline TIMESTAMPTZ NOT NULL,
  svid_serial TEXT,                     -- the exact issued SVID the live connection presented
  org_id TEXT NOT NULL,                 -- issued_svids.tenant of that SVID (never a Hello claim)
  PRIMARY KEY (cell_id, executor_id, org_id)
);
CREATE TABLE shard_retirements (        -- durable RetireShard tombstones (offline-safe fencing, see split/merge)
  cell_id TEXT NOT NULL,
  retired_shard_id TEXT NOT NULL,
  retire_epoch INTEGER NOT NULL,        -- tombstone epoch (MAX_INT sentinel); permanently fences the old shard_id
  move_id TEXT, split_cutover_epoch INTEGER,
  created_at TIMESTAMPTZ NOT NULL,
  PRIMARY KEY (cell_id, retired_shard_id, retire_epoch)
);
CREATE TABLE operations (               -- outbox: at-least-once delivery, effectively-once via idempotency token + reconcile
  operation_id TEXT PRIMARY KEY,
  cell_id TEXT NOT NULL, shard_id TEXT NOT NULL,           -- the shard whose epoch fences this op
  org_id TEXT NOT NULL, lease_id TEXT,                     -- org_id for scoping only, not fencing
  shard_epoch INTEGER NOT NULL, op_type TEXT NOT NULL,      -- create|delete|stop|snapshot|exec
  provider_idempotency_key TEXT NOT NULL,                  -- derived from operation_id
  state TEXT NOT NULL,                                     -- queued|running|succeeded|uncertain|failed
  attempt INTEGER NOT NULL DEFAULT 0, next_attempt_at TEXT,
  provider_handle TEXT, result TEXT,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  FOREIGN KEY (cell_id, shard_id) REFERENCES shards(cell_id, shard_id)  -- composite FK on the fencing key
);
CREATE TABLE commands (                 -- session workflow → executor gateway delivery (work queue)
  command_id TEXT PRIMARY KEY, executor_id TEXT NOT NULL,
  cell_id TEXT NOT NULL, shard_id TEXT NOT NULL,           -- the shard whose epoch fences this command
  org_id TEXT NOT NULL,                                    -- scoping only
  shard_epoch INTEGER NOT NULL, verb TEXT NOT NULL, payload TEXT,
  idempotent BOOLEAN NOT NULL,            -- false ⇒ result is retrieved, not re-executed
  state TEXT NOT NULL,                    -- queued|claimed|sent|succeeded|failed|outcome_unknown|cancelled|dead_letter
  claim_owner TEXT, claim_deadline TIMESTAMPTZ,
  attempt_count INTEGER NOT NULL DEFAULT 0, next_attempt_at TIMESTAMPTZ,
  priority INTEGER NOT NULL DEFAULT 0, expires_at TIMESTAMPTZ,
  result TEXT, error_class TEXT,          -- error_class drives retry vs dead-letter
  created_at TIMESTAMPTZ NOT NULL, completed_at TIMESTAMPTZ,
  FOREIGN KEY (cell_id, shard_id) REFERENCES shards(cell_id, shard_id)  -- composite FK on the fencing key
);
```

**Schema fencing invariant (enforced by test).** Every HA table that carries a
`shard_epoch` column MUST also carry both `(cell_id, shard_id)` and reference
`shards(cell_id, shard_id)`; and every `shard_epoch` comparison MUST be keyed by
`(cell_id, shard_id)` — never by team, never by `org_id`, never globally. A
schema-lint gate (`ha_schema_fencing_invariant`) fails CI if any table declares
`shard_epoch` without both fencing-key columns, if any HA table carrying
`shard_epoch` lacks the composite FK, or if a lease/operation/command/executor
dedupe path compares an epoch on any key other than `(cell_id, shard_id)`.

**Canonical identity tuple (Finding from review).** An epoch is meaningful
_only_ relative to the exact shard whose ownership generated it: "epoch 12
of shard A" says nothing about "epoch 7 of shard B", so once an org splits
into partitions a single highest-epoch compared by team or globally is
**wrong**. Every lease, operation, command, executor RPC, dedupe entry, and
audit record therefore carries the same tuple:

```text
cell_id · org_id · shard_id (= org_id:shard_kind:partition_id) · shard_epoch · operation_id|command_id
```

`org_id` is for scoping/authorization; **`(cell_id, shard_id)` is the
fencing key** and `shard_epoch` is only ever compared _within the same
`(cell_id, shard_id)`_. `instance_leases` carries `(cell_id, shard_id)` (its
shard key, composite-FK'd to `shards`) plus `org_id` for scoping; per-lease
`owner_node`/`fence` are dropped — ownership/fencing live on `shards`,
external-effect fencing on `operations`. There is no `team_id` fencing column
anywhere: "team" is a scoping synonym for `org_id`, and the shard key is always
the composite `(cell_id, shard_id)`.

**Canonical mutation identity across surfaces (Finding from review).** A single
client-originated **mutation id** is the one idempotency identity for a mutating
request, and each hop's key is **derived from it deterministically** rather than
being an independently-named token. This is the canonical definition the other
surfaces reference; the id flows edge-to-executor as:

```text
REST `Idempotency-Key` (header)  →  daemon `control_command_id` (+ `payload_hash`)
   →  HA `command_id` / `operation_id`  →  executor `rpc_id`
```

- The **root** is the client `Idempotency-Key` on a mutating REST request (the same
  header the daemon consumes as `control_command_id`, see
  [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md#control-rpc)).
- The HA layer records it as the `commands.command_id` (session-workflow→gateway)
  and, for a substrate side effect, the `operations.operation_id`; both are
  **derived from** the root key so a retry at any layer collapses to the same
  downstream row rather than issuing a second command/operation.
- The executor RPC carries it as `rpc_id` (with `task_id` as the session/task
  scope), so [Executor-Enrollment.md §6.5](Executor-Enrollment.md) dedupe keys on
  the same identity.
- `payload_hash` binds the request body at every hop, so a reused key presented
  with a different payload is rejected (never silently re-bound to a new action) —
  the same rule the daemon and `request_idempotency` enforce.

Because every hop's key is a deterministic function of the one root id, an
end-to-end retry (browser → daemon → HA → executor) is idempotent at each layer
without any layer having to reconcile differently-named identifiers.

**Command-delivery contract (Finding from review).** The `commands` table is
a real work queue, with explicit rules rather than a bare insert/consume:

- **Claiming.** A gateway claims rows for executors it owns with `FOR UPDATE
SKIP LOCKED`, setting `claim_owner` + a DB-time `claim_deadline`. If a
  gateway dies, its claims expire and a peer reclaims them — the same
  leaderless pattern as shards. A row is claimed only through a connection
  bound to the row's own organization, matching `(executor_id, org_id)`
  against the tenant of the SVID the live connection presented: an executor
  id is not unique across organizations (an attested id is the cloud
  instance id), so another organization's command under the same id stays
  `queued` for that organization's connection. The gateway's row policy on
  `commands` is organization-agnostic, so this predicate is part of the
  claim itself.
- **Gateway presence is keyed by `(executor_id, org_id)`.** The gateway's
  in-memory presence registry holds one binding per executor id **and**
  organization of the SVID the connection presented, for both the presence
  state machine and the live connection. Two organizations' executors
  connected to one gateway under the same id are independent: each keeps its
  own row, heartbeats, reap and connection, and one's disconnect never drops
  the other. The set of connections the gateway owns for claiming is the set
  of these pairs.
- **Dispatch re-reads the command's own organization's connection.** Between
  claim and dispatch the connection the claim matched can go away. So the
  dispatcher reads, under one lock, the connection bound to the command's
  `(executor_id, org_id)` (or an untenanted local one) together with its
  tenant; another organization's connection under the same id is never a
  candidate, and a connection whose hosted tenant differs from the command's
  `org_id` is refused as defense in depth. When the command's organization has
  no connection (it disconnected, and perhaps only another organization's
  executor is connected under the id now), the command is **requeued as
  retryable** for its own organization's connection; the requeue records
  `executor_tenant_mismatch` when another organization's executor is connected
  under the id. It is never delivered across organizations, and it is not
  dead-lettered as a poison command. The requeue is bounded by the attempt
  limit (`DEFAULT_MAX_ATTEMPTS`) and the command's TTL, like any other
  retryable failure.
- **Connection ownership is keyed by `(executor_id, org_id)`.** The
  `executor_gateways` lease has one row per `(cell_id, executor_id, org_id)`,
  `org_id` being the organization the connection's validated SVID authorizes
  (owner decision, 2026-10-01). Two organizations' executors under one id
  each hold their own lease and epoch, on one gateway or on two: one's claim,
  renewal, same-node re-claim, release or expiry never fences or frees the
  other's, and each stays connected. The gateway's in-process structures
  follow the same key: its fleet registry (heartbeat counters and the HTTP
  CONNECT relay, which refuses an executor id that names more than one
  organization's connected executor), the session routes it drops when a
  connection ends (that organization's routes, and routes bound to no
  organization), and the reconciler's lease liveness, which reads only the
  presence of the lease's own organization in a multi-tenant deployment.
- **Dispatch re-checks the connection's identity (Batch K1).** Before a
  claimed command is sent, the dispatcher reads the issuance row of the
  serial the command's `(cell_id, executor_id, org_id)` lease is bound to.
  A revoked or expired SVID is never delivered to: the dispatcher closes that
  connection and requeues the command as retryable for the executor's next,
  re-authenticated connection. A session-scoped identity
  ([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains))
  is delivered only a command for its own session; any other is
  dead-lettered as terminal (`executor_session_scope`), since no reconnect of
  that identity makes it deliverable.
- **Ordering.** Per-executor ordering is preserved (claim/dispatch in
  `created_at`/`priority` order per `executor_id`); there is no global order.
- **Long-running commands do not block the queue (Batch E1).** A command
  whose RPC answers only when an agent run ends (`ExecuteAgent`,
  `AwaitAgentResult`) is delivered on a task of its own by the gateway's worker
  loop (`command_dispatch_worker::drain_once_concurrent`), and the gateway
  renews its claim while the call is in flight (`CommandStore::renew_claim`,
  every 20 s against the 60 s claim TTL). Before this the loop waited for each
  delivery in turn, so one running agent held up every later command for every
  executor the gateway served: a task's workspace operations, its
  sub-sessions' launches, the manager harness's own SDK calls. A live
  gateway's in-flight command is never reclaimed by a peer; a dead gateway's
  renewal stops and its claim expires as before. Short commands are still
  delivered in turn, so per-executor ordering holds for them.
- **Hosted workspace writes are non-idempotent commands.** A hosted
  workspace write, milestone append, snapshot or fork
  ([Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations))
  is enqueued `idempotent = false` and runs behind the executor's command
  journal like `ExecuteAgent`, so a redelivery returns the first delivery's
  result instead of appending twice or failing its own compare-and-set. So are
  a removal, a snapshot deletion and a fork discard (Batch E2).
- **A pending task-state merge is durable (Batch E2).** A hosted session placed
  on another executor than its task's has its task state merged back when its
  agent run ends
  ([Hosted-Tenant-Isolation.md §Task state on more than one executor](Hosted-Tenant-Isolation.md#task-state-on-more-than-one-executor)).
  Its placement (`hosted_executor_assignments`) stays `merging`, an incomplete
  status, until the merge has landed: every replica resumes it after a restart
  with the other incomplete placements, and a merge that cannot reach an
  executor is retried with backoff, never dropped.
- **Cancellation vs delivery.** Cancel is a state transition that races
  delivery: cancelling a `queued`/`claimed` command stops it; a command
  already `sent` is cancelled by a follow-up command, never by mutating the
  in-flight one.
- **Out-of-order cancel/launch (executor-side tombstone cache).** Each RPC
  dispatches on its own independent, unordered QUIC stream (see
  [Executor-Enrollment.md](Executor-Enrollment.md)), so a `CancelSession`
  issued right after a `LaunchSession` can arrive on the wire **first**. Without
  protection the executor would reject the early cancel ("session not found") and
  then honor the late launch, leaving a session **billing on the executor while
  the server believes it cancelled**. The executor therefore keeps a **bounded
  tombstone cache of cancelled/terminated `session_id`s** and **rejects any
  late-arriving `LaunchSession` whose `session_id` is tombstoned**. The tombstone
  is retained for the command-retention window (long enough to outlive any
  in-flight launch) and is fenced by `(cell_id, shard_id, shard_epoch)` like every
  other command so it cannot suppress a legitimate future relaunch under a newer
  epoch.
- **Backpressure.** While an executor is disconnected its commands stay
  `queued` (not spun on); they fail to `expires_at`, then `dead_letter`.
- **Poison/dead-letter.** `error_class` separates retryable from terminal
  failures; terminal or attempt-exhausted commands move to `dead_letter`
  with an alert, never an infinite retry loop.
- **Retention.** Command rows and their dedupe records are retained for a
  defined window after `completed_at` so a late redelivery still de-dupes.
- **Executor-side durability.** The executor persists its **dedupe state and
  highest-accepted `shard_epoch` (per `(cell_id, shard_id)`) across process
  restarts** — an in-memory "highest epoch seen" does not survive an executor
  restart followed by an old buffered command.
- **Non-idempotent commands need a journal, not just a result cache.** A
  result cache only helps when the executor lives long enough to persist the
  result; a crash can occur _after_ an irreversible side effect but _before_
  the result is written, and redelivery then cannot tell whether the effect
  happened. So a non-idempotent `exec` is tracked in a durable
  **executor-local journal** with states
  `received → started → succeeded | failed | outcome_unknown`. After a crash
  observed in `started`, the command is **never auto-re-executed**. The
  hosted workspace verbs are resolved by the executor from the pre-state it
  recorded in the journal
  ([Executor-Enrollment.md §6.9](Executor-Enrollment.md#69-hosted-workspace-operations),
  "An interrupted command"), and an `ExecuteOperation` run lets its lease
  lapse and is blocked as `effect_ambiguous` until it is reconciled
  ([Graph-Workflows.md](Graph-Workflows.md#operation-executions-on-an-organizations-executor)).
  What no such rule decides is reported **`outcome_unknown`**
  (`commands.state` carries it upstream). Idempotent commands retry normally.
- **No long-lived secrets in durable payloads.** Command `payload` carries
  **references to short-lived, session-bound secrets** (fetched at execution
  time), not raw long-lived credentials; where a value must be inlined it is
  encrypted and short-TTL. A durable queue row must never become a standing
  credential store.

  **Executor credentials travel as a single-use reference.** An
  `ExecuteAgent` written to the queue carries no `credential_env` or
  `credential_files` value. The dispatching replica seals all of them into an
  **executor credential grant** (`executor_credential_grants`, one per
  command, keyed by `command_id` and deleted with it) with the deployment's
  `AH_EXECUTOR_CREDENTIAL_KEY` (the key-committing AEAD of `ah-vault-crypto`,
  the binding as associated data), and the command carries only an opaque
  reference (a format-version prefix and 32 random bytes) whose SHA-256 the
  grant stores.
  The grant is bound to the command, the target executor and its
  organization, and expires with the command (`expires_at` is the command's).
  The enqueue and the grant are one transaction
  (`CommandStore::enqueue_with_credential_grant`).

  At task start the executor redeems the reference over its own
  SVID-authenticated connection: after its journal entry is `started`, it
  opens a stream to the gateway that terminates the connection and sends a
  `RedeemCredentials` control message (`command_id`, `reference`). The gateway
  takes the executor and the organization from the connection's validated
  SVID, never from the message, and releases the credentials
  (`CredentialsRedeemed`) only when the grant is bound to exactly that
  executor, organization and command, the reference hashes to the grant's
  hash, the grant is unspent and unexpired, and the command is `claimed` or
  `sent` and unexpired. The same transaction burns the grant (its sealed
  bundle is cleared and `redeemed_at` stamped), so a replay or a racing
  redemption gets nothing; the bundle is opened before the burn commits, so a
  gateway with the wrong key spends nothing. Every refusal is the same
  `CredentialRedemptionRefused` (`credentials_refused`); the executor then
  fails the run without starting it, the gateway records the result as
  terminal, and a redelivery is answered from the executor's journal without
  presenting the spent reference again. An executor that predates the field
  ignores it and runs without the credentials, which a credentialed agent
  refuses.

  A dispatch recovered after a restart re-seals the credentials (and re-mints
  what it mints, such as an SDK token) under a new reference, and replaces
  the payload and the grant together while the command is still `queued`; the
  stopped server's reference then redeems nothing. Once the command is claimed
  or delivered, both are kept, since its executor may hold the reference. The
  dispatch that sees the command finish deletes its grant and keeps no
  reference in the finished payload. No reference, hash input or credential
  value is logged, and none reaches an event or an audit row.

  The REST replicas and the executor gateways share
  `AH_EXECUTOR_CREDENTIAL_KEY`; no database holds it, and a hosted server and
  the dedicated gateway (`ah server executor-gateway`) refuse to start without
  it. The background login installs and deletes grants; the gateway login
  reads them and may update only the burn columns; the request login holds
  nothing ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry),
  class G). A VM session launch (`/vm-sessions/launch`) calls its
  just-enrolled executor directly over QUIC and writes no durable command, so
  its scoped credentials ride that stream.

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
  Where a tenant is given its own partitions, the partition DDL is built
  from the validated tenant UUID inside one typed function call
  (`SELECT provision_tenant_partitions($1::uuid)`): table names with
  `format('%I', …)` from an allowlist of parent tables, the partition bound
  with `format('%L', …)` of the UUID. The value never reaches the DDL as a
  bind parameter, which neither a `DO` block nor a partition bound accepts.
  The call succeeds only when every listed parent exists, is partitioned
  by tenant, and has the tenant's partition afterwards; a missing or
  unpartitioned parent fails the call and names the parent.

The shared primary is the **single largest failure domain**: every replica,
shard/gateway lease, operations worker, command poller, billing reporter,
authorization lookup, and reconciler can converge on it. So the database is
protected by admission control _before_ it is exhausted, not just sized
larger (Finding from review):

- **Per-workload connection budgets**, not one global pool max — the
  operations worker, command poller, reconciler, and request handlers each
  get a bounded share so one cannot starve the others.
- **Admission control + load shedding** keyed to **database-saturation
  SLOs**: shed/queue new work before the primary is saturated.
- **Bounded queue polling** (no tight spin), **heartbeat jitter + batching**
  so renewals don't thundering-herd, and **query-timeout classes** per
  workload.
- **Per-tenant concurrency + queue quotas** so one org cannot monopolize the
  control plane.
- **Migration locks that cannot block the whole control plane** (online,
  non-blocking schema changes; never a global `ACCESS EXCLUSIVE` on a hot
  table during deploys).
- **Do not synchronously persist every executor heartbeat or live event to
  the OLTP primary.** Transient health lives in **gateway memory**; only the
  **minimum durable state** is checkpointed periodically, and bulk session
  events are written to **partitioned append storage**, not the primary's
  hot path.

The queue claiming (`SKIP LOCKED`) is correct for _consumers_ but gives an
inconsistent view and no ordering, so it is paired with explicit queue
hygiene (Finding from review):

- **Weighted fair dispatch across orgs**, not bare FIFO — a high-volume org
  cannot starve others out of the operations/commands queues. Neither can
  a slow operation: the command worker delivers its long-running verbs on
  tasks of their own, and the operations worker runs its creates on tasks
  of their own, at most 4 at once per worker (§5 step 2).
- **Age-based anti-starvation** so an old item is eventually served.
- **Partial indexes on actionable states** (e.g. `WHERE state IN
('queued','claimed')`), **bounded claim batches**, explicit **retention**
  of completed rows, and a **vacuum/bloat plan** for the high-churn queue
  tables.

**Capacity envelope (measured SLOs, not vibes).** Before a queue is moved to a
broker, PostgreSQL-backed `SKIP LOCKED` is kept — but only behind an explicit,
load-tested envelope. Each dimension has a required limit/SLO that the
saturation gate measures; a broker is adopted only once measurements show one
of these is the binding constraint:

| Dimension                               | Required limit / SLO                                 |
| --------------------------------------- | ---------------------------------------------------- |
| Active executor connections per gateway | Tested hard ceiling + drain rate                     |
| API transactions                        | Sustained + burst throughput                         |
| Operation/command claim latency         | p95/p99 by priority                                  |
| Queue table size & churn                | Retention + bloat + autovacuum budget                |
| Database connections                    | Per-workload reserved budgets                        |
| Per-organization concurrency            | Hard quota + weighted fairness                       |
| Event backlog                           | Max bytes/age + recovery rate                        |
| Reconciliation delay                    | Max time to discover a leaked/orphaned resource      |
| Durability                              | **Numeric RPO + RTO**, incl. a rehearsed PITR target |

These are _decisions to be made and load-tested before launch_, not values to
infer from production incidents.

**Degraded-mode matrix (DB failure).** When Postgres is unavailable or in
admission-shed, behavior is defined per operation, not left to chance:

| During DB outage / shed   | Behavior                                                                              |
| ------------------------- | ------------------------------------------------------------------------------------- |
| Running sessions          | Continue; executors keep running, events buffered                                     |
| Executor reconnect        | Accepted by gateways (in-memory) within liveness window; durable catch-up on recovery |
| New session launch        | **Shed/queued** (hard admission), not half-created                                    |
| Stop / terminate instance | **Allowed** (cost-reducing/safety path preserved)                                     |
| Read-only / status views  | Served from replica/last-known where safe                                             |
| Billing/projection writes | Deferred to outbox; reconciled on recovery                                            |

**"Stop/terminate stays available" → an independent safety-action store, not a
custom WAL (Finding from review).** A _newly requested_ termination during a
DB outage cannot follow the normal persist-before-external-effect rule. We do
**not** answer this with a peer-replicated gateway WAL (that is a second
consensus + recovery subsystem). Instead a brand-new stop/terminate during a
Postgres outage goes through a narrow `SafetyActionStore` backed by a
**strongly-consistent object/KV store with conditional creation** (the same
object tier; MinIO with replicated quorum for the local/on-prem harness) — an
_emergency ledger_, not a broker:

```rust
trait SafetyActionStore {
    async fn create_if_absent(&self, action_id: ActionId, req: SafetyActionRequest)
        -> Result<CreateResult, SafetyStoreError>;
    async fn append_result(&self, action_id: ActionId, res: SafetyActionResult)
        -> Result<(), SafetyStoreError>;
    async fn list_unreconciled(&self, cursor: Option<String>)
        -> Result<Page<SafetyActionRecord>, SafetyStoreError>;
}
```

The action ledger above is only half the emergency path; the **safety resource
descriptor** it reads (item 2 below) needs its own write/update/invalidation
contract, because a stale or forged descriptor would let a degraded stop hit the
wrong resource. That contract is the `SafetyDescriptorStore`, kept **atomic with
the lease/`resource_generation` change** that produced the descriptor:

```rust
trait SafetyDescriptorStore {
    // Keyed by `ExecutorKey` = `(cell_id, executor_id, org_id)`, the key of
    // `executor_gateways`: an executor id alone does not name one executor.
    // Conditional put fenced on the descriptor generation. Driven from the
    // `descriptor_pending` outbox intent that the lease's `resource_generation`
    // change wrote in the same Postgres transaction (see "Atomic with the lease"
    // below); the generation CAS makes it idempotent so the store can never point
    // at a generation the lease layer never had.
    async fn put_if_generation(&self, key: &ExecutorKey, expected: Generation,
        desc: SignedSafetyDescriptor) -> Result<Generation, SafetyStoreError>;
    async fn get(&self, key: &ExecutorKey)
        -> Result<Option<SignedSafetyDescriptor>, SafetyStoreError>;
    // Invalidate at teardown (terminal generation) so a delayed stop cannot
    // target a replacement resource that reused the executor id.
    async fn invalidate(&self, key: &ExecutorKey, at: Generation)
        -> Result<(), SafetyStoreError>;
    // Reconcile descriptors back into Postgres on primary recovery.
    async fn import_on_recovery(&self, cursor: Option<String>)
        -> Result<Page<SafetyDescriptorRecord>, SafetyStoreError>;
}
```

Contract:

- **Conditional-put + generation CAS.** A descriptor is created/updated only via
  `put_if_generation` against the expected `resource_generation`; a mismatch
  aborts, so two racing writers cannot both install a descriptor.
- **Signing + rotation.** Each descriptor is signed with the current safety
  signing key; the verifier accepts a bounded key ring so a mid-rotation
  descriptor still validates, and rotation never invalidates a live resource's
  descriptor.
- **Atomic with the lease — via an outbox, not a cross-store 2PC.** The descriptor
  store is a **separate** strongly-consistent store, so a single Postgres
  transaction cannot literally span it; "commit together or not at all" is realized
  as a durable outbox/state machine rather than an unbacked assertion. The
  lease/`resource_generation` transition writes, **in the same Postgres
  transaction**, a `descriptor_pending` intent row (carrying the target
  `resource_generation` and the descriptor payload/hash), so the intent is durable
  atomically with the lease. A relay then performs the `put_if_generation` into the
  descriptor store and advances `descriptor_pending → committed`; the resource is
  only allowed to transition to `running` / be targeted by a stop once its
  descriptor is `committed`. An identity change of a lease that already runs
  (an in-place rebuild or restore, a disk swap, an executor-id reissue) makes
  its provider mutation only after the new generation's descriptor is
  `committed`, so the store never holds a descriptor older than the substrate
  it names: until the commit the old resource is the one the old descriptor
  points at. A degraded stop whose descriptor carries a `descriptor_pending`
  successor it cannot resolve (Postgres is down) makes no provider call.
  Because the store write is a generation CAS it is
  idempotent, so a relay crash between the two steps is resolved by
  reconciliation re-driving the pending row — Postgres is the single transactional
  authority for the intent, and the descriptor store can never end up pointing at a
  generation the lease layer never had.
- **Invalidation on teardown.** `invalidate` removes the descriptor at the
  terminal generation, closing the reused-executor-id window (the safety
  controller already rejects an action whose expected `resource_generation`
  doesn't match, below).
- **Import on recovery.** On Postgres recovery, descriptors are imported/
  reconciled the same way `SafetyActionStore` results are.

A new emergency stop/terminate proceeds **only when all four hold**, else only
already-persisted stop/terminate workflows continue (no provider mutation
without a durable record):

1. a valid server-signed **`CostControlCapability`** (≤5-min TTL; carries
   `user_id`/`org_id`/perms/`session_id`/JTI; grants **only**
   `executor.stop`/`executor.terminate` — never start/resize/restore/provision/
   billing; rotated on acting-org change). Normally minted _after_ the live
   membership + named-permission check. **During a primary-DB outage the check
   itself must degrade, or the emergency stop it gates becomes unreachable exactly
   when it is most needed** (the ≤5-min TTL means a pre-outage capability has
   usually expired by the time a runaway session is noticed). So under a confirmed
   primary outage the mint falls back to (a) a **stale read from a Postgres
   read-replica** for the membership/permission join, or, if no replica is
   reachable, (b) **cryptographically verifiable claims in the user's OIDC/session
   JWT** (membership + `executor.stop`/`terminate` permission asserted in the
   signed token) with **no live DB join**. The degraded mint is additionally
   bounded so it cannot become a standing revocation hole: (i) a **hard maximum
   capability age** independent of the ≤5-min TTL — a `degraded_mint` is refused
   once the outage exceeds `max_degraded_mint_window` (a hosted-policy value), so
   an indefinitely-partitioned replica cannot keep minting; (ii) every degraded
   capability **binds the `access_epoch`** (the membership/permission
   revocation epoch of the [Executor-Enrollment.md §3.4.1](Executor-Enrollment.md)
   route-RBAC decision log, which owns its scope): the mint stamps the highest
   `access_epoch` it can prove (from the replica read or the signed JWT claim),
   and on recovery reconciliation flags every `degraded_mint` whose
   `access_epoch` is below the current epoch for audit. The epoch does not stop
   a revoked user during the outage, since the controller cannot read the
   current epoch then; what bounds a revoked user's stop is
   `max_degraded_mint_window`, the signed token's lifetime and (iii); (iii) it is
   **tenant-policy-gated** — an org may forbid JWT-only degraded minting entirely
   (fail-closed), trading the ≤5-min stop availability for stricter revocation.
   Because the capability grants only
   cost-reducing stop/terminate — never anything that creates cost or moves
   billing — this bounded, audited relaxation is safe; it is recorded as a
   `degraded_mint` (with its `access_epoch`) for reconciliation on recovery;
2. a current **safety resource descriptor** in the store (encrypted+signed
   projection carrying `resource_generation` + encrypted provider URI);
3. a successful **conditional write** to the `SafetyActionStore`;
4. a provider operation that is **idempotent or reconcilable** (the
   `action_id` is the provider idempotency key).

The safety controller rejects an action whose expected `resource_generation`
doesn't match the descriptor (so a delayed stop can't hit a replacement
resource that reused the executor id) or whose capability's `org_id` is not
the descriptor's (so a stop authorized in one organization can't load another
organization's descriptor), and **only the safety controller holds
provider credentials** (not gateways or browser-facing replicas). Flow:
verify capability → load descriptor → conditional `request/{action_id}.json`
→ `202` → provider call keyed by `action_id` → append `result/...` → import
into the operations ledger on Postgres recovery. The accepted trade-off is a
deliberate **≤5-min revocation lag** during an outage, for cost-reducing
actions only — stated explicitly. This emergency path covers _Postgres_
unavailability while the safety store + provider APIs are reachable; it is
not an availability promise during a full cell/regional outage. (Hosted SLOs
for this path live in the platform spec.)

**"Events buffered" must be bounded AND reuse the existing protocol (Finding
from review).** "Keep running and buffer" without a limit turns a DB incident
into fleet-wide disk exhaustion. Rather than invent a new event-recovery
mechanism, the hosted path **reuses the hot-upgrade session-runner protocol**
([Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)): stable session runners,
**sequenced frames**, and **explicit durable acknowledgements**. The spec
fixes these decisions:

- **Authoritative spool location:** the executor (session-runner) disk,
  bounded — not gateway memory and not implicitly object storage.
- **Acknowledgement point:** a producer frame is acked only once durably
  spooled at the runner; **losing a gateway never loses an acked event**
  (the gateway is a relay, not the durability point).
- **Cursor + dedupe:** each stream's sequence number is the cursor of the
  executor→gateway hop, and redelivery dedupes on the frame's tuple (below).
  The runner's per-session `frame_seq`
  ([Daemon-Hot-Upgrades.md § Frame Sequencing](Daemon-Hot-Upgrades.md)) is the
  cursor of the runner→daemon hop only; it never acknowledges a gateway hop.
- **Bounds:** max bytes + age **per session and per tenant**; on disk
  pressure, **stop new work before dropping recordings**; what is dropped
  first (if anything) is explicit.
- **Confidentiality + lifecycle:** spool files encrypted, key rotation,
  retention after recovery, secure deletion.
- **Differentiated streams:** PTY data, structured events, and AHR recordings
  have distinct durability/retention rules (not one blob policy).
- **Backpressure** propagates gateway→executor when the spool fills.

Concretely: every frame carries `(session_id, stream_id, producer_epoch,
sequence_number)` — `producer_epoch` bumps when a session runner is recreated,
`sequence_number` is strictly increasing within `(session_id, stream_id,
producer_epoch)`, and the append store is unique on the full tuple. Gateways
return a **cumulative ack through N per `(session_id, stream_id,
producer_epoch)`**; the executor deletes a stream's local segments only past
that stream's ack and **resumes each stream from its last acked tuple** on
reconnect (duplicate retransmission is expected and
deduped). A gateway may buffer for batching but **acknowledges only after the
append store / object-segment manifest is durable** — gateway memory is never
the sole durable copy of an acked event. On a full spool the drop policy is by
**data class**: audit / command-outcome / lifecycle events are _never_
dropped; required AHR/PTY recording _pauses or safely stops the session_
rather than dropping; best-effort metrics aggregate-or-drop with counters;
reconstructable UI projections are dropped and rebuilt.

**Hosted event-spool profile (default numeric envelope).** The bounds above are
concrete, not left to the platform spec to invent. The default hosted profile,
per stream class:

| Stream class                        | Per-session cap | Per-tenant cap | Max age | On cap                                           |
| ----------------------------------- | --------------- | -------------- | ------- | ------------------------------------------------ |
| audit / command-outcome / lifecycle | 64 MiB          | 4 GiB          | 14 d    | **never dropped**; blocks lower classes first    |
| structured events                   | 256 MiB         | 8 GiB          | 72 h    | backpressure, then pause session                 |
| AHR / PTY recording (required)      | 2 GiB           | 64 GiB         | 24 h    | pause or safely stop session (never silent drop) |
| best-effort metrics                 | 32 MiB          | 1 GiB          | 6 h     | aggregate-or-drop with a counter                 |
| reconstructable UI projections      | 32 MiB          | 512 MiB        | 1 h     | drop + rebuild                                   |

- **Fill marks.** 70 % / 85 % / 95 % of the per-tenant cap are the
  high / critical / hard marks: high propagates backpressure gateway→executor,
  critical stops admitting new work, hard triggers the class-ordered drop policy
  (recordings pause before any never-drop class is touched).
- **Key source.** Each spool segment is encrypted with a per-session
  data-encryption key wrapped by the executor's enrollment identity / KMS,
  rotated per session and on runner recreation (the `producer_epoch` bump).
- **Secure deletion.** Segments are `fsync`+unlinked and their keys destroyed
  once past the cumulative ack cursor or at session teardown; no plaintext
  segment or key survives teardown.
- **Backpressure.** Propagates gateway→executor at the high mark, per stream
  class, so a slow durable sink throttles the producer rather than overrunning
  the bound.

The platform spec MAY tighten these for a specific hosted tier, but never below
the never-drop guarantee for the audit/command-outcome/lifecycle class. Gates:
fill each class to its cap and assert the class-ordered drop policy; prove
audit/command-outcome frames are never dropped; prove backpressure reaches the
executor at the high mark; prove keys are destroyed on teardown (no surviving
plaintext segment).

### Scaling evolution: a cell-based topology (target)

The single-cell design above — N replicas on one HA Postgres — is the right
first production trade-off, but it should not be scaled indefinitely by
growing one global database. The intended evolution is a **cell-based
topology**, where the whole control plane above is one **cell** and an org
is assigned a **home cell**:

```text
Global edge
  ├─ identity discovery / org→cell directory
  ├─ marketing + static assets
  └─ routes an org to its home cell
Cell A: N replicas · HA Postgres (primary+standbys) · gateways ·
        object storage · operations/command workers · regional reconciliation
Cell B: same structure
```

Inside each cell everything in this document holds unchanged: splittable
single-writer shards, executor gateways, durable commands + operations,
instance leases + reconciliation, forced RLS (per table in the
[tenant isolation registry](Hosted-Tenant-Isolation.md#registry)),
partitioned append data, delegated
substrate autoscaling. Across cells, billing/analytics/fleet
capacity aggregate **asynchronously**, and we prefer **warm-region DR** over
simultaneous cross-region writes for the same org. The progression is:

1. one cell, one partition per org;
2. split hot orgs into workspace/hash partitions (the shard model already
   supports this);
3. add a cell on an **explicit operational trigger**, not an arbitrary
   tenant/terabyte threshold — DB saturation, regional latency, regulatory
   placement, restore time exceeding RTO, or an unacceptable blast radius.
   The trigger is a measured signal, so the cell boundary is a planned
   capacity step, not "distant future";
4. move an org between cells through the **already-planned durable migration
   machinery** (the hosted→on-prem export/import path generalizes to
   cell-to-cell), recording a **versioned org-move** in the directory.

The **org→cell directory** is then real infrastructure with its own
requirements: its own HA strategy, heavily **cached reads**, **safe behavior
when unavailable** (serve last-known routing, fail closed only for moves),
and **versioned org-move records**. It holds **routing + identity-discovery
metadata only** — never tenant execution state — so a directory incident can
misroute at worst, never corrupt session/lease/billing data. Routing metadata
is still keyed by org: it reveals which orgs exist, where they live and which
moves are in flight. So the cell-local `org_cell_routes`,
`org_cell_route_cache` and `org_cell_route_history` take the forced tenant
floor with no serving authority
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#the-orgcell-directory-tables)).
The edge directory must resolve an org before any org context exists, so the
proposal is that it is served by its own principal under a declared non-org
scope, not by per-org RLS. This needs owner confirmation; see
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#the-orgcell-directory-tables).

**Cell moves need a write-fencing protocol, not just a record (Finding from
review).** "Versioned org-move records" alone do not prevent a stale write to
the old cell. A move carries a request-visible **home-cell generation
(routing epoch)** for the org, and the protocol guarantees there is **never a
dual-write interval**:

- the **source cell rejects writes after cutover** (its generation is now stale);
- the **target rejects any request carrying an older routing generation**;
- **edge/cached routing cannot admit a stale-generation write** to the
  previous cell;
- **commands and background jobs carry the same move generation**, so
  in-flight work fenced at cutover is rejected exactly like a stale-epoch op.

This is the cell-level analogue of the per-shard epoch fencing: the routing
generation is to cells what `shard_epoch` is to shards. The directory row:

```sql
CREATE TABLE org_cell_routes (
  org_id UUID PRIMARY KEY,
  home_cell_id TEXT NOT NULL,
  routing_epoch BIGINT NOT NULL,
  state TEXT NOT NULL CHECK (state IN
    ('active','preparing','source_fenced','cutover','retiring')),
  move_id UUID, source_cell_id TEXT, target_cell_id TEXT,
  updated_at TIMESTAMPTZ NOT NULL
);
```

Every internally-routed request/operation/command carries `{org_id,
home_cell_id, routing_epoch, route_issued_at, request_id}` in a **short-lived
edge-signed routing envelope** — never accepted from browser headers. **v1
does cold moves only**: directory `preparing@e` → target imports a snapshot
read-only → source drains + installs a write fence for `e` → transfer final
deltas/leases/recordings/commands → directory CAS `(source,e)→(target,e+1)` →
target enables writes for `e+1` → source permanently rejects writes with epoch
≤ `e` → reconcile/retire source resources. A request hitting the source with a
stale epoch gets an internal `route_stale` (the edge refreshes the directory
and retries internally only if idempotent — no client-visible `307`). Live
session re-home stays deferred until the cold path + fences are proven.

The cell topology itself is deferred work, not a first-launch requirement —
but the canonical `(cell_id, shard_id)` identity, the shard key, routing,
and migration design above are chosen so the move into cells needs no
API-contract change (and `cell_id` already rides on every fencing tuple).

### Multi-tenant executors: isolation is a deployment choice (Finding from review)

Letting one executor serve multiple teams solves _connection routing_ (via
gateways + the command queue); it does **not** by itself isolate one
tenant's code and secrets from another tenant that runs on the same
executor host. That isolation is a real boundary, and Agent Harbor's stance
is deliberate: **the software does not force one policy — it gives the
operator the freedom to choose, and it makes the risks explicit.**

- **Default conservatively.** The shipped default for _mutually-untrusted_
  tenants sharing physical capacity is a **strong per-session boundary**
  (a fresh VM / microVM per session), with no writable caches, home
  directories, agent configuration, process/IPC namespaces, or credential
  files persisting across tenants, and per-session credentials delivered
  after placement and destroyed at teardown.
- **But allow the operator to relax it.** An operator who knows their
  executors only ever run trusted, same-org work may legitimately share a
  bare executor OS across teams for efficiency. AH supports that — it does
  not refuse to run — but it **clearly warns** that sharing a bare executor
  across mutually-untrusted tenants exposes caches, home dirs, leftover
  credentials, process/IPC namespaces, local disk/snapshots, and network
  egress to co-tenants.
- **What we always label.** Local disks/snapshots are tenant-labelled and
  encrypted; egress policy is configurable per session. These are on by
  default and documented, so an operator opting into a weaker posture does so
  knowingly.

A managed/hosted deployment may choose a **stronger, non-negotiable** default
(e.g. per-session microVM for untrusted tenants, dedicated pools for
regulated customers); that is a product decision of the deployment, layered
on top of — not baked into — the open software.

The same split governs the **executor's own identity** (owner decision,
2026-10-26; [Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)).
On a `managed_executor_host` the platform machine identity stays on the host
and every session runs in a `session_instance` of its own, so root inside a
session reaches nothing but that session. Personal, BYO and operator hosts are
not changed: no guest VM is forced on them and placement does not avoid them,
because the local sandbox, which needs no image and no setup, stays the
default. Their exposure (a session account that can become root can read the
SVID key) is reported, not refused: every executor's `Hello` carries the
session-root label, which the executor listing and `ah health` show (Batch
K2a).

How a managed host keeps that promise was decided by the owner on
2026-10-28 (Executor-Enrollment.md §3.1.1, "The phased plan", K2): a
QEMU/KVM guest per session counts as the microVM boundary, so a managed Linux
host needs `/dev/kvm` (D1); the host reaches each guest over SSH with a key
minted for that guest alone, copies the session's credentials in and reads
results from stdout, and the guest has no route back to the host daemon
(D2); the session's workspace lives in its guest and every session-scoped
executor call is forwarded there (D3); only a platform-minted managed-class
issuance makes a host a managed one, whose `Hello` placement trusts and to
which the managed placement rule applies (D4); a `session_instance` lease
ends at a hard deadline, 24 hours after its start by default (D5); and a
Windows managed host takes hosted work only while bound to a single
principal, otherwise `409` (D6). Batch K2a delivered the prerequisites
(session-scoped tokens on every per-session VM path, the lease reserved
before its token, the label), and Batch K2b the managed-class claim, the
placement and Windows rules and the lease deadline
([Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains),
"Managed executors"); K2c (the guest-session runtime and forwarding) and K2d
(the platform `ProvisioningBackend` and guest images) are pending. Revocation reaches every kind's live
connection at once. Control-plane RLS
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md)) protects the
_database_; it does not protect tenant A from tenant B's code on
a shared executor, which is why this is a placement decision, not an RLS one.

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
   The worker claims each op for 300 s (DB time, `claim_deadline`) and
   renews the claim every third of that while it runs the op
   (`OperationsStore::renew_claim`, amended 2026-11-22). A create can run
   for minutes: an AWS session on the plain base image waits for the
   instance and provisions it over SSH ([Cloud-VM-Adapters.md
   CVA-AREQ3](Cloud-VM-Adapters.md#running-a-session-on-a-plain-base-instance-cva-areq3)).
   A live worker's op is therefore never reclaimed and re-run by a peer,
   and a dead worker's renewal stops and its claim expires as before.
   The worker runs each create on a task of its own (amended 2026-11-22),
   so a long create never holds up the operations queued behind it, of
   its own organization or another (§4, "Weighted fair dispatch across
   orgs"). The drain pass claims the op, checks its shard epoch and its
   lease, and hands the provider call, the claim renewal and the op's
   final writes to the task. Deletes still run in the pass. One worker
   runs at most **4** creates at once (`MAX_CONCURRENT_CREATES`). While
   4 run, the pass claims only operations that are not creates
   (`OperationsStore::claim_next_except_creates`), so a queued create
   waits in the queue, unclaimed, for this worker or a peer, and the
   deletes behind it still run. The bound does not widen the
   `OperationsWorker` connection budget (§4, "Per-workload connection
   budgets"). A create task holds no database connection while the
   provider call runs. It takes an `OperationsWorker` permit from the
   same share as the drain pass for each claim renewal and for its final
   writes. The drain pass holds a permit of that share for its whole
   length, so a renewal that has waited half the renewal interval for one
   draws on the emergency reserve instead, the slots the connection
   budget holds back for the safety and control path
   (`ConnectionBudget::try_acquire_emergency`): a renewal kept waiting
   past the claim's TTL would let a peer run the create again while this
   worker still runs it. What the bound limits is the provider work one
   replica runs in parallel: provider calls, and for an AWS session on the
   plain base image an SSH session that copies the static `ah` and runs
   the provisioning. Four such tasks renew a claim about every 25 s between
   them. That fits the default share, one connection of a 10-connection
   pool, with wide margin, and leaves the share mostly free for the
   drain pass.
3. `wait_for_enrollment` (already in `ah-cloud-vm`); on success set
   `state=running`, link `executor_id`.
4. Run the agent over the enrolled channel — dispatched to the executor's
   **gateway** via a `commands` row (§4), carrying the canonical tuple
   `{cell_id, shard_id, shard_epoch, operation_id}`; on completion set
   `desired=terminated`.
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
  heartbeating within a grace window**. That window is **not an independent
  number**: it derives from the **one canonical executor-liveness policy**
  shared with executor presence (the `reattach_window` in
  [Executor-Enrollment.md](Executor-Enrollment.md) §, default 120s). The
  reconciler's `salvage_window` **must be ≥ `reattach_window`** so the
  resource reaper can never destroy an executor that the presence subsystem
  still considers reattachable. (Earlier drafts gave a 90s example here while
  presence used 120s — a real hazard; both now reference the same policy.)
  Within the window the new owner (which has claimed the shard and bumped its
  `epoch`) **re-adopts** the executor connection and the lease; past it, the
  executor is presumed dead and the lease is reaped.
- A coordinated upgrade publishes the new version in `server_nodes` and
  extends the salvage window for the drain interval so in-flight agent
  sessions ride through the restart untouched.

Thus crash and upgrade differ only in the salvage-window setting, not in
mechanism.

**Implementation (M6).** The `salvage_window` is a real config knob
(`AH_SALVAGE_WINDOW_SECS`, defaulting to the canonical `reattach_window`)
threaded through `spawn_reconciler` into the M3 `ReconcileConfig`, clamped
`>= reattach_window`. It is actually honored on the production liveness path:
`SessionLiveness::is_live` takes the effective window, and the production
`PresenceLiveness` salvages an executor that re-heartbeated within that window
even if the presence FSM already ticked it to `Reaped` on the shorter
`reattach_window`. The coordinated-upgrade extension is published on the **real
Daemon-Hot-Upgrades drain path** (the daemon's `--upgrade-from` block, before it
SIGTERMs the predecessor): `publish_upgrade_salvage_extension` registers the
successor version via the M4 `ServerNodeStore` and extends the window for the
drain interval via a **durable** `salvage_window_extensions` row (DB-time
deadline). Being durable, the extension survives the bounce, so the successor's
reconciler startup pass reads it (`effective_salvage_window` =
`max(configured, active-extension)`) before admitting new launches. Re-adoption
is the M3 startup pass (adopt-by-tag) composed with the M5 fleet-QUIC executor
reconnect. See
[Durable-Execution-State-and-HA.milestones.org](../milestones/Durable-Execution-State-and-HA.milestones.org)
M6 and [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md) Phase 4b.

**Non-cooperative crash and the agent-level fence.** When a replica crashes
_without_ publishing a successor or extending the window, the same path runs at
the **default** salvage window: the shard `lease_deadline` expires in DB time, a
peer claims + bumps the epoch and reconciles, and the revived crashed server is
fenced by executor-side epoch validation. This server-level story does **not** by
itself prevent split-brain _among the agents_ a crashed (or merely unreachable)
server was running: restarting or resuming an agent — and recreating its VM —
must fence the prior instance (bump a per-session execution epoch), STONITH its
substrate before spawning a replacement, and resume from a fenced snapshot. That
actor-level model is specified in
[Task-Resource-Management.md](Task-Resource-Management.md) §8 (split-brain-safe
restart) and §9 (the non-cooperative handoff), which build on the fencing and
salvage machinery here.

## 7. Autoscaling decision

**AH does not build a custom node/VM autoscaler.** Rationale:

- **VPS / cloud-VM-per-session.** The on-demand launcher _is_ the scaler:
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
  queue — AH knows tasks fire at time _T_ and can warm capacity before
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

Accordingly, the [Multi-Tenant-Access-Point](../milestones/Multi-Tenant-Access-Point.plan.org)
plan's CPU-threshold `ah-autoscaler` (a stub: NixOS module pointing at a
non-existent binary) is **retired** in favor of (a) standard substrate
autoscalers for node count and (b) an AH **session-placement / warm-pool
policy** inside the server scheduler. The warm-pool/predictive part is
later work; durable leases + active-active HA come first.

## 8. What is in this (open-source) repository

This repository is the **AGPL-3.0 standard server / CLI / dashboard**. It
holds every part of this document's design that a self-hosted deployment
can run, including the multi-replica pieces. Corrected 2026-12-01: the
text this section replaced said the clustering coordinator was not in this
repository; it has been since M4, M5 and M11 landed.

- durable instance leases (M1), the cloud-VM session launcher (M2), the
  reconciler/reaper (M3), and the hot-upgrade salvage window (M6);
- the outbox worker, `shards` and `server_nodes` with database-time leases
  and the executor epoch fence (M4), the executor gateways and the durable
  command queue (M5), admission control and read routing (M8), the org→cell
  directory (M9), and the session isolation defaults (M10);
- the clustering coordinator (M11): `PostgresShardCoordinator`,
  `DbClaimedShardExecutor` and `ShardActor` in
  [`crates/ah-local-db/src/shard_coordinator.rs`](../crates/ah-local-db/src/shard_coordinator.rs);
- the team/workspace data model and single-server multi-team operation.

The store layer runs on SQLite and on PostgreSQL; a single-owner server
selects PostgreSQL with `AH_HUB_POSTGRES_URL`
([`crates/ah-cli/src/daemon/hub_database.rs`](../crates/ah-cli/src/daemon/hub_database.rs)).

**What is not wired yet.** The M11 coordinator is exercised by
`crates/ah-local-db/tests/durable_execution_m11.rs` and has no runtime
caller: the server still runs as the only owner of every shard. There is
no `ShardCoordinator` trait or `SingleNodeCoordinator` type; choosing the
mode explicitly is M14. Several server paths also assume a single process
(startup reconciliation of every running session, the in-memory executor
router and presence registry, in-process live event fan-out, and state in
local files). Running two replicas of one server on one database is planned
in [2026-12-01-Hub-HA-On-PostgreSQL.milestones.org](../milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org) (§ 10).

The managed-service layer (admin API, billing, portal, hosted migrations
and their row-level-security tests) is in the private `platform` repository.
Contributions to the core are accepted under the project CLA.

<a id="9-how-the-gates-run-local-multi-node-cell-harness"></a>

## 9. How the gates run — local multi-node cell harness

The fault-injection and cross-tenant gates are not thought experiments; they
run against a **real local deployment of a cell on a network of Incus
containers** on one Linux host (the same NixOS-in-Incus approach as
[SC15-NixOS-Incus-E2E.md](SC15-NixOS-Incus-E2E.md), scaled to the HA topology).
The harness brings up, as separate Incus nodes on a private bridge:

- an **HA Postgres** pair (primary + standby) behind PgBouncer;
- **N stateless API/auth replicas** + **executor-gateway** replicas;
- **operations / command / reconciler** workers;
- **executors** running real agent sessions (VM/microVM or devcontainer);
- **cloud-substrate mocks** (`tests/mock-cloud/`: Moto + wiremock) so
  provider create/delete/list/idempotency-token behavior is exercised without
  a real cloud bill.

**PostgreSQL is the normative hosted test backend.** The SQLite dialect is
for local single-node mode only — it cannot validate forced RLS, DB roles,
partitions, PostgreSQL transaction/`SKIP LOCKED` semantics, or failover, so
every HA/security gate above runs against PostgreSQL, not SQLite.

Faults are injected deterministically against this topology, which is what
makes each gate a _demonstrated_ property rather than a claim:

- **process death** — `kill -9` a shard worker / gateway before and after a
  provider create;
- **network partition** — `nftables`/`iptables` rules isolate a node from
  Postgres or from a peer;
- **DB failover + PITR** — promote the standby mid-flight; restore to an
  earlier point while mocked cloud resources still "run";
- **clock skew** — step a node's clock to prove DB-time leasing;
- **saturation** — drive the connection budget to prove admission sheds
  before exhaustion;
- **rolling upgrade** — run old + new schema replicas concurrently.

The same Incus topology, brought up in **hosted mode**, is the substrate for
the **adversarial-agent penetration tests**: agents are tasked from the
security-review specs to find and _confirm_ cross-tenant, RLS, admin-plane,
billing, and executor-isolation vulnerabilities with reproductions (the
commercial side of this is planned in the platform repo). The cross-tenant
attack matrix (`cross_tenant_attack_matrix`) and the per-gate `nixos_test_*`
cases in the milestones all execute here.

<a id="10-hub-high-availability-on-postgresql"></a>

<!-- cspell:words Patroni Cybertec's fscrypt gocryptfs -->

## 10. Hub high availability on PostgreSQL

A hub (the server in single-owner mode) can run as two active-active
replicas on one PostgreSQL database, with a streaming standby. It reuses
this document's design: durable leases, the outbox, database-claimed shards
and fenced external effects. The plan, with the gap analysis against M1-M11,
is
[2026-12-01-Hub-HA-On-PostgreSQL.milestones.org](../milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org).
How a particular deployment places these pieces on hosts (hosts, names,
when its cutover is scheduled, backups) belongs to that deployment, not to
this spec; the hub's own cutover window (FHA-AREQ5, "The cutover window") is
product behaviour and is specified here.

The requirements below were proposed and approved by the operator on
2026-12-01. Their ids (`FHA-AREQ<n>`) are kept from the first draft, which
numbered them; FHA-AREQ10, FHA-AREQ11, FHA-AREQ13 and FHA-AREQ14 are not
product requirements: 10 and 11 were deployment choices, 13 was withdrawn,
and 14's general rule is part of FHA-AREQ6.

### FHA-AREQ1: Two active-active hub replicas on one PostgreSQL database `[status:approved]` (operator, 2026-12-01)

Two replicas of `ah server` in single-owner mode share one PostgreSQL
database. Each serves every route, and either one alone carries the full
load at HPA-AREQ2's targets.
Rationale: one hub process is a single point of failure for every session,
daemon and LLM proxy that depends on it.
Observation: the two-replica tests of the plan's milestones FHA-M8 to FHA-M10
and FHA-M13 pass, with one replica killed at random under the hot-path
harness load.

### FHA-AREQ2: A primary with a streaming standby `[status:approved]` (operator, 2026-12-01)

The hub supports a PostgreSQL primary with a streaming-replication standby
on a separate host. Replication is synchronous while the standby is
connected and asynchronous while it is not. Failover is automatic, through a
quorum-based manager (Patroni with etcd is the supported reference). No
transaction the hub saw committed is lost in a failover. The hub reaches
the current primary through a local router that follows the manager's
health check (sqlx does not accept libpq multi-host URLs).
Rationale: two hub replicas on one database instance only move the single
point of failure.
Observation: the NixOS VM test that kills the primary under load promotes
the standby within 30 s, and every write committed before the kill is
present after it.

### FHA-AREQ3: The hub holds no state outside its database `[status:approved]` (operator, 2026-12-01)

This is MRP9's invariant. In-memory structures (topics, the roster, the inbox
set, the account-limits view) are caches that rebuild from rows plus the
database's change channel. Every local file the server keeps today in
PostgreSQL mode becomes a table, or a shared secret that the deployment
delivers to every replica. Planning and admission state (the planner owner,
the limit book, admission, claim ids, reservations) are rows.
Rationale: a replica that can be killed and replaced must hold nothing the
other replica cannot read.
Observation: the server runs the e2e suite with its state directory
read-only, and MRP9's restart-from-database test passes on PostgreSQL.

### FHA-AREQ4: A hub upgrade is a rolling restart `[status:approved]` (operator, 2026-12-01)

Each replica is drained, upgraded and restarted in turn. Schema migrations
are expand/contract, so versions N and N+1 run on one schema. The upgrade
fails no client request and drops no live event.
Rationale: upgrades are the most frequent outage of a single hub.
Observation: the previous release passes the e2e smoke suite against the
new schema, and the two-replica drain test fails no request and leaves no
stream with a gap.

A replica is never upgraded by
[in-place hand-over](Daemon-Hot-Upgrades.md#in-place-hand-over-macos).
With peers, the other replica keeps the hub available while one restarts,
so a hand-over adds nothing. It would also defer this build's migrations
past the start-up reconciliation, whose scope is this replica's sessions.
The new build started by an in-place exec in `db-claimed` mode stops
before its first database write, migration, lease or ownership claim,
with an error that names the rolling restart. The hand-over fails, and the
previous build keeps serving. Single-node and single-owner hubs are
unaffected (approved by the operator on 2026-12-09, relayed by
agent-upgrades).

### FHA-AREQ5: A verified copy from SQLite to PostgreSQL with a bounded cutover `[status:approved]` (operator, 2026-12-01)

`ah server db migrate` copies a hub's SQLite database (SQLCipher included)
into PostgreSQL. It verifies each table by count and content hash, copies a
delta since a watermark, and runs in reverse for a rollback. A cutover is
one planned stop whose length the tool measures in a rehearsal on a copy
first. The deployment sets the bound; the tool reports the measured time
and the per-table verification.
Rationale: an existing hub's history must move without loss, and the stop
must be predictable.
Observation: a fixture with every table populated round-trips SQLite →
PostgreSQL → SQLite with equal hashes, and a table without a delta rule
makes the tool refuse.

#### The cutover window `[status:approved]` (FHA-M5, hub-ha-history; approved by the operator (relayed by agent-upgrades), 2026-12-11)

While a cutover copies a hub's state, a device's upload can reach the new
hub before the session's state has arrived there: its row, its origin, or
its placement on an executor. The hub would answer that with its ordinary
`403` or `404`, which a device must take as final (`403`) or as a lost
session (`404`). So the hub can be told it is in a **cutover window**, and
while it is, it answers those few refusals as a retryable `503` instead.

- **State.** One row in the hub's PostgreSQL database (`hub_cutover_window`):
  `opened_at`, `ends_at` (required, so a window nobody closes ends by
  itself) and `opened_by` (the admin who opened it). No row, or `ends_at`
  past, means no window. Each replica keeps the window in memory and
  refreshes it from the row at most every 5 seconds, so all replicas see a
  window opened or closed within 5 seconds, without a restart. A request
  reads that in-memory value, and only where the hub is about to answer one
  of the three refusals below: no request queries the database for it, and
  a request that is not refused never looks at it, since appends are the
  hub's hottest route.
- **Command.** `ah server cutover open --until <TIME|DURATION>`,
  `ah server cutover close` and `ah server cutover status`
  (`ah hub cutover …` once `ah hub` exists, [CLI/server.md](CLI/server.md)),
  over the hub's admin API with an owner's or admin's credential, as
  `ah server set-password --server` does: `PUT /api/v1/admin/cutover-window`
  `{"endsAt"}`, `DELETE` to close it, `GET` to read it. `--until` is
  required and is at most 24 hours ahead; opening a window while one is open
  moves its end. Each open and close is audited. The copy and cutover tool
  (`ah server db migrate`) writes the window into the new hub's database
  itself, before the new hub serves any device, so the row is there before
  the first upload arrives, with `ends_at` at its own estimate of the
  cutover (from the rehearsal's measured stop) plus a margin; it closes the
  window once its verification passes. A migrate that dies leaves the
  window to end at its `ends_at`.
- **What the window changes.** On a request that has already
  authenticated, and only on these three answers, the hub answers `503`
  `{"code": "hub_cutover"}` with `Retry-After` (the seconds left in the
  window, at most 60):
  - a recording upload's `403` "the session is not placed on the executor
    this token was issued to" (the placement has not arrived);
  - a direct session's upload `403` "this session's recording is uploaded
    only by the machine that registered it" (its origin has not arrived);
  - a `404` for a session the hub does not hold, on a recording append or
    finalize and on a direct session's registration-dependent routes.

  Nothing else changes: a `401`, and every other `403` (another
  organization, a revoked or wrongly scoped token), answer exactly as
  outside the window. Outside the window nothing changes at all. A device
  retries the `503` like any other `5xx`
  ([Auto-Daemonization.md § AHR streaming upstream](Auto-Daemonization.md#ahr-streaming-upstream),
  step 2), so the window's end bounds how long it waits; after the window
  the hub's real answer applies. Each such `503` is counted on `/metrics`
  as `ah_hub_cutover_refusals_total{route}` (`route` the matched route
  template, [Fleet-Observability.md](Fleet-Observability.md) § 5), and the
  access log line carries the code `hub_cutover`.

Rationale: only the hub knows a refusal is a cutover's, so it says so; a
device keeps treating a plain `403` as final, and an older hub build, which
never opens a window, still gives its plain `403`.
Observation: with a window open, an upload whose placement or origin is
missing, and one for an unknown session, are answered `503` `hub_cutover`
with `Retry-After`; a `401`, a wrong organization's `403` and a revoked
token's `403` are answered as without the window; with the window closed or
past its end, all of them are answered as before; a second replica sees a
window opened through the first within the cache's 5 seconds; each `503`
`hub_cutover` adds one to `ah_hub_cutover_refusals_total` for its route, and
the access log names the code; a request answered as without the window
reads no window state from the database; a window that ends while devices
are deferred on its `503` hands each of them, at its next retry, the hub's
real `403` or `404`.

### FHA-AREQ6: Encryption at rest: SQLCipher on single-host setups; unencrypted PostgreSQL on dedicated hosts is recommended for HA `[status:approved]` (operator, 2026-12-01)

- A single-host hub on SQLite keeps SQLCipher. Its threat, other software
  on the same machine reading the hub's data, is real where the hub shares
  a machine with the user's other software.
- In an HA setup the hub and the database run on dedicated hosts where no
  user runs other software. Database-level encryption is not needed there,
  and the unencrypted PostgreSQL is the recommended configuration: no
  application-level sealing, no TDE, no patched server, and PostgreSQL's
  own full-text search.
- Such a deployment still uses disk encryption under the data directory,
  the WAL and the backup staging, unlocked at boot from a key the host
  holds. Backups are encrypted by the backup tool with a separate key, and
  every connection uses TLS with `verify-full`.
- A deployment that cannot dedicate its database hosts uses the option in
  FHA-AREQ15.

Rationale: SQLCipher was chosen to keep other software on the same machine
from reading the data; dedicated database hosts remove that threat, and
encrypting at the database level would cost search and operations for no
gain there (operator, 2026-12-01).
Observation: `docs/PostgreSQL-Deployment.md` § "Encryption at rest" states
this, and the HA NixOS module's defaults match it.

### FHA-AREQ7: Losing one replica fails no client request `[status:approved]` (operator, 2026-12-01)

A replica crash, kill or power loss fails no client request. Clients retry
on the other replica, and every non-idempotent request carries an
idempotency key the server deduplicates in the database. Live streams
resume by sequence number with no gap and no duplicate. Events are
published to subscribers only after the append's own commit, and never wait
for the session index.
Rationale: "no outage" means no failed requests, not a short one.
Observation: the hot-path harness, which counts sequence-number gaps and
duplicates per stream, shows zero failed requests, gaps and duplicates
across a replica kill.

### FHA-AREQ8: Singleton jobs under database leases with fencing terms `[status:approved]` (operator, 2026-12-01)

The planner owner, the claim executor, inventory per cloud account,
pre-warm, history sync, the account-limits import and crash recovery each
run under a database lease with a fencing term (M11, M14, M17). Every
external effect they take carries the term.
Rationale: with two replicas every leaderless loop runs twice.
Observation: with two replicas, each singleton's effects carry one term at a
time, and killing the holder moves the job within one lease period.

### FHA-AREQ9: The LLM proxy runs as a pair with account-aware client failover `[status:approved]` (operator, 2026-12-01)

From the operator's LLM-HA request (2026-11-13):

- Clients hold an ordered list of proxy URLs with their CA pins. They fail
  over when the primary does not answer and fail back calmly. They never
  fall back to direct provider access.
- Every request names the session's bound account, so the fallback proxy
  adopts the sticky binding.
- Each proxy selects and switches accounts on its own while the hub is
  down.
- The proxy registration is cached on each device, so a launch does not
  need the hub.
- A proxy can run stateless: its state directory on tmpfs, its credentials
  and token answers loaded into RAM at start, no SQLite or WAL.

Rationale: the proxy is on every LLM request's path.
Observation: with the primary proxy killed, and again with the hub also
stopped, running sessions keep their bound accounts on the fallback, and no
LLM request fails after the client's retry.

### FHA-AREQ12: Continuous backups and point-in-time recovery `[status:approved]` (operator, 2026-12-01)

The hub's PostgreSQL database supports continuous off-host backups (base
backups plus the WAL archive) and point-in-time recovery. M20's restore
barrier keeps restored replicas from acting on stale leases.
Rationale: replication protects against a lost host, not against a bad
write.
Observation: the NixOS VM test restores a pgBackRest backup to a point in
time on a fresh node, and the restored replicas start behind the restore
barrier.

### FHA-AREQ15: Optional storage-level encryption for deployments that cannot dedicate their database hosts `[status:approved]` (operator, 2026-12-01)

An HA deployment can run Percona Server for PostgreSQL with `pg_tde`. This
is the SQLCipher analogue: pages are encrypted on disk, and the keyed
server reads plaintext. Every table uses `tde_heap`, and WAL encryption is
on. pgBackRest runs with Percona's archive wrappers and its own repository
encryption. Patroni streaming replication and PostgreSQL's full-text search
are unchanged. The option is a NixOS module switch with its own tests; it
is not the default.
Rationale: some deployments cannot keep other software off their database
hosts. Of the options surveyed on 2026-12-01, only `pg_tde` is open source
and works with Patroni, pgBackRest and PostgreSQL FTS. Cybertec's and EDB's
TDE need subscriptions, and fscrypt and gocryptfs do not keep plaintext
from software already running on the host.
Observation: the option's NixOS VM tests (failover, backup and restore, no
marker string in the data files or WAL, history-store conformance) pass.

## Cross-links

- [Task-Resource-Management.md](Task-Resource-Management.md) — the abstract,
  substrate-independent resource-lifecycle model (R1–R3, reaper, provider
  `recover()`, branch abandonment) that this spec is the cloud/HA instantiation
  of; the home for the local/FSKit/ZFS provider details.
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
- Plan: [Durable-Execution-State-and-HA.milestones.org](../milestones/Durable-Execution-State-and-HA.milestones.org).

## Implementation

- [`crates/ah-local-db`](../crates/ah-local-db): the durable stores on SQLite and PostgreSQL, transactions, and session state ledgers; the clustering coordinator in `src/shard_coordinator.rs`
- [`crates/ah-local-db/src/crash_recovery.rs`](../crates/ah-local-db/src/crash_recovery.rs): Crash recovery routines and uncommitted state reconciliation
- [`crates/ah-local-db/src/session_fence.rs`](../crates/ah-local-db/src/session_fence.rs): Multi-process concurrency fencing and split-brain prevention
- [`crates/ah-core`](../crates/ah-core): Task manager state persistence traits and error handling

## Key Integration Tests

- [`crates/ah-local-db/tests/durable_execution_m11.rs`](../crates/ah-local-db/tests/durable_execution_m11.rs): Durable execution across process crashes and sudden termination
- [`crates/ah-local-db/tests/session_fence_multiprocess_m11.rs`](../crates/ah-local-db/tests/session_fence_multiprocess_m11.rs): Multi-process concurrency fencing and split-brain prevention
- [`crates/ah-local-db/tests/durable_execution_m9.rs`](../crates/ah-local-db/tests/durable_execution_m9.rs): State transition durability and journal recovery verification
