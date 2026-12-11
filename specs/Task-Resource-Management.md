<!--
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Task & Branch Resource Management

## Summary

To run a task, Agent Harbor (AH) allocates **resources** on some substrate:
a filesystem branch (ZFS snapshot + clone, or an AgentHarborFS/FSKit branch and its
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
- [AgentHarborFS/FsKit-Resource-Management.md](AgentHarborFS/FsKit-Resource-Management.md)
  — the concrete macOS FSKit resources (disk-image attachments, livefsd mount
  registrations, `fskitd` descriptor pins) and their failure/recovery model.
- [FS-Snapshots/FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)
  and [AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md)
  — ZFS/Btrfs/AgentHarborFS snapshot and clone resources.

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
  class of resource on one substrate (ZFS, AgentHarborFS-FSKit, AgentHarborFS-FUSE, a cloud
  VM adapter, a devcontainer runtime). Providers implement the contract in §5.

Ownership is a tree: `branch → {session, …} → {resource, …}`. Deleting a branch
means reaping the transitive closure of its resources, **children before
parents** (e.g. a clone dataset before the snapshot it depends on; a mount
before its backing device).
A branch made inside another records it as its parent
([snapshot.md § ah branch create, Parent](CLI/snapshot.md#ah-branch)), but it
is a separate obligation: deleting the parent does not reclaim it.

### Processes a session leaves behind

A session's processes are part of what the session owns, and a command's exit
does not end its process tree: a backgrounded child, an MCP server, a
`git gc --auto` that detached itself all outlive the agent that started them.
While any of them runs inside a branch view, the view's mount namespace — and
the clone bound in it — stays alive, and ZFS refuses to destroy the clone
(`dataset is busy`). Two kinds of launch therefore differ:

- **An agent launch stops everything it left in its branch view** before it
  releases the session's resources. Once the agent has exited (or was stopped),
  every descendant of the launcher that is still inside the view is sent
  `SIGTERM` together with `SIGCONT` (a stopped process acts on `SIGTERM` only
  once continued), given up to 5 s, then sent `SIGKILL` and given up to 5 s more.
  Detached processes are included — the launcher is a child subreaper, so
  `setsid` and double forks keep them its descendants — and so are processes
  that appear during the stop. "Inside the view" means: in a mount namespace
  other than the launcher's own, as far as the launcher can inspect it; a
  process it cannot inspect is never signalled (it can only be a non-dumpable
  helper in the launcher's own user namespace). While the session runs, the
  launcher reaps the orphans it adopts as they exit, so they do not accumulate
  as zombies.
- **The teardown is not interrupted by the caller's impatience.** A `SIGHUP`,
  `SIGINT` or `SIGTERM` the launcher receives after the agent exited only cuts
  the `SIGTERM` grace short; the launcher still removes the clone and exits with
  the agent's status. One received before the agent was started means the agent
  is not started, and the launch ends as killed by that signal. A signal the
  launcher inherited as ignored (`nohup`'s `SIGHUP`, a background job's
  `SIGINT`) stays ignored — for the launcher and the agent — and so is never
  received.
- **The launch's status is the agent's**, even when the clone cannot be removed
  afterwards. That failure is reported as a warning; the clone's intent is
  already `terminating`, which is the reaper's authority to retry it (§4).
  Because the view's mounts are released asynchronously after its last process
  exits, the post-session destroy and unmount of the clone's _dataset_ are
  retried while ZFS reports the target busy (100 ms doubling to 3.2 s, 6.3 s in
  all). Nothing else waits out a busy target: not snapshots (a user hold also
  reports `dataset is busy`, and waiting cannot cure it), not reaper sweeps, not
  rollbacks of failed provisions.
- **`ah branch exec` and `ah branch enter` stop nothing.** The command is the
  user's, and so is whatever it leaves running in the branch, which keeps
  running after the command exits — and keeps a ZFS clone busy, so
  `ah branch rm` fails with `dataset is busy` until it ends.

What a scan of the launcher's descendants cannot find — a process that was never
a descendant but joined the view's namespaces (`nsenter`), or one holding the
namespace through a file descriptor passed outside the tree — still pins the
clone; for it the reaper (§4) is the backstop.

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
     "everything this AH deployment owns" independent of any DB row), and
  3. on a multi-tenant deployment, its **owning organization and allocation
     incarnation** (`ah-org=<org-id>`, `ah-alloc=<intent id>`), written by the
     server when it creates the resource, so a resource created after the
     restore point of a restored database can be given its hosted ledger row.
     A discovered resource whose tags name no organization, or one the ledger
     does not know, is held as **unassignable** for the operator: it is neither
     deleted nor assigned to an owner inferred from its name.

  The mechanism is provider-specific — a cloud tag, a k8s label, a ZFS dataset
  naming convention (`…-ah_branch_<id>`, `ah_snapshot_<id>`), an FSKit backing
  path under the AH cache dir + `agentharborfs-fskit-<id>` tempdir prefix, an xattr,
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

- **on startup** — every server replica, and every local daemon, reconciles as
  it starts, so durable state is re-established after a crash, upgrade, or
  reboot (a local daemon runs these passes in the background and does not hold
  its readiness for them, see § 7); and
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

### What the startup pass is required to inventory

The startup pass's contract is **re-establishment**: when it finishes, every
resource the ledger records is adopted, re-established, or reaped. That is a
statement about the intents the ledger **enumerates**, so the inventory the
daemon _awaits_ may be restricted to exactly the substrate names those intents
name — provided it names them **completely**, including closure members the
ledger records only implicitly (a ZFS workspace closure owns both its clone and
a private origin snapshot derived from it). A provider that cannot derive a
complete set for a row keeps the full enumeration for that pass.

Restricting it matters because enumeration is not free: a whole-pool
`zfs list` is served behind a pool-wide lock, so concurrent daemons serialize
rather than overlap, and on a host with a large non-AH dataset inventory that
lands directly on how long the daemon takes to become discoverable. A targeted
query answers the same question in a fraction of the time.

**Discovery of resources no intent claims is therefore a background
responsibility, not a readiness one.** A scoped pass still produces the correct
`matched` and `unmatched` sets — it asked about precisely those rows — but it
cannot produce the _unknown_ set. So the daemon runs one **full** pass in the
background immediately after the startup passes, and every periodic pass
thereafter is full. This does not weaken the quarantine guard: an unknown
resource is **never** destroyed on first sighting (see the next paragraph — it
must persist across `≥ 2` scans and meet a minimum age), so moving the first
sighting off the readiness path changes **when the scan counter starts**, not
whether the guard holds.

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

### Owner death and the leak GC

The reconciler above can only reap what **its** ledger names, and only after the
salvage window. Two classes escaped it on real hosts and filled ZFS pools: local
resources whose ledger was a test daemon's deleted database, and retained
(time-travel) snapshots, which the reconciler never reaps. Their processes
escaped too: a killed launcher left its sandbox's setup helper reparented to
init and its workload spinning a core for 8–15 hours, its mount namespace
keeping branch clones busy (see
[issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org](../issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org)
and
[issues/2026-10-25-a-killed-sandbox-job-leaves-its-branch-closure-running-for-days.org](../issues/2026-10-25-a-killed-sandbox-job-leaves-its-branch-closure-running-for-days.org)).
The following guarantees close those gaps (Linux, ZFS).

**Processes.** A sandbox never outlives its launcher, however the launcher
ends:

- _Normal exit and failure._ The workload's shell is the init of the sandbox's
  PID namespace; when it exits the kernel kills every other process in the
  namespace, including ones that left its session or process group.
- _`SIGTERM`, `SIGINT`, `SIGHUP`._ `ah sandbox` requests the launcher lifecycle
  ([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)): the
  signals are forwarded to the sandbox, so `ah` survives them and still runs its
  teardown. Its delegated-scope supervisor stops the scope with the same signal
  and then **waits for the relaunched `ah`'s own exit** — for up to ten seconds —
  before it kills the scope: the relaunched `ah` is the owner of the workspace
  it prepared, its teardown is what removes it, and a Git worktree has no
  reaper that would remove it later (see _Git worktrees_ below). Only a scope
  still active after that exit (a PID-namespace init ignoring the signal) is
  killed after a short grace (250 ms); a relaunched `ah` that has not exited
  ten seconds after the signal is killed with its scope, and its worktree is
  left to be reclaimed.
- _`SIGKILL`_, which no handler sees. Every link of the chain carries
  `PR_SET_PDEATHSIG(SIGKILL)`: the relaunched `ah` inside the delegated scope
  dies with the supervisor that started it, the setup helper with that `ah`,
  and the namespace init with the setup helper — and the init's death ends the
  namespace. `ah agent start` arms the same death signals without taking over
  its own signals (`Sandbox::dying_with_launcher`). A PID-namespace init's death
  is the mechanism, not a cgroup or a subreaper, because it holds for every
  launcher (with or without a delegated cgroup) and for processes that escaped
  the session, the process group and the cgroup alike.
- _Orphans from builds without these guarantees_ — a setup helper whose parent
  is a process named `init` or `systemd` (the host's init, the user's service
  manager; being pid 1 is not enough, since a container's pid 1 can be a live
  launcher) — are ended by the leak GC below (each
  namespace init first, then the helper; a pid is signalled only after its start
  time is re-checked), and at the start of every `ah sandbox` run.

**Git worktrees.** A task session's Git worktree has no owner-liveness worker:
the local task manager that prepared it removes it when the session reaches a
terminal state, records that obligation durably before the agent starts, and
the daemon's startup reconciliation removes the worktrees of recorded sessions
that a restart left without a live recorder
([Git-Based-Snapshots.md § Cleanup](FS-Snapshots/Git-Based-Snapshots.md#cleanup)).
A worktree a launcher prepared for itself (`ah agent start`, `ah sandbox`) is
removed by that launcher alone, on every path that ends it short of `SIGKILL`:
when the agent exits, when the launch fails after the preparation, and on a
forwarded `SIGTERM`/`SIGINT`/`SIGHUP` — including one that arrives before the
agent is spawned, which the launch handles by removing the worktree before it
ends by the signal.

**ZFS objects.** A session-owned workspace closure (a clone and its private
origin snapshot) is destroyed by its owner's teardown on normal exit, on
failure, and after a forwarded `SIGTERM`/`SIGINT`/`SIGHUP`. For `SIGKILL` the
detached owner-liveness worker (`ah agent workspace heartbeat`) watches the
owner's pid and start time and tears the closure down when it dies. The worker
runs in a session of its own, so a terminal's or a process group's signal does
not reach it, and — when its owner runs in a delegated `ah sandbox` scope — in a
transient scope of its own, so stopping the owner's scope does not kill it.

For when the worker is lost too (an OOM kill, a reboot), the owner records its
ownership in the **owner registry**: one file per closure or retained snapshot
in a per-user directory that does not depend on `HOME`, `AH_HOME` or any daemon
database (`/var/tmp/agent-harbor-zfs-owners-<uid>`, mode 0700, verified before
use), naming the objects, their `ah:branch`, and the owner's pid, start time,
boot id and the PID and time namespaces the pid was read in. It is written
**before allocation**: a session workspace's record names
the planned clone and snapshot before either exists (its owner is the
allocating process, or — for an `ah branch create` run by a launcher — that
launcher), and is rewritten with the worker's owner when the worker starts; a
retained snapshot's record is written before the snapshot is taken. A crash
between allocation and the worker's start therefore still leaves a record. A
**persistent** workspace (a user branch, or a session workspace promoted to
outlive its owner) is recorded as persistent, before allocation or at
promotion (the session record is removed before the ledger promotion, so a
failure to write the persistent one leaves the workspace unattributed, never
session-owned): the GC never collects it. A record is removed by the normal
teardown, or pruned once none of its objects exists and its owner is dead.

**Holders.** Before deciding, the GC finds which processes hold each object
(from `/proc`): a process whose mount namespace — told apart by its
`mountinfo` differing from the GC's own — has the dataset mounted privately
(no `shared:`/`master:` propagation tag, so a host unmount does not reach it),
or whose working directory or root is inside the dataset's mount point. A held
object is never selected, whatever its tier. A process whose `mountinfo`
cannot be read is not seen; the snapshots daemon's destroy then fails with
`EBUSY` and the object is kept. Every busy failure names the holders visible to
the GC (pid, `comm`, uid), or says that none is visible.

The **leak GC** destroys an object of this deployment only in one of two tiers.
Common to both: the object's `ah:owner` (this deployment), `ah:branch`,
`ah:lease-id` and `ah:lifecycle` are all set **locally** (inherited values
never count); no process holds it; no clone the GC is not also destroying
depends on it (clones go first, a snapshot only with all its clones); no
persistent record, and no persistent workspace intent of the local
resource-intent ledger, names it or its branch; and the local ledger could be
read at all (a pass that cannot read it destroys nothing).

When `ah branch delete` keeps a deleted ZFS branch's children by promoting the
dependent clone ([snapshot.md § delete](CLI/snapshot.md#ah-branch)), the
snapshots `zfs promote` moves to that clone keep their own identities, and the
deleted branch's origin snapshot, which the promoted clone now depends on, is
**charged** to the promoted branch: the snapshots daemon sets its `ah:branch`
and `ah:lease-id` to the promoted branch's and records the former owner as
`ah:charged-from=<branch>/<lease-id>`. The former owner's exact delete and
absence check then find it no longer its own and treat it as gone from that
obligation; the promoted branch's teardown deletes it after its clone. A
snapshot the promote moves that is a retained snapshot (one a branch was made
from) or was charged to the deleted branch is charged to the promoted branch
the same way, with lifecycle `ephemeral-workspace`, so it goes with the
promoted branch's clone once nothing depends on it. Before promoting, the
daemon deletes the deleted branch's own snapshots that nothing depends on, and
reports its retained snapshots that nothing depends on and that the promote
would move; the teardown deletes those through their own obligations, as it
deletes every retained snapshot of a branch it deletes, and asks again. So
none is moved where no obligation would delete it. The request is
`PrepareZfsCloneTeardownExact`, authorized like the exact delete of the
deleted branch's clone; it addresses snapshots by name, and no ledger locator
is rewritten. (WA3b D1, 2026-11-25.)

1. **Attributed** — a record in **this user's** registry names that exact
   object, with the same `ah:branch` and a kind matching its lifecycle (exactly
   one record per branch), and the recorded owner is **provably dead**: its
   boot id differs from the running boot's, or — when the record was written in
   the GC's own PID and time namespaces, without which a pid proves nothing —
   its pid is gone, a zombie, another user's, or names a process with another
   start time. An owner whose liveness cannot be read protects its objects
   like a live one. Then:
   - a session-workspace object once it is older than the **dead-owner grace**
     (default 10 minutes, `AH_LEAK_GC_DEAD_OWNER_GRACE_SECS`), which leaves the
     owner's own teardown and its worker time to finish;
   - a retained snapshot older than the **maximum age** (default 72 hours,
     `AH_LEAK_GC_RETAINED_MAX_AGE_HOURS`), or beyond the newest **maximum
     count** of retained snapshots of its dataset (default 32,
     `AH_LEAK_GC_RETAINED_MAX_PER_DATASET`) and older than one hour.
2. **Unattributed retained snapshots** — no record exists for its branch, no
   record anywhere names the object, the local ledger holds no non-terminal
   intent naming it or its branch, and its `ah:lifecycle` is
   `retained-snapshot` on a snapshot: destroyed once older than the retained
   maximum age (`AH_LEAK_GC_UNATTRIBUTED_RETAINED_MAX_AGE_HOURS`, default 72
   hours).

An unattributed **workspace** clone or snapshot (`ah:lifecycle`
`ephemeral-workspace`) is **never** destroyed by the GC, however old. Nothing on
the object tells a leaked session workspace from a persistent branch: the
daemon accepts no other lifecycle on a clone, both are named
`<dataset>-ah_branch_<id>`, and both stop renewing their lease once their
creator exits. A persistent branch whose ledger this host's GC cannot read (an
older build's, another `AH_HOME`'s) would be indistinguishable from a leftover,
and destroying it is data loss. `ah health` reports such objects instead, and
`ah branch rm` or `ah gc zfs-snapshots` removes them on an operator's decision.
A clone carrying the retained-snapshot lifecycle is never selected either.

**Leases alone never destroy a branch.** The lease-expiry collector
(`ah gc zfs-snapshots`, which hosts run hourly as root) holds to the same rule:
an expired lease never selects a branch workspace (an `ephemeral-workspace`
clone or its origin snapshot) on its own, whatever its age and whatever free
space the host has. A lease expires whenever its renewer is gone, and a lane
restored without its branch (2026-12-09, after a power event) left live
branches with unsaved work behind expired leases; the reaper destroyed them
the next time the disk fell below its floor. Only an operator's explicit
`--include-branch-clones` makes them candidates, and even then only those whose
branch the invoking user's own catalog records as deleted (`ah branch rm` ran):
the owner's decision, never the absence of a record. Only that user's catalog
is consulted, read-only; a branch it does not know (another user's) is kept,
and a run as root, which owns no user's catalog, or one whose catalog cannot be
read keeps every branch workspace ([CLI/gc.md](CLI/gc.md#ah-gc-zfs-snapshots)).
A branch record whose ZFS workspace is not there (unmounted, or destroyed
outside `ah branch rm`) says so in `ah branch list` and `ah branch show`,
rather than listing the branch as if nothing had happened.

Destruction goes through the privileged snapshots daemon's exact operations
(which re-check the AH properties under the daemon's mutation fence), so the
GC works for an unprivileged user wherever `ah branch rm` does. A snapshot whose
clone could not be destroyed is kept. Every destruction is logged with its
tier and reason. A record none of whose objects exists any more is pruned once
its owner is dead. Another deployment's objects, and objects with incomplete or
inherited AH properties, are never destroyed.

The count bound's one-hour minimum age is `AH_LEAK_GC_RETAINED_MIN_AGE_SECS`.

The leak GC runs in the local `ah` daemon every 10 minutes
(`AH_LEAK_GC_INTERVAL_SECS`). Its ZFS pass **also runs in every process that
allocates a retained snapshot**, right after the allocation, at most once per
that interval per user: the process claims the pass by the modification time
of a stamp file (`.last-opportunistic-pass`) in the owner-registry directory,
which every Agent Harbor process of the user shares whatever its `HOME` or
`AH_HOME`. Retained snapshots are mostly taken by short-lived snapshot-hook
processes of launches that never start an `ah` daemon (an in-place,
unsandboxed `ah claude`), and a GC that ran only in the daemon collected
nothing on such hosts: thousands of retained snapshots of a home dataset, each
attributed to a dead hook process and past the count bound, stayed
([milestone HSL1](../milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org)).
The opportunistic pass is the same selection with the same protections, limited
to retained snapshots this user's owner registry attributes: it collects no
session workspace and no unattributed retained snapshot. Those two tiers rely
on the resource-intent ledger (a promoted session and a starting point's
snapshot are protected only by their ledger intents), and the allocating
process reads the ledger its own `HOME`/`AH_HOME` resolves, which for a hook
of an isolated-home launch is not the one the user's branches are recorded in;
they stay with the `ah` daemon and `ah gc`. The caller's own new snapshot is
safe because its owner, the caller, is alive, and the pass never fails the
snapshot: an error is logged and the snapshot stands.
The orphaned-sandbox half also runs at the start of every `ah sandbox` run; an
orphaned sandbox is ended once it is a minute old
(`AH_LEAK_GC_ORPHAN_MIN_AGE_SECS`). `AH_LEAK_GC_ENABLED=0` disables all of
them.
`ah health` runs the same selection without destroying anything and reports,
under **Leaked resources**: session workspaces with a dead owner, retained
snapshots past the bounds, and this deployment's objects older than a day that
neither a record nor the ledger tracks (count, how many the next pass reclaims,
oldest age, size, names), the
objects in use with their holders, the orphaned sandboxes (helper and init
pids, age, workload CPU), and the remediation for each. `ah gc zfs-snapshots`
(§6) and `ah branch rm` remain the explicit surface for removing unattributed
objects.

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
- `health() -> Ok | Degraded(reason) | Unavailable(reason)` and, where the
  control plane can wedge, `recover()` — a **gated** escalation that repairs
  the substrate without destroying live branches (e.g. resetting a stuck
  control-plane daemon). See the FSKit provider's `reset-fskitd` for a worked
  example. `Degraded` means the control plane is installed but impaired;
  `Unavailable` means it is not installed on this host at all (for ZFS, no
  `zfs` executable on `PATH`). The reaper skips an `Unavailable` provider
  quietly — no warning, no `recover()`, no inventory — while the ledger holds
  no active intent for it: a host without ZFS has nothing for the ZFS provider
  to reconcile, the inventory needs the same missing executable so skipping
  it hides nothing a pass could have found, and a warning every pass would
  only bury real ones (issue
  [2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled](../issues/2026-11-01-daemon-reconcilers-poll-local-nomad-and-zfs-without-checking-whether-either-is-configured-or-enabled.org)).
  With one or more active intents it is handled exactly as `Degraded`: the
  ledger says resources live on a substrate the host can no longer reach, so
  the reaper warns, escalates to `recover()` and destroys nothing that pass.

Providers today: **Cloud VM adapters** (per
[Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) /
[VM-Orchestration/VM-Orchestration-Overview.md](VM-Orchestration/VM-Orchestration-Overview.md)),
**ZFS/Btrfs snapshots** (per
[FS-Snapshots/FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)),
**AgentHarborFS-FSKit** (per
[AgentHarborFS/FsKit-Resource-Management.md](AgentHarborFS/FsKit-Resource-Management.md)),
**AgentHarborFS-FUSE**, and **devcontainers**.

## 6. Branch lifetime and user-facing management

- **Persistence.** A branch is durable and **survives reboots and process
  death** until explicitly removed. Its _data_ lives on disk (a clone dataset, a
  backing image, a materialized directory); its _ephemeral handles_ (mounts,
  attachments, daemons, VMs) are re-established on demand by the startup
  reconciler (§7). Removing a branch is the only thing that frees its data.
- **Abandonment reminders.** A branch with no session activity past a threshold
  is _abandoned_, not _broken_. AH surfaces it — `ah branch list` shows
  age/last-activity and flags abandoned branches — and offers `ah branch rm`
  (which reaps the branch's resource closure via the providers). Reminders never
  auto-delete a branch that still holds user data without explicit consent or an
  opt-in retention policy.
- **Cleanup candidates as level-triggered inbox notifications.** The reaper
  (§4) continuously produces the current set of **cleanup candidates** — abandoned
  branches, quarantined orphans past their age guard, reclaimable leaked
  resources — and surfaces them to the user through the **inbox** as a
  **level-triggered** notification (`ResourceCleanupSuggested`; see
  [Notification-Routing.md](Notification-Routing.md) §"Level-triggered
  notifications"). The item **mirrors the current condition**: it is keyed by a
  stable `correlation_id` so each reconcile pass updates it in place (no
  per-pass spam), and it is **auto-retracted** when the set empties or a candidate
  is cleaned up by any means — so the inbox never shows a stale "clean up X" after
  X is gone. The notification is **actionable and multi-select**: it lists the
  candidates (provider, kind, owning branch, age, size/cost, reason) with per-item
  and select-all checkboxes and a "Clean up selected" action; responding runs the
  cleanup on the chosen subset via the providers, and the notification persists as
  the live mirror of the remaining candidates. Urgency scales with the candidate
  class (an abandoned branch is low; a wedged control plane the reaper cannot
  auto-recover is high).
  Every live branch is a cleanup obligation whether the ledger or only the
  branch catalog records it, so a catalog-only branch (a git worktree, a Btrfs
  subvolume) becomes an abandoned-branch candidate on the same threshold. A
  candidate branch names the session that created it and its genesis parent,
  marked `(deleted)` when the parent is gone
  ([snapshot.md § delete](CLI/snapshot.md#ah-branch)). A branch whose parent is
  deleted is idle from the later of its own last activity and its creating
  session's end. Nothing about parentage makes a branch reclaimable: it is
  closed, like any branch, by the user or a managing agent acting on the
  candidate. ZFS candidates stay with the reconciler and `ah gc zfs-snapshots`,
  which own the clone/origin closure. (Approved by Zahary Karadjov,
  2026-11-25, BO1. Implementation status: not yet implemented; tracked by
  `issues/2026-11-25-cleanup-candidates-miss-catalog-only-and-orphaned-branches.org`.)
- **Explicit GC surfaces.** Operators/users can also reclaim leaked or abandoned
  resources directly through provider GC commands that inventory AH-owned
  resources, **preview by default**, destroy children before parents, and apply a
  creation-time age guard — e.g. `ah gc zfs-snapshots` (ZFS) and the FSKit
  cleanup/reset flow (`just reset-fskitd`, `scripts/reset-fskitd.sh`). These share
  the same provider `destroy`/`recover` paths the inbox action invokes. In
  particular `ah gc zfs-snapshots` destroys through the snapshots daemon's
  exact operations — the daemon that created the resources as root, which
  re-checks their `ah:` identity under its mutation fence — so an
  unprivileged operator can collect them without `sudo`; the direct `zfs
destroy` path is only the fallback when no daemon answers. A run in which any
  destroy failed exits non-zero ([CLI/gc.md](CLI/gc.md#ah-gc-zfs-snapshots)).
- **"Children before parents" is visible in the session taxonomy, not only in the
  destroy order.** A session whose work has ended while its resources are still
  held reports the status `finished`, and only reports `reclaimed` (or an
  outcome) once they are released — see
  [Agent-Session-Supervision.md § 2.1](Agent-Session-Supervision.md). Two
  obligations follow from that, and both are enforced in
  `crates/ah-notification-routing/src/fan_out_parent.rs` rather than asked of
  each caller:
  - a parent may not reach a terminal status, or publish its one
    `session.finished`, while any child's work is still going
    (`FanOutParent::all_children_terminal`);
  - a parent's own resources may not be released while any child's are still
    held or failed to release (`FanOutParent::parent_may_be_released`), so a
    child whose destroy refused leaves the parent **non-terminal** and the
    reconciler keeps finding the parent and its closure.

  The second is what keeps a child resource from becoming an orphan: the parent
  row is the only thing that names it. A `finished` session is therefore still
  counted by the in-use guards that stop a starting point or an image artifact
  being tombstoned under a clone taken from it; `reclaimed` is not.

## 7. Local vs. cloud realization

- **Cloud resources** (VMs, instances, cloud disks) are owned by the AH server's
  team-sharded reconciler and the `instance_leases` table — see
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md).
- **Local resources** (ZFS/Btrfs/AgentHarborFS branches, FSKit mounts + attachments)
  are owned by the **local privileged daemon** (`ah-fs-snapshots-daemon`), which
  runs the same startup + periodic reconcile against local inventory
  (`zfs list`, `hdiutil info`, the mount table, the livefsd registry) and hosts
  the providers' `recover()` escalations (e.g. the gated FSKit reset). The same
  R1–R3 invariants and reaper semantics apply; only the substrate and the
  inventory command differ.
- **The daemon does not hold its PID file for the startup passes.** They do
  work per ledger row (an existence probe for every intent whose handle is
  down, a lease renewal through the privileged daemon for every live ZFS
  closure, re-establishment, reaps), each a substrate command whose latency on
  a loaded pool is far above its idle cost. Awaited before the PID file, a busy
  host with a large ledger kept its daemon unreachable for more than ten
  minutes (issue
  [2026-10-29-hot-upgrade-successor-stuck-starting](../issues/2026-10-29-hot-upgrade-successor-stuck-starting.org)).
  The daemon therefore starts them in a background task as it starts and
  publishes its PID file without waiting; the order inside that task is
  unchanged (startup re-establishment, startup reconcile, cleanup-candidate
  publish, then the background full pass and the periodic loop), so the passes
  never overlap one another. Serving meanwhile is safe for the same reason the
  periodic pass may run while the daemon serves: a new launch commits its own
  intent first, a resumed session re-mounts its branch on demand, and nothing
  is reaped without the ledger and inventory evidence the pass collects. The
  startup passes still run against the **ledger-scoped** inventory described
  in §4: for ZFS, one `zfs list` naming the active intents' datasets and
  snapshots instead of a whole-pool enumeration. A named target that does not
  exist is the normal answer (`zfs list` exits non-zero and still prints the
  rows that do exist); only a real control-plane diagnostic fails the query.
  The first **full** enumeration follows the startup passes in the same
  background task.

### Hosted ledger ownership

A hosted server keeps the write-ahead ledger (`resource_branches` and
`resource_intents`) in the shared PostgreSQL database. Every row there names
the organization that owns it:

- **Both relations carry a nullable `owner_org_id`.** A NULL owner means a
  local daemon, CLI or deployment-level row. Hosted serving always writes the
  requesting org, inside that org's signed transaction. It never writes NULL.
  The REST branch ledger (`TenantResourceIntentStore`) and the supervision
  continuation's resource plan (`SessionObligationStore`) both follow this.
- **Both are under forced row-level security on `owner_org_id`**
  ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry)). A NULL-owner
  row matches no signed org, so no request can see or change a local or
  deployment row, or another org's row.
- **A branch is only ever attached to by its owner.** `ensure_branch` refreshes
  `last_seen` only on a branch the caller already owns, and refuses a foreign
  or NULL-owner one. `commit_intent` attaches an intent only to the caller's
  own branch. The continuation admission checks ownership inside its
  transaction and rolls back on a foreign branch.
- **The request role cannot delete a branch.** Every intent references its
  branch with `ON DELETE CASCADE`, and a cascade runs as the table owner,
  around the intents' own row security. So the request role holds SELECT and
  INSERT on `resource_branches` plus UPDATE of `last_seen` only. On
  `resource_intents` it holds SELECT, INSERT and UPDATE; intents are advanced
  to `terminated`, never deleted.

The deployment-wide reconciler and reaper (§4) run only in the local daemon, on
its SQLite database. **No hosted reaper exists yet**, so no worker principal
holds authority on either relation. Until one ships, an obligation left by a
crashed hosted request is reconciled only when its org acts on it again. A
hosted reaper needs its own worker principal and a scoped policy (tracked in
[Hosted-Tenant-Isolation.milestones.org](../milestones/Hosted-Tenant-Isolation.milestones.org)).
Organization deletion must clear the org's `resource_branches` rows before the
org row, and their intents go with them by cascade. Neither `owner_org_id`
foreign key has an `ON DELETE` action. Because the request role cannot delete
a branch, deletion goes through one SECURITY DEFINER function,
`org_resource_ledger_clear(p_clear)`, owned by the platform schema owner and
executable only by the request role inside the org's signed transaction:

- it locks the org's branches (`FOR UPDATE`, which a new intent's foreign-key
  check waits on) and counts the **blocking** intents: every intent of the org
  that is not `terminated`, and every intent on one of the org's branches that
  is not `terminated` or that another owner holds (another org, or a NULL-owner
  row). Its owner sees the latter through a SELECT-only policy on
  `resource_intents` scoped to the signed org's own branches;
- only with `p_clear` and nothing blocking does it delete the org's branches;
  the cascade then removes the org's own terminated intents and nothing else.

Organization deletion asks it first without clearing, before billing closes,
and holds the job while anything blocks, so no resource the org may still hold
outlives its billing unnoticed; it clears during the purge. The owner holds
exactly SELECT, DELETE and `UPDATE (last_seen)` on `resource_branches` and
SELECT on `resource_intents` for this, converged by `ah-migrate` and checked at
hosted boot
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#security-definer-resolvers)).

### The ledger on a single-owner PostgreSQL hub

A hub whose state is in PostgreSQL (the daemon's single-owner PostgreSQL mode,
[Auto-Daemonization.md](Auto-Daemonization.md)) is not a hosted server. Its
ledger names the datasets, branches and workspaces on the host's own disks, so
it stays in the host's `daemon.sqlite`, the database the daemon's reconciler
and reaper read (§4):

- Every writer on the host records there: the snapshot service, the resume
  machinery and the REST server's `POST /branches`, `DELETE /branches/{id}`
  and session snapshot intents. The daemon gives its REST server that file as
  the host's ledger. The REST server's own database, the hub's, never holds a
  `resource_intents` or `resource_branches` row.
- A single-owner PostgreSQL REST server given no host ledger refuses those
  writes before anything is allocated. It never falls back to the hub's
  database: a configuration that left out the host ledger would otherwise
  put the intents where the reconciler never looks, with nothing to show it.
- A REST server whose own database is SQLite (a SQLite host, a standalone
  server, tests) keeps its ledger in that database. A hosted server keeps it
  in PostgreSQL as described above.

## 8. Actor liveness, fencing, and split-brain-safe restart

The reaper (§4) handles resources whose owner is _gone_. This section handles
the harder live case: an agent that has crashed — or only _appears_ to have
crashed — must be restarted or resumed (recreating its VM if necessary) **without
ever running two instances that mutate the same branch**. The restart decision is
driven by the server's periodic health checks, and the central hazard is
**split-brain**: presuming a live-but-unreachable agent dead and launching a
replacement, so two agents concurrently push to the branch's git remote,
interleave writes to a shared workspace, publish duplicate results, or corrupt a
snapshot.

- **8.1 Health-check semantics: unreachable ≠ dead.** Liveness is judged by the
  _one canonical executor-liveness policy_ (heartbeats + the `reattach_window`;
  [Executor-Enrollment.md](Executor-Enrollment.md),
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md) §6). A
  missed heartbeat is **suspect**, not **dead** — a partition, a paused VM, an
  NTP correction, or a GC pause silences a perfectly healthy agent. A restart is
  **never** authorized on "unreachable" alone.

- **8.2 Fence before replace (the session execution epoch).** Each session
  carries a monotonic **execution epoch** — the agent-level analogue of the
  shard epoch in [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)
  §4. Every _authoritative side effect_ an agent performs through AH (publishing
  a result/commit, taking a branch snapshot, pushing to the canonical git
  remote, writing the session's durable outputs) flows through an AH-mediated
  sink that stamps and checks the epoch and **commits an effect only if its
  epoch is the session's current epoch**, compared in the same transaction or
  conditional write that commits the effect against the authority's current
  value, not against the highest epoch the sink has seen
  ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §4 step 5: only
  the current claim and epoch may publish). Restarting
  begins by **bumping the epoch**; the old instance, even if alive, becomes a
  no-op at every sink — its work is harmless.

- **8.3 STONITH the substrate before spawning a replacement.** Token-fencing
  neutralizes a zombie at AH sinks, but a zombie can still corrupt _shared
  mutable substrate it holds directly_ (a shared writable mount, a synced
  follower working tree). So the strong fence removes the actor: **terminate/stop
  the VM (or kill the local process tree/sandbox) through the idempotent
  operations ledger and confirm it gone before launching the replacement.** The
  substrate control plane (cloud API / kernel) is the arbiter — never the agent's
  own cooperation. Order: bump epoch → issue idempotent terminate → confirm
  terminated → launch replacement.

  **Which instance is the stale one (substrate birth identity).** _Operator
  decision 2026-12-09; this text is pending the operator's review of this
  edit._ This is an authoritative requirement for every substrate STONITH:
  - **Outcome.** The stale instance is the one under the lease's recorded id
    that carries the stale lease's own R3 owning-lease tag (`ah-lease-id`).
    The terminate acts only on that instance, and the confirmation that the
    stale instance is gone holds when no instance under the id carries that
    tag. An instance under the same id without that tag, or with another
    lease's, is not the stale one: it is never terminated by this fence, and
    its presence does not keep the stale instance from counting as absent.
  - **Known limit (accepted).** GCE and Incus delete an instance by name with
    no precondition, so between the tag check and the delete another instance
    can take the name and be deleted in the stale one's place. The fence
    re-reads the instance's tag immediately before the delete and again after
    it, and records both readings with the outcome; the window that remains is
    accepted by the operator's decision of 2026-12-09.
  - **Untagged instance.** _Proposal, pending the operator's decision:_ an
    instance created before R3 tagging carries no owning-lease tag, so it can
    be neither confirmed as the stale one nor told apart from a newcomer. The
    fence does not terminate it and does not count the stale instance absent
    while it is there: the replacement stays blocked (rule 8.6), and the
    instance is reported to the operator as unverifiable, as R3 treats an
    unassignable resource.
  - **Rationale.** Where an instance's id is its name, an id alone cannot tell
    the stale instance from a recreation that reused it, and the lease tag is
    already written on every create.
  - **Observation.** Satisfaction is observed when a recreated instance that
    takes the stale one's id under another lease survives the fence while the
    stale one is confirmed gone, on the stateful simulator keyed by name and on
    Incus.

- **8.4 Resume from a fenced snapshot, not from live state.** The replacement
  resumes the branch from its **last fenced snapshot**
  ([Session-Leadership-Migration.md](Session-Leadership-Migration.md)) plus the
  persisted agent/session state — not from the mutable working set a zombie might
  still be touching. Post-fence writes by a zombie are **discarded, not merged**.
  This is what makes resume safe even in the window before STONITH confirms
  death, and it is why 8.2 + 8.4 together permit progress without waiting
  indefinitely for a partition to heal.

- **8.5 VM recreation is ordinary R1–R3.** If health checks show the VM itself
  gone/unhealthy (not just the agent), recreation runs through the lease/intent
  machinery: drive the session's instance lease to `terminated` (STONITH),
  provision a fresh instance (persist-intent-before-allocate, idempotent create,
  `ah-owner`/branch tags), enroll, and resume the agent from the fenced snapshot
  under the bumped epoch.

- **8.6 Never a naked replacement (the hard rule).** No second instance is
  launched until **either** (a) the substrate confirms the first is gone, **or**
  (b) the epoch fence provably rejects the first's outputs **and** the resume is
  from a fenced snapshot so it cannot corrupt shared mutable state. (b) holds only
  when every effect the first instance can make passes an AH sink: if it holds a
  writable shared mount or a credential that reaches a canonical remote
  directly, that credential is revoked (and the revocation confirmed) before the
  replacement launches, or (a) is required. "Looks
  unreachable" authorizes fencing + STONITH; it never authorizes a bare spawn.

## 9. Server-crash recovery (the non-cooperative handoff)

A hot upgrade is the _cooperative_ case of crash recovery: the outgoing replica
publishes a successor and extends the salvage window so in-flight sessions ride
through untouched (Durable §6, [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md)).
The **non-cooperative** case — a replica that crashes without publishing a
successor or extending the window — uses the **same mechanism at the default
salvage window**, so crash and upgrade differ only in latency and setting, not in
kind:

- The crashed owner's shard lease `lease_deadline` **expires in database time**;
  a peer claims the shard leaderlessly (`FOR UPDATE SKIP LOCKED`) and **bumps the
  epoch**, then runs the startup reconcile/salvage pass for that shard.
- The revived crashed server is **fenced**: its now-stale epoch is rejected by
  executor-side and session-sink epoch validation (§8.2, Durable §4), so it
  cannot resume acting as owner — no server-level split-brain.
- In-flight `creating` operations the crash left behind are resolved via the
  operations ledger's `uncertain` path (adopt-by-tag, never a blind re-create).
- Session agents on the crashed server are **salvaged, not reaped**, if they
  re-heartbeat/reconnect to the new owner within the salvage window (which is ≥
  `reattach_window`); the new owner re-adopts their leases. Agents still
  unreachable past the window are recovered via §8 (fence → STONITH → resume).

The only differences from the cooperative path are **latency** (waiting for lease
expiry instead of an immediate handoff) and the **absence of a pre-published
successor** — so the new owner must rebuild all in-flight state from the durable
ledger + substrate inventory alone, which R1–R3 guarantee is sufficient.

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
- [AgentHarborFS/FsKit-Resource-Management.md](AgentHarborFS/FsKit-Resource-Management.md) —
  the concrete macOS FSKit provider (disk-image attachments, livefsd mount
  registrations, `fskitd` reset).
- [AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md](AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md)
  — AgentHarborFS backing storage, resource pooling, and mount lifecycle.
- [FS-Snapshots/FS-Snapshots-Overview.md](FS-Snapshots/FS-Snapshots-Overview.md)
  — ZFS/Btrfs snapshot + clone resources and `ah gc`.
- [AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md](AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md)
  — branch/snapshot semantics.
- [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) — the tagged `list` +
  idempotency-token adapter contract cloud providers implement.
- [Daemon-Hot-Upgrades.md](Daemon-Hot-Upgrades.md) — the cooperative
  salvage-window handoff that §9's non-cooperative crash recovery is the
  counterpart of.
- [Session-Leadership-Migration.md](Session-Leadership-Migration.md) — the fenced
  snapshot that §8.4 resumes an agent from.
- [Executor-Enrollment.md](Executor-Enrollment.md) — the canonical
  executor-liveness policy (`reattach_window`) §8.1 and §9 share.
- [Notification-Routing.md](Notification-Routing.md) — the inbox + the
  level-triggered, actionable notification (`ResourceCleanupSuggested`) §6
  surfaces cleanup candidates through.
- Plan: [Task-Resource-Management.milestones.org](../milestones/Task-Resource-Management.milestones.org)
  — the milestone campaign implementing this model for local providers.
