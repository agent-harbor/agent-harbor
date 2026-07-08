<!--
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Task & Branch Resource Management

## Summary

To run a task, Agent Harbor (AH) allocates **resources** on some substrate:
a filesystem branch (ZFS snapshot + clone, or an AgentFS/FSKit branch and its
backing block device and mount), a sandbox or devcontainer, a cloud VM, a
running agent process, and the auxiliary handles those need (disk-image
attachments, mount registrations, sockets, PTYs). Every one of these must
**eventually be destroyed**, and any of the actors that create or hold them —
the agent, the sandbox/VM, the local daemon, the AH server — can die at any
moment (OOM kill, panic, power loss, network partition, host reboot, or a
database that is lost and restored to an earlier point).

This document defines the **abstract, substrate-independent model** that
guarantees AH does not leak resources and does not silently strand a user's
branch: every resource AH creates is either **durably tracked** or
**re-discoverable from the substrate itself**, deletion is retried until it
succeeds, and anything unresolved is surfaced to a human. It also defines the
user-facing side of branch lifetime: a branch persists until it is explicitly
cleaned up, survives reboots, and — if abandoned — is proactively surfaced with
an offer to remove it.

This is the **general** model. Concrete substrates implement it and are
specified separately:

- [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) — the
  cloud/HA instantiation (instance leases, team-sharded reconciler, PITR
  restore runbook). That spec is the authoritative home for the cloud tables
  and the highly-available reconciler; this spec is the abstraction it realizes.
- [AgentFS/FsKit-Resource-Management.md](AgentFS/FsKit-Resource-Management.md)
  — the concrete macOS FSKit resources (disk-image attachments, livefsd mount
  registrations, `fskitd` descriptor pins) and their failure/recovery model.
- [FS-Snapshots/FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)
  and [AgentFS/AgentFS-Snapshots-and-Branching.md](AgentFS/AgentFS-Snapshots-and-Branching.md)
  — ZFS/Btrfs/AgentFS snapshot and clone resources.

## Assumptions

- **Any actor can die at any point, without running cleanup.** Crash-only
  design: we never rely on a shutdown hook, a `Drop`, a `finally`, or a
  graceful signal to release a resource. Those are best-effort accelerants, not
  guarantees.
- **The database is authoritative but not infallible.** It may be temporarily
  unreachable, and it may be **restored to an earlier point** (PITR) while
  substrate resources created after that point keep existing. The model must
  survive "the DB has forgotten about a resource that is still live."
- **Substrates expose an inventory and an identity mechanism.** Every substrate
  AH targets can (a) **list** the resources it holds and (b) attach an AH-owned
  **identity** to each — a provider tag/label, a naming convention, an xattr, a
  filename prefix, or an on-disk marker. Where a substrate offers none, we
  synthesize one from a naming convention we control.
- **Cleanup is not always immediately possible.** Provider outages, revoked
  credentials, quota/account suspension, a wedged control plane, or incomplete
  `list` APIs can block deletion. The achievable guarantee is _tracked +
  retried + alerted_, not _always succeeds_.
- **Clocks are roughly synchronized** (for age guards and lease expiry), but we
  never depend on fine-grained ordering across machines.

## Goals / Non-goals

**Goals.**

- No orphaned resource is _undiscoverable_: everything AH creates is tracked in
  the DB or re-attributable from the substrate.
- No destructive action on first sight of an unknown resource; no accidental
  deletion of a still-needed branch.
- A branch is durable: it survives reboots and process death until explicitly
  removed, and its resources are re-established on restart.
- Abandoned branches are surfaced to the user with an offer to clean up.
- One vocabulary and one set of invariants across all substrates, so each new
  provider only implements a small contract (§5).

**Non-goals.**

- Guaranteeing deletion always succeeds against a broken/absent provider (see
  Assumptions).
- Replacing the cloud-specific HA/sharding design — that lives in
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md).
- Application-level task _correctness_ or agent scheduling — only the lifecycle
  of the _resources_ a task consumes.

## 1. Model: tasks, branches, resources, providers

- **Branch** — the durable unit a user (or AH, or an agent) creates with
  `ah branch`. It is the _root of ownership_: every resource is created **for**
  a branch (directly, or for a session/task running on that branch). A branch
  outlives the process that created it and any agent working in it; it is
  removed only by explicit cleanup (user, GC, or reaper policy).
