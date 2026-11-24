---
status: Draft
last_updated: 2026-11-19
---

# Balance Model

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ1](Fleet-Balance.md#fbal-areq1-the-balance-of-inference-compute-and-backlog-is-measured-and-shown).
> Part of the [Fleet Balance](Fleet-Balance.md) suite.

## Summary

The balance model expresses inference, compute and backlog in one unit,
**sustainable sessions**, for each capacity pool. The smallest of the three is the
fleet's throughput in that pool. The resource that supplies it is the **binding
resource**, and the difference to the others is their slack. The model is a
pure function of the verdicts and measurements
[Fleet-Capacity.md](../Fleet-Capacity.md) already defines, plus two measured
footprints. It holds no state except the [balance history](#balance-history).

## Capacity pools

Work is not fungible across executors. A milestone that `:requires:` macOS can
only use macOS executors, so a large backlog of macOS work next to idle Linux
hosts is a macOS compute deficit, not a fleet in balance. A **capacity pool** is
one requirement class: an `os` family and architecture plus any capability the
work requires
([Task-Orchestration-SDK.md → Requirements, not resources](../Task-Orchestration-SDK.md#requirements-not-resources)).

- Each ready work item belongs to the pool of its requirements. Work without
  requirements belongs to the pool `any`.
- An executor counts in every pool whose requirements it satisfies. Its spare
  capacity is split across pools in proportion to their ready work, so one host
  is never counted twice towards the fleet total.
- Inference is fleet-wide. An account serves a session whatever executor the
  session runs on
  ([Remote-LLM-Proxy.md](../Remote-LLM-Proxy.md)). Inference supply is therefore
  computed once, and each pool's share is proportional to its running and ready
  work.
- The model reports every pool that has ready work or executors, and a fleet
  total. A pool with no executors and ready work is a compute deficit of the
  whole demand.

## The common unit

A **sustainable session** is one agent session kept running for the balance
**horizon** `H` (`fleet.balance.horizon`, default `5h`). The horizon matches the
shortest common rolling window, so the model answers: "how many sessions could
run continuously from now until `H` from now?"

Each supply counts the sessions already running as well as the sessions it
could add. Throughput in a pool is therefore `min(C, I, B)`, and running work
counts towards all three.

## The three supplies

### Compute supply `C`

For each executor whose host-room verdict
([Fleet-Capacity.md → Signal 1](../Fleet-Capacity.md#signal-1-host-room)) is
`room` or `ok`:

```text
spare_cpu      = max(0, cores × (1 − min_headroom) − busy_cores)
spare_sessions = min(floor(spare_cpu    / cpu_per_session),
                     floor(spare_memory / memory_per_session),
                     free_slots)                      (only when a cap is configured)
C_executor     = running_sessions + spare_sessions
```

- `busy_cores` and `min_headroom` (`fleet.capacity.min-headroom`) are Signal 1's
  measure and threshold. The model defines no CPU measure of its own: it keeps
  mean use below the share of the cores that Signal 1's headroom rule leaves
  free, and when the verdict turns `full` the executor's spare is zero whatever
  this estimate said. `spare_memory` is available memory minus the verdict's
  `full` floor. Using the floors means the model never plans an executor into
  `full`.
- `cpu_per_session` and `memory_per_session` are the executor's **measured
  footprints**: the median over its recent sessions of the busy cores and memory
  each one added (`fleet.balance.footprint-window`, default 7 days). An executor with
  fewer than 5 observed sessions uses the fleet median, and the fleet uses the
  priors `1.0` core and `4 GiB`.
- A `full` executor contributes its running sessions and no spare. An `unknown`
  executor contributes nothing and is listed under `unknown`.

### Inference supply `I`

For each account in rotation, from its limit windows
([Fleet-Capacity.md → Signal 2](../Fleet-Capacity.md#signal-2-token-surplus)):

```text
sessions_w = remaining_w / (burn_per_session_w × min(H, resets_in_w))
I_account  = min(max_concurrent_per_account, min over windows w of sessions_w)
```

- `remaining_w` is `1 − used`. `burn_per_session_w` is the median fraction of
  window `w` one session consumes per hour on this account's plan, measured from
  the LLM proxy's reconciled usage
  ([LLM-Request-Capture.md](../LLM-Request-Capture.md)) over
  `fleet.balance.footprint-window`. Without observations it uses the plan prior
  from `plan-capacity-priors.toml`
  ([Account-Limits-Dashboard.md → AL-AREQ12](../Account-Limits-Dashboard.md#al-areq12-what-each-plan-is-worth-from-the-operators-own-traffic)).
- A window that resets before the horizon ends limits only the time until its
  reset, which is why `resets_in_w` enters the formula. After the reset the
  account's capacity is unbounded until the next window binds.
- `max_concurrent_per_account` is the selection policy's per-account cap
  ([Credentials-Management.md → Multi-Account Selection Policy](../Credentials-Management.md#multi-account-selection-policy)).
- An `exhausted` account contributes nothing. An `unknown` account contributes
  nothing and is listed under `unknown`. The fleet manager probes it before
  relying on it ([Fleet-Capacity.md → Know the quota before using it](../Fleet-Capacity.md#know-the-quota-before-using-it)).

`I` is the sum over accounts. The breakdown keeps one row per account so that the
CLI and the remedies can name the accounts that matter.

### Backlog supply `B`

```text
B = running_work + ready_work
```

- `running_work` is the live implementation, fix and
  [hunting](Issue-Hunting-Campaigns.md) sessions.
- `ready_work` is [Fleet-Capacity.md → Signal 3](../Fleet-Capacity.md#signal-3-backlog-pressure)'s
  ready milestones, one session each, so a plan's contribution is the width of
  its dependency graph at its current state, plus **ready issues**: open issues
  that no session has claimed, that do not await the operator's decision,
  that are filed against a workspace the fleet manager manages, and whose
  priority is at or above `fleet.balance.issue-priority-floor` (default
  `normal`) ([Agentic-Issue-Tracking.md](../Agentic-Issue-Tracking.md)).

Work that waits on the operator is not in `B`. The model reports it separately
as **waiting on the operator**: specs awaiting approval, plans awaiting review,
initiatives without a manager, sessions blocked in the inbox, and provisional
issues that await a decision
([Issue-Hunting-Campaigns.md → Filing and confirmation](Issue-Hunting-Campaigns.md#filing-and-confirmation)). When the
backlog binds and waiting work exists, the first remedy is the operator's
attention, not more planning ([Backlog-Remedies.md → Unblock](Backlog-Remedies.md#1-unblock)).

## Binding resource and state

Per pool, with `T = min(C, I, B)`:

| State        | Rule                                                                                                                      |
| ------------ | ------------------------------------------------------------------------------------------------------------------------- |
| `balanced`   | `max(C, I, B) ≤ T × (1 + fleet.balance.tolerance)` (default 0.25): no resource has meaningful slack                       |
| `<resource>` | One resource is the strict minimum and the others exceed `T × (1 + tolerance)`. That resource is the **binding resource** |
| `<r1>+<r2>`  | Two resources are within the tolerance of `T` and the third exceeds it: both bind                                         |
| `unknown`    | More than `fleet.balance.unknown-limit` (default 30%) of the executors or accounts are `unknown`                          |

A state is reported once it has held for `fleet.balance.window` (default 30
minutes). Until then the previous state stands. This prevents a burst of
finished sessions from flipping the verdict back and forth.

## Deficits

A **deficit** is the binding resource of a pool together with its size:

```text
deficit_r = min(supply of the other two resources) − supply_r
```

The size is in sustainable sessions, the amount by which the binding resource
would have to grow before the next resource binds. Remedies are sized against
it, so a compute deficit of 3 sessions is offered a 4-core executor and not a
fleet of them ([Remedies.md → Sizing](Remedies.md#sizing)). A deficit is raised
as a level-triggered condition keyed `balance:deficit:<pool>:<resource>`
([Notification-Routing.md → Level-triggered notifications](../Notification-Routing.md#level-triggered-condition-mirrored-notifications)).

## Perishable surplus

A surplus is **perishable** when its value is lost if it goes unused.

| Surplus                | Measure                                                                                                                      |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| Quota resetting unused | Per account window, Fleet-Capacity's projected unused fraction at reset, divided by `burn_per_session_w`: session-hours lost |
| Rented compute idling  | Per rented executor, the hours it has run with no session in the last `fleet.balance.window`, projected to its auto-stop     |

Idle owned compute is reported as slack but is not perishable: its cost is the
same whether it works or not. Perishable surplus raises the urgency of whichever
remedy would use it. Quota that resets within the next 24 hours, next to a
backlog deficit, is what makes the fleet manager start a hunting campaign
without waiting for the operator
([Backlog-Remedies.md → Who acts](Backlog-Remedies.md#who-acts)).

## Executor ownership

Each executor reports an `ownership` in its enrollment:

- `owned`: the operator's own machine. This is the default.
- `managed`: rented from the Agent Harbor platform
  ([Compute-Remedies.md → Managed executors](Compute-Remedies.md#4-rent-managed-tee-executors)).
- `cloud`: provisioned through a cloud VM adapter on the operator's own cloud
  account ([Cloud-VM-Adapters.md](../Cloud-VM-Adapters.md)).

The platform sets `managed` and the adapter sets `cloud`. A user cannot claim
either for an `owned` machine. Ownership decides what counts as perishable and
which compute remedies release capacity when compute is in surplus.

## Balance history

The server samples every pool's `C`, `I`, `B`, `T`, state and waiting work once
per `fleet.balance.sample-interval` (default 5 minutes). It also records
**waste events** as they happen:

- `quota_expired`: at a window's reset, the session-hours of quota that went
  unused, measured from the last reading before the reset and not projected.
- `executor_idle`: an executor's hours with no session, tagged with its
  `ownership`.
- `backlog_starved`: hours in which the backlog bound while compute and
  inference had slack.

Samples roll up to hourly after 7 days. History is kept for
`fleet.balance.retention` (default 400 days), long enough to compare seasons and
a year of hardware use. It is the measurement behind the decision to buy, rent
or retire capacity, which [Fleet-Economics.md](Fleet-Economics.md) prices and
turns into recommendations.

## Interfaces

- **REST.** `GET /api/v1/fleet/balance` returns the current snapshot.
  `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=` returns samples and
  waste events. A `balance` SSE event on the fleet event stream fires on every
  state change and at most once per sample interval otherwise. Visibility follows
  [Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces).
- **Metrics.** Exported per [Fleet-Observability.md §5](../Fleet-Observability.md#5-metrics):
  `ah_fleet_balance_sessions{pool,resource}` (gauge),
  `ah_fleet_balance_binding{pool,resource}` (0 or 1),
  `ah_fleet_balance_waiting_on_operator{pool}` (gauge),
  `ah_fleet_quota_expired_session_hours_total{provider,plan}` (counter) and
  `ah_executor_idle_seconds_total{executor,ownership}` (counter).
- **CLI.** [CLI/fleet.md → `ah fleet balance`](../CLI/fleet.md#ah-fleet-balance).
- **History fields** `[status:proposed]` (2026-11-24): the history sample's
  `running`, `ready` and `waiting_on_operator`, its `detail=executors`
  per-executor CPU samples and the response shape are specified in
  [Fleet-Summary.md → Data sources and gaps](Fleet-Summary.md#data-sources-and-gaps)
  (G3, G4), which the summary's drill-downs read.

Snapshot shape. The JSON Schema is
[`fleet-balance-snapshot.v1.schema.json`](../Schemas/fleet-balance-snapshot.v1.schema.json);
the REST body and the `balance` event's data are both one snapshot. The
example includes the proposed additions below:

```json
{
  "at": "2026-11-09T10:15:00Z",
  "horizon_hours": 5,
  "sample_interval_seconds": 300,
  "pools": [
    {
      "pool": "any",
      "label": "Any",
      "compute": 14,
      "inference": 22,
      "backlog": 6,
      "throughput": 6,
      "state": "backlog",
      "deficit_sessions": 8,
      "waiting_on_operator": { "specs": 1, "plans": 2, "initiatives": 0, "inbox": 3, "issues": 0 },
      "unknown": { "executors": 1, "accounts": 1 }
    },
    {
      "pool": "macos-arm64",
      "label": "macOS",
      "compute": 2,
      "inference": 18.33,
      "backlog": 5,
      "throughput": 2,
      "state": "compute",
      "deficit_sessions": 3,
      "waiting_on_operator": { "specs": 0, "plans": 0, "initiatives": 0, "inbox": 0, "issues": 0 },
      "unknown": { "executors": 0, "accounts": 1 }
    }
  ],
  "total": {
    "compute": 16,
    "inference": 40.33,
    "backlog": 11,
    "throughput": 8,
    "waiting_on_operator": { "specs": 1, "plans": 2, "initiatives": 0, "inbox": 3, "issues": 0 },
    "unknown": { "executors": 1, "accounts": 1 }
  },
  "perishable": [
    {
      "kind": "quota_resetting_unused",
      "account": "acc_01H…",
      "window": "weekly",
      "session_hours": 31.5,
      "resets_at": "2026-11-10T07:00:00Z"
    }
  ],
  "fleet": {
    "machines": {
      "room": 3,
      "ok": 0,
      "full": 1,
      "unknown": 0,
      "offline": 1,
      "executors": [
        { "name": "mac-1", "status": "room" },
        { "name": "linux-1", "status": "room" },
        { "name": "linux-2", "status": "room" },
        { "name": "linux-3", "status": "full" },
        { "name": "linux-4", "status": "offline" }
      ]
    },
    "accounts": {
      "in_rotation": 7,
      "exhausted": 1,
      "soonest_reset_at": "2026-11-09T14:10:00Z",
      "needs_login": 0
    },
    "work": { "running": 8, "ready": 3, "waiting_on_operator": 6 }
  }
}
```

### Snapshot additions `[status:proposed]`

Proposed 2026-11-19 for the operator's approval together with the rest of
this file. They add what the approved [Fleet popup](Fleet-Popup.md#layout)
shows and the shape before 2026-11-19 lacked, and they settle points the text
above leaves open. The tray header's numbers and its `degraded` suffix are not
added: they stay on the tray feed, so the popup and the icon read one source
for them.

- **`sample_interval_seconds`** is `fleet.balance.sample-interval`. The popup
  shows the snapshot's age once it is older than one interval
  ([Fleet-Popup.md → Data feed](Fleet-Popup.md#data-feed)).
- **Pools.** `pool` is the pool's identifier, `any` or a name the server
  derives deterministically from the class's normalized set of required
  features, so it is the same on every server and across restarts. History
  (`?pool=`), the deficit condition key and the daemon's aggregation of
  connected servers key on it. Clients compare and link with it and do not
  parse it.
  `label` is its name for display ("Any", "macOS"). The pool `any` is always
  present, because the popup's headline reads it.
- **`total`** is the fleet total the [Capacity pools](#capacity-pools) section
  requires. Its supplies are sums over the pools, which count each executor
  once because spare capacity is split. Its `throughput` is the sum of each
  pool's throughput, not the minimum of the summed supplies, because work is
  not fungible across pools. It has no state and no deficit: those are per
  pool, and the headline reads the pool `any`.
- **`unknown`.** `executors` counts the executors that satisfy the pool and
  whose host-room verdict is `unknown`, offline ones included. `accounts` is
  fleet-wide, because inference is: it is the same in every pool and in the
  total, and the total's value is not a sum. In the total, `executors` counts
  each executor once.
- **States** that name two resources join them with `+` in alphabetical order
  (`backlog+compute`), so each state has one spelling.
- **`deficit_sessions`** is the supply of the next resource to bind minus
  `throughput`, so `throughput + deficit_sessions` is always the throughput
  the next resource would allow, the second number of the popup's headline.
  For one binding resource this is the [Deficits](#deficits) formula. For two
  binding resources the next resource is the third. It is `null` exactly
  when the state is `balanced` or `unknown`.
- **Hysteresis and numbers.** `state` is the reported state, which has held
  for `fleet.balance.window`. The supplies and `throughput` are current
  values, so while a new state is not yet reported they can disagree with
  `state`. `deficit_sessions` is then computed for the reported state's
  binding resources from the current supplies, floored at 0.
- **`waiting_on_operator`** carries one count for each kind the
  [Backlog supply](#backlog-supply-b) section names: `specs`, `plans`,
  `initiatives`, `inbox` and `issues`. The example before 2026-11-19 showed
  only the first three.
- **Perishable entries.** A `quota_resetting_unused` entry names its
  `account` and its `window` (the window kind of the account limits store),
  because one account can have two windows resetting unused, and gives
  `session_hours` and `resets_at`. A `rented_compute_idling` entry names its
  `executor` and its `ownership` (`managed` or `cloud`) and gives
  `idle_hours` and `auto_stop_at` (`null` without an auto-stop). The two
  measures are in different units, so the list holds the quota entries first,
  largest `session_hours` first, then the compute entries, largest
  `idle_hours` first. The popup shows the first entry that qualifies (quota
  resetting within 24 hours, or rented compute idle for more than an hour).
- **Breakdown rows.** The one row per account that
  [Inference supply](#inference-supply-i) keeps, and one row per executor, are
  not in the default snapshot. `GET /api/v1/fleet/balance?detail=accounts,executors`
  adds them as `accounts` (account, its sessions, its Signal 2 verdict) and
  `executors` (executor, its sessions, its host-room verdict with `offline`
  split out, its ownership). `ah fleet balance --accounts` and `--executors`
  read them. `detail` takes `accounts`, `executors` or both, comma-separated,
  and each adds its own array. Without `detail` both arrays are absent, and
  the `balance` event never carries them. An executor row's `verdict` takes
  the same values as `status` in `fleet.machines.executors`.
- **`fleet.machines`** counts executors by
  [host-room verdict](../Fleet-Capacity.md#signal-1-host-room), each once.
  `offline` and `unknown` together are Signal 1's `unknown` verdict: `offline`
  is the part with no heartbeat within the liveness window, which the popup
  draws hollow, and `unknown` is the rest. `executors` lists every executor
  by name and status when there are six or fewer in all, and is `null`
  otherwise.
- **`fleet.accounts`**: `in_rotation` counts the accounts the selection policy
  may pick, exhausted ones included. `exhausted` counts those among them whose
  verdict is `exhausted`, and `soonest_reset_at` is the soonest of their
  resets. `needs_login` counts the accounts that are signed out
  ([Credentials-Management.md → Accounts known to be at a limit](../Credentials-Management.md#accounts-known-to-be-at-a-limit),
  rule 6), which are not in rotation.
- **`fleet.work`** is `running_work`, `ready_work` and the work waiting on
  the operator, each counted once across pools. A session blocked in the
  inbox counts as waiting and not as running.

## Testing Strategy

Per [Designing Automated Tests](../../docs/contributors/Designing-Automated-Tests.md):

- **Supplies.** Table-driven tests of `C`, `I` and `B` over synthetic verdicts,
  footprints and windows, including a window resetting inside the horizon, an
  `exhausted` account, an `unknown` executor and the footprint fallbacks.
- **Pools.** An executor satisfying two pools is split by ready work and never
  counted twice. A pool with ready work and no executors reports a compute
  deficit equal to its demand.
- **State.** Every boundary of `tolerance`, the `window` hysteresis with a test
  clock, and `unknown-limit`.
- **History.** A window rollover with known unused quota records one
  `quota_expired` event of the expected size. A rented executor idle for two
  hours records two idle hours tagged `managed`.
- **End to end.** A hub with two enrolled test executors, the LLM proxy scenario
  mock reporting limit headers, and a fixture milestones file. Making each
  resource scarce in turn names it the binding resource in REST, SSE and the
  CLI. This is FBAL-AREQ1's observation.
