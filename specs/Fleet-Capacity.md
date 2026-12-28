---
status: Draft
last_updated: 2026-12-27
---

# Fleet Capacity

> **Status:** ☐ Proposed, 2026-10-21; host room revised 2026-11-09 to the
> operator's CPU-headroom decision of 2026-11-06, and amended 2026-12-27 after
> the review the operator asked for on 2026-11-16 (the five rules under
> [Amendments of the review](#amendments-of-the-review); approved by policy
> 2026-12-27). Nothing here is implemented.
> Executors already report `load` and `free_slots` in their heartbeat
> (`ah_connectivity::control_messages::Heartbeat`); the CPU counters, memory and
> disk figures below are the `ResourceUsage` block
> [Executor-Enrollment.md §6.7](Executor-Enrollment.md#67-scheduling-hook)
> specifies and the heartbeat does not carry yet. Account windows come from the
> [Account Limits Dashboard](Account-Limits-Dashboard.md) store (AL1-AL21, planned).

## Summary

An operator's fleet has two consumable resources: **compute** on the executors (CPU,
memory, disk) and **LLM quota** on the accounts. Work waits on whichever runs out
first, and quota left unused when its window resets is lost. This spec defines three
signals that tell the [fleet manager](Manager-Agent.md#the-fleet-manager) — and the
operator — where more work fits and what to grow:

1. **Host room** — which executors have spare CPU, memory and disk.
2. **Token surplus** — which accounts will reset with quota unused, and which are
   exhausted.
3. **Backlog pressure** — how much ready work waits, and which resource is the
   bottleneck.

It also makes placement prefer executors with room, and requires an account's quota
to be known before work is steered to it.

## Goals

- Tell the fleet manager, as events rather than by polling, when more work can start
  and where.
- Never steer work to an executor that is full or an account that is exhausted
  because nobody looked.
- When the backlog outgrows the fleet, name the resource to grow.

## Non-Goals

- Acting on the signals. This spec only signals. Comparing the three resources,
  the remedies that add accounts, rent, buy or enroll executors and grow the
  backlog, and the economics of buying, renting and retiring capacity are the
  [Fleet Balance](Fleet-Balance/Fleet-Balance.md) suite (FBAL-AREQ1 to
  FBAL-AREQ6, operator, 2026-11-09).
- Measuring the operator. The fourth capacity the balance compares, operator
  capacity (proposed 2026-11-24), has its signals and verdict in
  [Operator-Capacity.md](Fleet-Balance/Operator-Capacity.md), not here: this
  spec's signals describe machines, quota and work.
- Showing money. Quota is shown as fractions of windows and reset times, as in the
  [Account Limits Dashboard](Account-Limits-Dashboard.md), never as cost, on
  every surface of these signals. What the fleet costs, from the prices the
  operator pays, is shown by [fleet economics](Fleet-Balance/Fleet-Economics.md),
  and offer prices only where the operator decides on them
  ([Remedies.md → Prices](Fleet-Balance/Remedies.md#prices)).
- Scheduling inside one executor (slots, cgroups); `free_slots` stays the
  executor's own limit.

## Signal 1: Host Room

This signal is the one definition of whether an executor can take more work.
Every other judgement of host capacity reads it: placement (below), the
[balance model](Fleet-Balance/Balance-Model.md#compute-supply-c) and the fix-now
[capacity oracle](Agentic-Issue-Tracking.md#the-capacity-oracle).

**No session cap.** How many sessions an executor runs never refuses work by
itself. Room is decided by what the host's resources show. `free_slots` is
reported only when the executor's owner has configured a cap, and then it bounds
placement in addition to the verdict.

The owner writes the cap as [`enrollment.max-sessions`](Configuration.md) in the
host's own configuration. It counts the sessions of every server the executor is
enrolled with. An executor at its cap gets no new session, whatever its verdict,
not even when no other executor satisfies the requirements; the launch then fails
as it does when no executor satisfies them, and says that the matching executors
are at their session cap. Running sessions are not stopped. The executor refuses a
launch beyond the cap itself, so a server acting on an old heartbeat cannot exceed
it. The heartbeat carries the cap in a field of its own. Without that field the
server treats `free_slots` as not reported, whatever number it holds. (approved by
policy: design-principles.md § How Principles Are Used Across the Lifecycle
(07d76dbe), principles council 2026-12-27, q-20261224T181006-1439d7)

**Measures.** The heartbeat carries cumulative counters
([Executor-Enrollment.md §6.7](Executor-Enrollment.md#67-scheduling-hook)), and
the server derives from them, over the **long window** `fleet.capacity.window`
(default 6 hours) and the **short window** `fleet.capacity.full-window` (default 15
minutes):

| Measure        | Definition                                                                                                                                          |
| -------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cpu_headroom` | The share of the window during which the host's cores were **not** all saturated (all cores at least 95% busy over a one-second sample)             |
| `busy_cores`   | The mean number of busy cores over the window                                                                                                       |
| `cpu_pressure` | The share of the window in which runnable tasks waited for a CPU (Linux PSI `cpu some`), measured in the cgroup the sessions run in, else host-wide |
| `io_pressure`  | The same for I/O (PSI `io some`)                                                                                                                    |
| `memory`       | Available memory as a share of total, from the latest heartbeat                                                                                     |
| `disk`         | Free space on the filesystems holding Agent Harbor's working data (workspaces, branch clones, build caches, snapshots)                              |

Headroom and busy cores come from busy and idle CPU time, which Linux, macOS and
Windows all report. Pressure exists only on Linux. Elsewhere the pressure terms
are absent and the verdict uses the other measures.

| Verdict   | Rule (all thresholds configurable)                                                                                                                                                                                                                                                                      |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `full`    | Over the short window: `cpu_headroom` under 0.30, or `cpu_pressure` over 0.25 where it counts (below), or `io_pressure` over 0.10. Or, now: available memory under 10% or under 4 GiB (macOS: the system's memory-pressure level is critical), or free space under the executor's `full` floor (50 GiB) |
| `room`    | Not `full`, no CPU or I/O rule of `full` met over the long window either, more than 30% of memory available (macOS: the memory-pressure level is normal), and free space over the executor's `room` floor (100 GiB)                                                                                     |
| `ok`      | Neither                                                                                                                                                                                                                                                                                                 |
| `unknown` | No heartbeat within the liveness window, or the counters cover less than half the short window and the fallback below has no answer either                                                                                                                                                              |

<a id="amendments-of-the-review"></a>

**Amendments of the review** (approved by policy: design-principles.md § How
Principles Are Used Across the Lifecycle, principles council 2026-12-27,
q-20261224T135958-a40da2):

- **CPU pressure counts only when the cores are busy too.** PSI `cpu some` rises
  as soon as one task waits, so work pinned to a few cores reads as pressure on an
  idle host: one host read 0.35 with a headroom of 1.00. `cpu_pressure` therefore
  counts toward `full` only while `cpu_headroom` is under
  `fleet.capacity.pressure-headroom` (default 0.50). Where the sessions' cgroup has
  a CPU quota, the host's headroom says nothing about the quota, so the cgroup's PSI
  `cpu full` (the share of the time in which all its tasks waited) is compared with
  the same threshold instead, whatever the headroom.
- **Two windows.** A host that has been saturated for ten minutes must stop
  attracting work now, and a 6-hour mean hides it. The short window makes an
  executor `full`; `room` needs the long window to be clear as well, so an executor
  leaving `full` is `ok` first and does not alternate between `full` and `room`.
  An executor whose counters cover less than half the long window is no better
  than `ok`.
- **macOS memory.** macOS keeps memory filled with cached and compressed pages, so
  the available share misreads it. The executor reports the system's own
  memory-pressure level (`kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning,
  4 critical) and the verdict uses that in place of the shares and the GiB floor.
- **An absolute memory floor.** On a small host 10% of memory is less than one
  session needs, so under `fleet.capacity.full-memory-floor` (default 4 GiB)
  available the executor is `full` whatever the share.
- **Disk floors per executor.** One pair of floors does not fit a laptop and a
  build server. `[fleet.capacity.executors.<name>]` sets `room-disk` and `full-disk`
  for one executor; the fleet-wide keys are the defaults.

**Fallback.** An executor that does not yet send the CPU counters, or whose
counters cover less than half the short window, is judged on its load average instead.
It is `full` when the minimum of its 1-minute load over the last hour exceeds its
core count, and otherwise no better than `ok`. The verdict records its source
(`cpu_source: headroom | load`). Load average is only a fallback because on
Linux it also counts tasks blocked on I/O and tasks throttled by cgroup CPU
limits, so it reports a host full when its cores are not.

**Reading the counters.** A measure is the sum of a counter's increments over
consecutive heartbeats inside the window, divided by the wall time those pairs
span, which is the counter's coverage. A pair in which a counter went down (the
executor restarted) adds nothing, so a restart costs one heartbeat interval of
coverage. The disk measure is the least free space among the reported data
roots. A host that reports no memory or no disk figure is not `full` for that
reason and is not `room` either. The load fallback has an answer when at least
one heartbeat of the last hour carries a load average and the host's core count
is known. Heartbeats are placed in the window by the server's receive time, never
by the executor's clock. The server keeps the counters in memory: they survive an
executor's reconnect but not the server's own restart, after which the verdict
falls back to load until the counters cover half the short window again.
(approved by policy: design-principles.md § How Principles Are Used Across the
Lifecycle (07d76dbe), principles council 2026-12-27, q-20261224T150116-05f9e7)

A `full` verdict caused by disk is also raised as **disk pressure** naming the
executor and the largest Agent Harbor data roots on it, by kind and size and
never by path (approved by policy: design-principles.md § How Principles Are Used
Across the Lifecycle (07d76dbe), principles council 2026-12-27,
q-20261224T142716-5415e2)
([Task-Resource-Management.md](Task-Resource-Management.md) owns what may be
reclaimed), because it is the most common fleet-wide problem and its fix is a
cleanup, not more work elsewhere.

### Placement prefers room

When the server places a session among the executors that satisfy its requirements
([Task-Orchestration-SDK.md → Requirements, not resources](Task-Orchestration-SDK.md#requirements-not-resources)),
it orders the candidates `room`, `ok`, `unknown`, `full`, keeping the existing
preference for the executor the task already runs on within the same verdict. A
`full` executor is chosen only when it is the only one that satisfies the
requirements, and the placement says so in the session's events. The Manager still
learns nothing about which executors exist.

## Signal 2: Token Surplus

For every account, from its limit windows (the store of the
[Account Limits Dashboard](Account-Limits-Dashboard.md#data-model)):

- `used` — the window's utilization, 0 to 1;
- `resets_in` — time to the window's reset;
- `burn` — the account's observed consumption rate over the last hour, in window
  fractions per hour.

The projected unused quota at reset is `1 − used − burn × resets_in`, floored at 0.

| Verdict     | Rule                                                                                                                             |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `surplus`   | Projected unused at least `surplus-threshold` (default 0.3) of the window, and the reset within `surplus-horizon` (default 48 h) |
| `exhausted` | The window is at its cap; carries the reset time                                                                                 |
| `ok`        | Neither                                                                                                                          |
| `unknown`   | No observation fresher than the window's staleness rule                                                                          |

An account's verdict is its most constrained window's: an account with weekly
surplus but a capped 5-hour window is `exhausted` until that window resets.

### Know the quota before using it

Agent CLIs do not report remaining quota, and an idle account is not an account with
quota left: in field use, work steered to an idle host hit its account's weekly
limit at once. So before the fleet manager or a placement steers new work to an
account whose verdict is `unknown`, the account is **probed**: the cheapest collector
that can answer runs once
([Account-Limits-Dashboard.md → Collectors](Account-Limits-Dashboard.md#collectors)),
falling back to one minimal request through the LLM proxy whose limit headers are
recorded. A probe that cannot run leaves the account `unknown`, and the fleet manager
says so instead of assuming quota.

## Signal 3: Backlog Pressure

- **Ready work** — milestones, across the plans the fleet manager oversees, whose
  `:depends_on:` are complete, whose status is `planned`, `in_progress` or
  `partially_completed`, and that no live session is working on; plus initiatives
  whose plan is approved and has no `:manager:`.

  _Decided by the operator 2026-11-27 (Fleet-Balance FBAL-M2):_ ready work is
  read from the daemon's in-memory index of the workspace's issues and
  milestones files
  ([Agentic-Issue-Tracking.md → The Daemon's In-Memory Index](Agentic-Issue-Tracking.md#the-daemons-in-memory-index)),
  which already parses every `milestones/**/*.milestones.org` and `issues/*.org`
  of a checkout the server hosts. A server that hosts no checkout has no
  ready-work source, and the balance snapshot reports its backlog as
  unknown (`unknown.backlog`), never as zero
  ([Balance-Model.md → Backlog supply `B`](Fleet-Balance/Balance-Model.md#backlog-supply-b)). The host
  measures of Signal 1 remain a follow-up; until they exist, every executor's
  host-room verdict is `unknown`.

- **Running work** — live implementation sessions.

The signal is raised when ready work stays above `backlog-threshold` (default: twice
the running work) for `backlog-window` (default 2 hours). It names the bottleneck:

| Executors   | Accounts                          | Bottleneck named                |
| ----------- | --------------------------------- | ------------------------------- |
| some `room` | some `surplus` or `ok`            | none: start more work           |
| none `room` | some `surplus`                    | compute: add executors          |
| some `room` | all `exhausted` or none `surplus` | quota: add accounts or capacity |
| none `room` | none `surplus`                    | both                            |

This signal covers only too much ready work. The opposite case, quota and
executors idle for lack of ready work, is a backlog deficit in the
[balance model](Fleet-Balance/Balance-Model.md#deficits), which compares the
three resources, and (proposed 2026-11-24) operator capacity, in one unit for
each capacity pool.

## Delivery

Each signal is **level-triggered** ([Notification-Routing.md → Level-triggered notifications](Notification-Routing.md#level-triggered-condition-mirrored-notifications)):
one notification per condition, keyed by a stable `correlation_id`
(`capacity:room:<executor>`, `capacity:disk:<executor>` for disk pressure,
`capacity:surplus:<account>`, `capacity:backlog:<scope>`),
updated in place while it holds and retracted when it clears. The server evaluates
`room` and disk pressure with each fleet balance sample. An executor that goes
offline is neither `room` nor `full` any more, so its notifications are retracted.
Disk pressure has urgency `High`, `room` has `Low`. A disk-pressure notification
starts when free space falls under the executor's `full` floor and clears only
above 1.2 times that (60 GiB by default), or above its `room` floor if that is
less, so that free space moving across one threshold does not alert at every
crossing. (approved by policy: design-principles.md § How Principles Are Used
Across the Lifecycle (07d76dbe), principles council 2026-12-27,
q-20261224T150116-05f9e7)

- The fleet manager is woken by a signal starting or clearing
  ([Manager-Agent.md → Triggers](Manager-Agent.md#triggers)). Signals are not
  admitted to the ordinary agent notification channel; no working agent needs them.
- The operator receives `exhausted`, disk pressure and backlog bottlenecks through
  their routes; `room` and `surplus` are informational and go to the WebUI inbox
  only, unless routed elsewhere.

## Surfaces

```text
ah fleet capacity [OPTIONS]

DESCRIPTION
  The three capacity signals: one row per executor (cores, CPU headroom,
  busy cores, CPU and I/O pressure, memory available, free space, sessions,
  verdict and its CPU source), one row per account
  (window, used, resets in, projected unused, verdict), and the backlog line
  (ready, running, bottleneck).

OPTIONS
  --executors            Only the executor rows
  --accounts             Only the account rows
  --probe                Probe every `unknown` account first
  --json                 Machine-readable output
  --server <NAME|URL>    Target server
```

- REST: `GET /api/v1/fleet/capacity`, and a `capacity` SSE event on each verdict
  change.

  The body is `at` and `executors`: one row per executor with the measures above,
  `full_causes` (why it is `full`) and `offline`, the part of `unknown` that has
  no heartbeat within the liveness window, as a value of its own. A measure the
  executor did not report is `null`, and no directory is named. It is computed
  with each [balance](Fleet-Balance/Balance-Model.md#interfaces) sample, and has
  that resource's authentication, `403` and `501`. The event is sent on
  `GET /api/v1/fleet/events` with the same body, when a verdict changes or an
  executor appears or disappears, not when a measure moves; the tray's stream does
  not carry it. Until the account and backlog rows are served, `ah fleet capacity`
  prints the executor rows only, and has no `--accounts` or `--probe`. It picks
  its server and exits as [`ah fleet balance`](CLI/fleet.md#ah-fleet-balance)
  does. (approved by policy: design-principles.md § How Principles Are Used Across
  the Lifecycle (07d76dbe), principles council 2026-12-27,
  q-20261224T150116-05f9e7)

- WebUI: a Capacity panel on the dashboard beside the [managers strip](WebUI-PRD.md#managers-strip),
  one chip per executor and account coloured by verdict.

Visibility follows `ah executor list`: a caller sees the executors and accounts it
may enumerate. The fleet manager's envelope includes all of the operator's.

## Configuration

| Key                                | Default  | Purpose                                                        |
| ---------------------------------- | -------- | -------------------------------------------------------------- |
| `fleet.capacity.window`            | `6h`     | Long window of the CPU and I/O measures; `room` needs it clear |
| `fleet.capacity.full-window`       | `15m`    | Short window over which an executor becomes full               |
| `fleet.capacity.pressure-headroom` | `0.50`   | CPU pressure counts only with headroom under this              |
| `fleet.capacity.full-memory-floor` | `4GiB`   | Available memory under which it is full, whatever the share    |
| `fleet.capacity.executors.<name>`  | none     | `room-disk` and `full-disk` of one executor                    |
| `fleet.capacity.min-headroom`      | `0.30`   | CPU headroom under which an executor is full                   |
| `fleet.capacity.max-cpu-pressure`  | `0.25`   | CPU pressure over which it is full                             |
| `fleet.capacity.max-io-pressure`   | `0.10`   | I/O pressure over which it is full                             |
| `fleet.capacity.room-memory`       | `0.3`    | Available memory fraction for room                             |
| `fleet.capacity.full-memory`       | `0.1`    | Available memory fraction under which it is full               |
| `fleet.capacity.room-disk`         | `100GiB` | Free space for room                                            |
| `fleet.capacity.full-disk`         | `50GiB`  | Free space under which it is full                              |
| `fleet.capacity.surplus-threshold` | `0.3`    | Projected unused window fraction for surplus                   |
| `fleet.capacity.surplus-horizon`   | `48h`    | Only windows resetting within this count                       |
| `fleet.capacity.backlog-threshold` | `2.0`    | Ready work per running session that is pressure                |
| `fleet.capacity.backlog-window`    | `2h`     | How long pressure must hold                                    |

## Testing Strategy

Per [Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md):

- **Verdicts.** Table-driven unit tests of the three verdict functions over
  synthetic heartbeats and windows, at every threshold boundary, with a test clock.
- **Headroom over load.** A host whose load is ten times its cores while it was
  saturated 7% of the window, with low pressure, has room. A host whose cores
  were all busy for the whole window is full whatever its load. An executor
  without CPU counters takes the load fallback and never reaches `room`. Many
  sessions on a host with headroom do not refuse placement unless `free_slots`
  is configured.
- **Pressure needs busy cores.** Pressure 0.35 with headroom 1.00 is not `full`;
  with headroom 0.40 it is. A sessions' cgroup at its CPU quota on an idle host is
  `full` through PSI `cpu full`.
- **Two windows.** Fifteen saturated minutes after six idle hours are `full`. An
  executor whose short window is clear and whose long window is not is `ok`.
- **Memory and disk.** 3 GiB available of 16 GiB is `full`. A macOS executor with
  5% available and a normal pressure level has room; at the critical level it is
  `full`. An executor's own disk floors replace the fleet's.
- **Heartbeat to verdict.** A real executor daemon connected to a test hub, with its
  resource probe pointed at fixture values, asserting the REST verdict and the SSE
  event; a twin with a stale heartbeat asserting `unknown`.
- **Placement.** Two enrolled test executors satisfying the same requirements, one
  reporting `full`: a sub-session lands on the other; with only the full one
  eligible it lands there and the event says so.
- **Probe.** An `unknown` account behind the LLM API proxy scenario mock: steering
  work to it first runs one probe whose limit headers reach the store.
- **Delivery.** A signal starting and clearing produces one notification updated in
  place and then retracted, and wakes the fleet manager once each time.

## Cross-references

- [Manager Agent → The fleet manager](Manager-Agent.md#the-fleet-manager)
- [Account Limits Dashboard](Account-Limits-Dashboard.md)
- [Executor Enrollment §6.7](Executor-Enrollment.md#67-scheduling-hook)
- [Task-Orchestration SDK → Requirements, not resources](Task-Orchestration-SDK.md#requirements-not-resources)
- [Task & Branch Resource Management](Task-Resource-Management.md)
- [Notification Routing](Notification-Routing.md)