- **Task / session** — a unit of work executed against a branch, possibly on a
  cloud VM or a local sandbox. A branch may see many sessions over its life.
- **Resource** — anything AH asks a substrate to create that must later be
  destroyed: a clone dataset, a snapshot, a backing image, a mount + its
  registration, a disk attachment, a VM/instance, a devcontainer, a pool entry.
- **Resource provider** — the adapter that knows how to create/list/destroy one
  class of resource on one substrate (ZFS, AgentFS-FSKit, AgentFS-FUSE, a cloud
  VM adapter, a devcontainer runtime). Providers implement the contract in §5.

Ownership is a tree: `branch → {session, …} → {resource, …}`. Deleting a branch
means reaping the transitive closure of its resources, **children before
parents** (e.g. a clone dataset before the snapshot it depends on; a mount
before its backing device).

## 2. The three requirements (crash-tight resource creation)

These generalise invariants I1–I3 of
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) §2 to
every substrate. A provider that satisfies R1–R3 cannot leak an
_undiscoverable_ resource.

- **R1 — Persist intent before allocation (write-ahead).** The branch record,
  and a per-resource **intent** row (`state=creating`, the planned name/token,
  the owning branch id), are committed to durable storage **before** the
  provider's create call is issued. A crash during creation therefore always
  leaves a durable trace to reconcile from. Corollary: **plan the resource's
  name/id before creating it** where the substrate lets us choose it (ZFS
  dataset name, backing-file path), so the intent row already knows what to look
  for.

- **R2 — Record the association as soon as it is known, idempotently.** The
  moment the create call returns an identity, it is written back to the intent
  row. Every create is **idempotent**, keyed by a stable per-resource
  idempotency token, so a retry after an uncertain outcome never
  double-allocates. A resource is only marked `terminated` **after** the
  substrate confirms it is gone (delete succeeded, or a later inventory no
  longer lists it) — never optimistically.

