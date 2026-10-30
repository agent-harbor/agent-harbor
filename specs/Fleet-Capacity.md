---
status: Draft
last_updated: 2026-10-21
---

# Fleet Capacity

> **Status:** ☐ Proposed, 2026-10-21. Nothing here is implemented. Executors already
> report `load` and `free_slots` in their heartbeat
> (`ah_connectivity::control_messages::Heartbeat`); the memory and disk figures below
> are the `ResourceUsage` block [Executor-Enrollment.md §6.7](Executor-Enrollment.md#67-scheduling-hook)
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

- Autoscaling or provisioning machines, or buying accounts. The signals recommend;
  the operator acts.
- Showing money. Quota is shown as fractions of windows and reset times, as in the
  [Account Limits Dashboard](Account-Limits-Dashboard.md), never as cost.
- Scheduling inside one executor (slots, cgroups); `free_slots` stays the
  executor's own limit.

## Signal 1: Host Room

Each executor's heartbeat carries `load` today. It is extended with the
`ResourceUsage` fields of [Executor-Enrollment.md §6.7](Executor-Enrollment.md#67-scheduling-hook)
that this signal needs: memory available, and free space on the filesystems holding
Agent Harbor's working data (workspaces, branch clones, build caches, snapshots),
with the logical core count from `Hello`. The server keeps a 15-minute load average
per executor from the heartbeats.

| Verdict   | Rule (all thresholds configurable)                                                             |
| --------- | ---------------------------------------------------------------------------------------------- |
| `room`    | 15-minute load under half the cores, more than 30% of memory available, more than 100 GiB free |
| `full`    | 15-minute load over 90% of the cores, or under 10% of memory available, or under 50 GiB free   |
| `ok`      | Neither                                                                                        |
| `unknown` | No heartbeat within the liveness window, or a heartbeat without the figures                    |

A `full` verdict caused by disk is also raised as **disk pressure** naming the
executor and the largest Agent Harbor data roots on it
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
- **Running work** — live implementation sessions.

The signal is raised when ready work stays above `backlog-threshold` (default: twice
the running work) for `backlog-window` (default 2 hours). It names the bottleneck:

| Executors   | Accounts                          | Bottleneck named                |
| ----------- | --------------------------------- | ------------------------------- |
| some `room` | some `surplus` or `ok`            | none: start more work           |
| none `room` | some `surplus`                    | compute: add executors          |
| some `room` | all `exhausted` or none `surplus` | quota: add accounts or capacity |
| none `room` | none `surplus`                    | both                            |

## Delivery

Each signal is **level-triggered** ([Notification-Routing.md → Level-triggered notifications](Notification-Routing.md#level-triggered-condition-mirrored-notifications)):
one notification per condition, keyed by a stable `correlation_id`
(`capacity:room:<executor>`, `capacity:surplus:<account>`, `capacity:backlog:<scope>`),
updated in place while it holds and retracted when it clears.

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
  The three capacity signals: one row per executor (cores, 15-minute load,
  memory available, free space, sessions, verdict), one row per account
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
- WebUI: a Capacity panel on the dashboard beside the [managers strip](WebUI-PRD.md#managers-strip),
  one chip per executor and account coloured by verdict.

Visibility follows `ah executor list`: a caller sees the executors and accounts it
may enumerate. The fleet manager's envelope includes all of the operator's.

## Configuration

| Key                                | Default  | Purpose                                          |
| ---------------------------------- | -------- | ------------------------------------------------ |
| `fleet.capacity.room-load`         | `0.5`    | Load per core under which an executor has room   |
| `fleet.capacity.full-load`         | `0.9`    | Load per core over which it is full              |
| `fleet.capacity.room-memory`       | `0.3`    | Available memory fraction for room               |
| `fleet.capacity.full-memory`       | `0.1`    | Available memory fraction under which it is full |
| `fleet.capacity.room-disk`         | `100GiB` | Free space for room                              |
| `fleet.capacity.full-disk`         | `50GiB`  | Free space under which it is full                |
| `fleet.capacity.surplus-threshold` | `0.3`    | Projected unused window fraction for surplus     |
| `fleet.capacity.surplus-horizon`   | `48h`    | Only windows resetting within this count         |
| `fleet.capacity.backlog-threshold` | `2.0`    | Ready work per running session that is pressure  |
| `fleet.capacity.backlog-window`    | `2h`     | How long pressure must hold                      |

## Testing Strategy

Per [Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md):

- **Verdicts.** Table-driven unit tests of the three verdict functions over
  synthetic heartbeats and windows, at every threshold boundary, with a test clock.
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