- **R3 — Make resources self-describing for discovery.** Every created resource
  carries, via the substrate's native mechanism, **both**:
  1. its **owning branch/lease id** (so a discovered resource can be matched
     back to its intent row even if R2's write-back never happened), and
  2. an **`ah-owner=<deployment-id>`** marker (so inventory can enumerate
     "everything this AH deployment owns" independent of any DB row).

  The mechanism is provider-specific — a cloud tag, a k8s label, a ZFS dataset
  naming convention (`…-ah_branch_<id>`, `ah_snapshot_<id>`), an FSKit backing
  path under the AH cache dir + `agentfs-fskit-<id>` tempdir prefix, an xattr,
  or an on-disk marker byte range. R3 is what makes the system robust to a
  **corrupted or restored database**: ownership is reconstructable from the
  substrate alone.

## 3. Failure-mode catalog

Each row is a way an actor or substrate can fail, and how the model contains it.
"Detected by" is the mechanism; "Resolved by" is the action.

| Failure                                                                          | Effect                                                                              | Detected by                                                           | Resolved by                                                                            |
| -------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- | --------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| Agent process OOM-killed / panics                                                | Resources it opened (mounts, attachments, sandboxes) are held with no owner running | Session heartbeat stops; reconciler salvage window (§4)               | Reap the session's resources; branch persists                                          |
| Sandbox / VM crashes                                                             | Instance and its in-VM resources orphaned                                           | Inventory `list` still shows instance; no live executor               | Reconciler drives lease to `terminated`; retries delete                                |
| Network partition / host unreachable                                             | Cannot confirm state; delete/heartbeat calls fail                                   | Missed heartbeat; `list` error                                        | Do **not** assume gone; keep intent, retry; salvage window before reap                 |
| Host reboot                                                                      | In-memory handles (mounts, attachments, daemons) gone; branch data on disk persists | Local daemon startup pass (§4, §7)                                    | Re-establish mounts/attachments for live branches; reap intents with no on-disk data   |
| AH server crash / failover                                                       | Ownership of shards moves; in-flight create's outcome unknown                       | New owner runs startup reconcile; operations ledger marks `uncertain` | Adopt by tag (R3), never blind re-create; finish or roll back                          |
| Create crashes _after_ substrate created the resource but _before_ R2 write-back | Live resource, no recorded id                                                       | Inventory matches by owning-id/`ah-owner` tag (R3)                    | Adopt the resource into its intent row                                                 |
| Delete fails (outage, quota, wedged control plane)                               | Resource lingers                                                                    | Delete returns error / later `list` still shows it                    | Retry continuously; alert past SLO; never mark terminal until confirmed gone           |
| DB lost / restored to earlier point (PITR)                                       | Live resources absent from DB → look like leaks                                     | Startup inventory vs restored horizon                                 | **Quarantine runbook** (§4): no auto-delete; reconstruct by tag; operator approval     |
| Provider `list` eventually consistent / partial                                  | A live resource momentarily absent from inventory                                   | Single missing scan                                                   | Require ≥2 consecutive scans + min age before treating as gone/unknown                 |
| Name/id reuse after wraparound                                                   | A new resource matches an old intent                                                | Age/creation-time guard                                               | Compare creation time to intent time; protect mismatches                               |
| Substrate control plane wedged (e.g. `fskitd` descriptor exhaustion)             | New allocations fail; existing pinned                                               | Provider health probe (§5)                                            | Provider `recover()` escalation (e.g. reset the control-plane daemon) — see FsKit spec |
| User abandons the branch                                                         | Resources held indefinitely with no work happening                                  | No session activity past a threshold                                  | Surface to user with cleanup offer (§6); optional policy-driven GC                     |

## 4. The reconciler / reaper (abstract)

A control loop closes the gap between each intent row's **desired** terminal
state and its **observed** state. It runs:

- **on startup** — every server replica, and every local daemon, reconciles
  before serving new work, so durable state is re-established after a crash,
  upgrade, or reboot; and
- **periodically**, and on an explicit "state unknown, reconcile now" signal
  from an adapter.

Per provider account/scope it **inventories once** (filtered by
`ah-owner=<deployment-id>`), then per intent row:

- resource present + owner alive → renew `last_seen`; ensure `running`.
- `desired=terminated` → delete with the idempotency token; mark `terminated`
  only after a later inventory confirms it gone (R2).
- `creating` past a TTL with no matching resource → consult the operations
  ledger: `uncertain` → let the next inventory adopt by tag (no blind re-create);
  only `failed` releases for retry.
- owner gone/abandoned past the **salvage window** → set `desired=terminated`
  and reap.

**Unknown resources are quarantined, never deleted on first sight.** A
substrate resource tagged as AH-owned but with no matching intent row can be a
DB restore, an eventually-consistent `list`, a delayed R2/R3 write, an
in-progress migration, or a temporarily-unreachable DB. So: record it durably,
require it to persist across **≥2 inventory scans** and meet a **minimum age**,
honour restore/migration markers, **alert an operator**, and only then delete.
The **PITR-restore runbook** (bring up quarantine-only; inventory every scope;
compare creation time to the restored horizon; reconstruct leases from tags;
require operator approval for the remainder) is specified in
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) §3 and
applies to every substrate.

## 5. The resource-provider contract

Each provider implements a small interface; the shared reconciler and CLI drive
it. Method names are illustrative.

- `plan(branch_id) -> ResourcePlan` — choose the resource's name/id and
  idempotency token **before** creation, so R1's intent row is complete.
- `create(plan, owner_tags) -> Handle` — idempotent by the plan's token; stamps
  `owner=branch_id` and `ah-owner=deployment_id` via the substrate's native
  mechanism (R3).
- `inventory(deployment_id) -> [DiscoveredResource]` — list everything this
  deployment owns, each carrying enough identity to match back to a branch.
- `destroy(handle_or_token)` — idempotent; safe to call on an already-gone
  resource; destroys children before parents.
- `creation_time(resource)` / age — for the reaper's age guard.
- `health() -> Ok | Degraded(reason)` and, where the control plane can wedge,
  `recover()` — a **gated** escalation that repairs the substrate without
  destroying live branches (e.g. resetting a stuck control-plane daemon). See
  the FSKit provider's `reset-fskitd` for a worked example.

Providers today: **Cloud VM adapters** (per
[Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) /
[VM-Orchestration/VM-Orchestration-Overview.md](VM-Orchestration/VM-Orchestration-Overview.md)),
**ZFS/Btrfs snapshots** (per
[FS-Snapshots/FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)),
**AgentFS-FSKit** (per
[AgentFS/FsKit-Resource-Management.md](AgentFS/FsKit-Resource-Management.md)),
**AgentFS-FUSE**, and **devcontainers**.

## 6. Branch lifetime and user-facing management

- **Persistence.** A branch is durable and **survives reboots and process
  death** until explicitly removed. Its _data_ lives on disk (a clone dataset, a
  backing image, a materialized directory); its _ephemeral handles_ (mounts,
  attachments, daemons, VMs) are re-established on demand by the startup
  reconciler (§7). Removing a branch is the only thing that frees its data.
- **Abandonment reminders.** A branch with no session activity past a threshold
  is _abandoned_, not _broken_. AH surfaces it — `ah branch list` shows
  age/last-activity and flags abandoned branches; periodic reminders (and the
  GUI) prompt the user — and offers `ah branch rm` (which reaps the branch's
  resource closure via the providers). Reminders never auto-delete a branch that
  still holds user data without explicit consent or an opt-in retention policy.
- **Explicit GC surfaces.** Operators/users reclaim leaked or abandoned
  resources through provider GC commands that inventory AH-owned resources,
  **preview by default**, destroy children before parents, and apply a
  creation-time age guard — e.g. `ah gc zfs-snapshots` (ZFS) and the FSKit
  cleanup/reset flow (`just reset-fskitd`, `scripts/reset-fskitd.sh`).

## 7. Local vs. cloud realization

- **Cloud resources** (VMs, instances, cloud disks) are owned by the AH server's
  team-sharded reconciler and the `instance_leases` table — see
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md).
- **Local resources** (ZFS/Btrfs/AgentFS branches, FSKit mounts + attachments)
  are owned by the **local privileged daemon** (`ah-fs-snapshots-daemon`), which
  runs the same startup + periodic reconcile against local inventory
  (`zfs list`, `hdiutil info`, the mount table, the livefsd registry) and hosts
  the providers' `recover()` escalations (e.g. the gated FSKit reset). The same
  R1–R3 invariants and reaper semantics apply; only the substrate and the
  inventory command differ.

## Rationale

- **Persist-before-allocate (R1)** is the one ordering that makes crashes
  benign: if the intent is committed first, the worst a crash can do is leave a
  resource that the reconciler will find and finish or reap. Reversing the order
  (create, then record) makes a crash-in-between produce an _untracked_ live
  resource — the exact leak we cannot detect without R3.
- **Self-describing resources (R3)** exist because _the database is not the only
  source of truth, and sometimes it lies_ (restore, corruption, partial write).
  Stamping ownership into the substrate means the substrate's own `list` is an
  independent, authoritative inventory we can always fall back to. This is why
  every provider must have _some_ identity mechanism, even a naming convention.
- **Confirm-before-terminal (R2)** prevents the opposite leak: believing a
  resource is gone when the delete silently failed. Terminal state is an
  observation, not an intention.
- **Quarantine over eager delete** encodes humility: an unknown resource is more
  often a transient inconsistency or a restore than a true orphan, and deleting
  a customer's live VM or a user's branch data by mistake is far worse than
  briefly retaining a genuine orphan. Alert-and-wait beats delete-on-sight.
- **Best-effort with alerting, not "leaks impossible."** Honesty about provider
  outages and wedged control planes keeps the design sound: we promise
  _tracking, retry, and escalation_, and we make the residual failure _loud_.
- **A `recover()` escalation** is needed because some substrates have a shared,
  crash-fragile control plane (macOS `fskitd`) that a single bad teardown can
  wedge for _all_ branches. Repairing the substrate is a first-class provider
  responsibility, distinct from destroying any one branch's resources.

## Cross-links

- [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) — the
  authoritative cloud/HA instantiation (instance leases, team-sharded
  reconciler, tag idempotency, PITR runbook). This spec generalises its I1–I3.
- [AgentFS/FsKit-Resource-Management.md](AgentFS/FsKit-Resource-Management.md) —
  the concrete macOS FSKit provider (disk-image attachments, livefsd mount
  registrations, `fskitd` reset).
- [AgentFS/AgentFS-Backing-Storage-Lifecycle.md](AgentFS/AgentFS-Backing-Storage-Lifecycle.md)
  — AgentFS backing storage, resource pooling, and mount lifecycle.
- [FS-Snapshots/FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)
  — ZFS/Btrfs snapshot + clone resources and `ah gc`.
- [AgentFS/AgentFS-Snapshots-and-Branching.md](AgentFS/AgentFS-Snapshots-and-Branching.md)
  — branch/snapshot semantics.
- [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) — the tagged `list` +
  idempotency-token adapter contract cloud providers implement.
- Plan: [Task-Resource-Management.milestones.org](Task-Resource-Management.milestones.org)
  — the milestone campaign implementing this model for local providers.
