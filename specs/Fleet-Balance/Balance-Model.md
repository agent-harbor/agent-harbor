---
status: Approved
last_updated: 2026-11-26
---

# Balance Model

> **Status:** ✓ Approved by the operator, 2026-11-26 (FBAL-M0): "Approve,
> with both fixes". The fixes, made the same day, are the operator block's
> `away_until` and the snapshot example's operator supply split by running and
> ready work ([Snapshot additions](#snapshot-additions)). Proposed 2026-11-09. Serves
> [FBAL-AREQ1](Fleet-Balance.md#fbal-areq1-the-balance-of-inference-compute-and-backlog-is-measured-and-shown).
> Part of the [Fleet Balance](Fleet-Balance.md) suite.
>
> ☐ **Amended (proposed 2026-11-24; operator answers of 2026-11-25 recorded in [Operator-Capacity.md](Operator-Capacity.md)):** operator capacity
> is the fourth supply, `O`
> ([FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity)).
> The passages it changes are marked _Amended 2026-11-24_.

## Summary

The balance model expresses inference, compute, backlog and operator capacity
in one unit, **sustainable sessions**, for each capacity pool. The smallest of
the four is the fleet's throughput in that pool. The resource that supplies it is the **binding
resource**, and the difference to the others is their slack. The model is a
pure function of the verdicts and measurements
[Fleet-Capacity.md](../Fleet-Capacity.md) already defines and the operator
signals of [Operator-Capacity.md](Operator-Capacity.md), plus the measured
footprints. It holds no state except the [balance history](#balance-history).

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):_
the four are not symmetric. The operator: "The ultimate objective of agent
harbor is to develop projects as fast as possible. The ultimate bottleneck
is decision making." `I`, `C` and `B` can be grown, by buying subscriptions
(within the workspace's policy), adding compute and adding ready work; `O`
grows only as the attention per session `a` falls
([§ Operator supply](#operator-supply-o)). So the balance the suite aims at
is not four equal supplies but a fleet where `O` binds and the reasonable
remedies are exhausted
([Fleet-Balance.md → Objective and the end state](Fleet-Balance.md#objective-and-the-end-state)).
A binding `I`, `C` or `B` is a step on the way, and the snapshot says
whether inference can still be bought (`inference.acquisition`,
[Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)).

## Capacity pools

Work is not fungible across executors. A milestone that `:requires:` macOS can
only use macOS executors, so a large backlog of macOS work next to idle Linux
hosts is a macOS compute deficit, not a fleet in balance. A **capacity pool** is
one requirement class: an `os` family and architecture plus any capability the
work requires
([Task-Orchestration-SDK.md → Requirements, not resources](../Task-Orchestration-SDK.md#requirements-not-resources)).

- Each ready work item belongs to the pool of its requirements. Work without
  requirements belongs to the pool `any`.
- An executor counts in every pool whose requirements it satisfies. The
  executors' spare capacity is assigned to pools so that it covers as much of
  the pools' ready work as the requirements allow (a maximum flow from each
  executor's spare to the ready work of the pools it satisfies), so work that
  any host can run does not take a capacity that only some hosts have. Spare
  left once the ready work is covered goes to `any`. One host is never counted
  twice towards the fleet total (☐ Proposed 2026-11-30).
- Inference is fleet-wide across executors: an account serves a session
  whatever executor the session runs on
  ([Remote-LLM-Proxy.md](../Remote-LLM-Proxy.md)). It is not fungible across
  agent families: an account serves only work that may run on its agent
  family, the agent the work pins or else its workspace's default agents
  ([Model-Selection.md](../Model-Selection.md)). Inference supply is assigned
  to running and ready work the way spare compute is, as a maximum flow from
  each account to the work it may serve, and a pool's `I` is what reaches its
  work. Quota no work may use is not supply; it is the family's surplus,
  which [`inference.widen_agents`](Inference-Remedies.md#4-widen-agents) can
  open to other work (☐ Proposed 2026-11-30).
- _Amended 2026-11-24:_ operator capacity is fleet-wide for the same reason: the
  operator answers a session whatever executor it runs on. It is computed once
  and shared across pools like inference.
- The model reports every pool that has ready, running or waiting work, or
  executors, and a fleet total. _Decided by the operator 2026-11-27:_ a pool
  whose only work waits on the operator is reported too, with no supply and
  the state `balanced`, so the total's and `fleet.work`'s waiting counts stay
  the sums over the pools.
- A pool with ready work and no executors is a compute deficit. _Decided by
  the operator 2026-11-27:_ its size follows [Deficits](#deficits) like any
  other: the supply of the next resource to bind minus `throughput`, so the
  popup's "next limit" stays `throughput + deficit_sessions`. It is the whole
  demand only when no other resource is smaller.

## The common unit

A **sustainable session** is one agent session kept running for the balance
**horizon** `H` (`fleet.balance.horizon`, default `5h`). The horizon matches the
shortest common rolling window, so the model answers: "how many sessions could
run continuously from now until `H` from now?"

Each supply counts the sessions already running as well as the sessions it
could add. Throughput in a pool is therefore `min(C, I, B, O)` (_amended
2026-11-24_ from `min(C, I, B)`), and running work counts towards all four.

The unit is what makes the four comparable. Each supply is converted into
sessions through a measured **footprint**, what one session consumes of it:
cores and memory for compute, the share of a limit window per hour for
inference, one ready item per session for backlog, and operator attention
per session-hour for the operator. No supply is normalised against another
or against a target, so "22 inference, 14 compute, 6 backlog, 16 operator"
means the same kind of thing four times.

## The four supplies

### Compute supply `C`

For each executor whose host-room verdict
([Fleet-Capacity.md → Signal 1](../Fleet-Capacity.md#signal-1-host-room)) is
`room` or `ok`:

```text
spare_cpu      = max(0, cores × (1 − min_headroom) − busy_cores)
spare_sessions = min(floor(spare_cpu    / cpu_per_session),
                     floor(spare_memory / memory_per_session),
                     free_slots)                      (only when a cap is configured)
C_executor     = working_sessions + spare_sessions
```

- `working_sessions` are the executor's sessions that are not waiting on the
  operator. A waiting session uses almost no CPU, so its idle cores are already
  in `spare_cpu`; its memory and slot are already out of `spare_memory` and
  `free_slots`. Counting it again would let `C` exceed what the executor can
  run (☐ Proposed 2026-11-30).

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
- A `full` executor contributes its working sessions and no spare. An `unknown`
  executor contributes nothing and is listed under `unknown`.

### Inference supply `I`

For each account in rotation, from its limit windows
([Fleet-Capacity.md → Signal 2](../Fleet-Capacity.md#signal-2-token-surplus)):

```text
sessions_w = min over the periods k of window w that overlap the horizon of
               quota_k / (burn_per_session_w × overlap_k)
I_account  = min(max_concurrent_per_account, min over windows w of sessions_w)
```

- `remaining_w` is `1 − used`. `burn_per_session_w` is the median fraction of
  window `w` one session consumes per hour on this account's plan, measured from
  the LLM proxy's reconciled usage
  ([LLM-Request-Capture.md](../LLM-Request-Capture.md)) over
  `fleet.balance.footprint-window`. Without observations it uses the plan prior
  from `plan-capacity-priors.toml`
  ([Account-Limits-Dashboard.md → AL-AREQ12](../Account-Limits-Dashboard.md#al-areq12-what-each-plan-is-worth-from-the-operators-own-traffic)).
  _Decided 2026-11-27 (agent-upgrades; the operator may overrule):_
  `plan-capacity-priors.toml` gives dollars per window, which do not convert
  to a window fraction per session-hour. So until `burn_per_session_w` is
  measured, the prior is a configuration default, set in the host
  configuration (the user's config file; the daemon reads no workspace layer
  for it, because one daemon serves every repository on the host and the
  balance is per organization, not per workspace). The keys are in the
  top-level `[fleet-balance]` section: `burn-prior.five-hour` (default
  `0.10` per session-hour) and `burn-prior.weekly` (default `0.02`).
  `[fleet-balance]` and not `[fleet.balance]`, because `fleet` is already the
  `[[fleet]]` array of tables ([Configuration.md](../Configuration.md)); the
  other `fleet.balance.*` keys of this document move to `[fleet-balance]` as
  they are wired (decided 2026-11-27, agent-upgrades). These are **priors
  until measured**, not measurements. A window kind with no configured prior
  has no prior, and the account counts as `unknown`.
- The current period has `quota_k = remaining_w` and `overlap_k =
min(H, resets_in_w)`; each later period that starts before the horizon ends
  has `quota_k = 1` and the hours of it inside the horizon. A session counts
  only if it can run for the whole horizon, so every period it crosses must
  hold it. A period with no overlap (a window resetting at the evaluation
  instant) is skipped (☐ Proposed 2026-11-30).
  _Account windows in FBAL-M2. Decided 2026-12-06 by agent-upgrades (the
  last three bullets; the first follows the Account-Limits decision):_
  - A window presumed reset (`rolled_over`: its reset has passed and no
    newer reading arrived) counts as 0% used, as the Account-Limits decision
    of 2026-11-04 reads it ([Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md)):
    its whole quota remains. It never makes the account `surplus`, because
    its next reset is not known. (FBAL-M2 implements the model of FBAL-M1,
    in which a window limits only the time until its reset; the periods
    above arrive with FBAL-M6.)
  - A window that is stale and not presumed reset, or a fresh one with no
    utilization, cannot be read, and the account counts as `unknown`. A
    fresh window does not hide a stale one: a stale 95% weekly window beside
    a fresh 5-hour one still makes the account `unknown`.
  - A fresh window with a utilization but no reset time limits the whole
    horizon (`resets_in_w = H`) and adds no perishable entry. The Claude
    usage API answers this way between windows, so an idle account does not
    read as `unknown`.
  - Only account-wide limit windows enter the window formula and decide `ok`
    against `surplus`; scoped windows (one model family) do not. An
    `overage` window never limits the account (Account-Limits
    AL-INVALID-FIX). A `credits` window (a prepaid balance) does not enter
    the formula, but a used-up balance (`limited`) makes the account
    `exhausted`.
- `max_concurrent_per_account` is the selection policy's per-account cap
  ([Credentials-Management.md → Multi-Account Selection Policy](../Credentials-Management.md#multi-account-selection-policy)).
- An `exhausted` account contributes nothing. An `unknown` account contributes
  nothing and is listed under `unknown`. The fleet manager probes it before
  relying on it ([Fleet-Capacity.md → Know the quota before using it](../Fleet-Capacity.md#know-the-quota-before-using-it)).

`I` is the sum over the pools of what the accounts give their work ([Capacity
pools](#capacity-pools)). The breakdown keeps one row per account, with its
agent family, so that the CLI and the remedies can name the accounts that
matter.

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

_Decided 2026-11-27 (follows from the operator's 2026-11-27 scope decision, relayed by agent-upgrades):_ when the server has no source of ready work (it hosts no checkout of
a workspace, so the daemon's index of its milestones and issues files is
not there, [Fleet-Capacity.md → Signal 3](../Fleet-Capacity.md#signal-3-backlog-pressure)),
`B` is unknown, listed under `unknown.backlog`, and the pools' `backlog` and
`fleet.work.ready` are `null`. It is never counted as zero ready work, which
would read as "no work".
_Implementation choices of FBAL-M2 (2026-11-27), where this document is
silent; open to the operator's review:_

- Not delayed by `fleet.balance.window`: an unknown backlog is reported as
  `unknown` at once and clears at once when the source returns, because a held
  state such as `backlog` cannot stand beside a `null` backlog.
- Shares split by running work: inference and the operator supply are split
  across pools by running work alone while ready work is unknown. No state or
  deficit reads those shares then, because every pool is `unknown`.
- No pool for ready-only classes: a requirement class with only ready work is
  not reported, and spare compute goes to `any`.

_Known limits of the ready-work count (FBAL-M2, 2026-11-27), documented and
not yet solved:_

- nothing links a live session to the milestone it works on, so a ready
  milestone that a session is working on is counted as running and as
  ready, and `B` can exceed the distinct work;
- initiatives whose plan is approved and has no `:manager:` are not counted;
- issue files carry no priority, so `fleet.balance.issue-priority-floor`
  cannot apply, and every `open` issue counts;
- "the plans the fleet manager oversees" is read as every plan in a checkout
  the server hosts.

Work that waits on the operator is not in `B`. The model reports it separately
as **waiting on the operator** (and, _amended 2026-11-24_, it is the operator
supply's demand, [below](#operator-supply-o)): specs awaiting approval, plans awaiting review,
initiatives without a manager, sessions blocked in the inbox, and provisional
issues that await a decision
([Issue-Hunting-Campaigns.md → Filing and confirmation](Issue-Hunting-Campaigns.md#filing-and-confirmation)). When the
backlog binds and waiting work exists, the first remedy is the operator's
attention, not more planning ([Backlog-Remedies.md → Unblock](Backlog-Remedies.md#1-unblock)).

### Operator supply `O`

_Amended 2026-11-24 (proposed)._ The sessions the operator can keep supplied
with responses over the horizon, from the signals of
[Operator-Capacity.md](Operator-Capacity.md):

```text
a     = attention_per_session      operator-seconds one session needs per session-hour
A_H   = (1/H) × Σ over the hours h of the horizon of p_present(h) × A_present
O_fit = A_H / a
O     = O_fit                                                  unless the verdict is overwhelmed
O     = min(O_fit, demand × target_response / present_latency_p50)   when it is
```

`present_latency_p50` is the verdict's median present latency. When the verdict
is `overwhelmed` without one (fewer than 3 responses in the last 2 h, or a
median that is not positive), no cap applies and `O = O_fit`.

- `a` is the operator's handling time plus the active time in surfaces
  attributed to a session ([Operator-Capacity.md → S3, S4](Operator-Capacity.md#s3-handling-time)),
  summed over `fleet.balance.footprint-window` and divided by the session-hours
  run in it. Items answered by the fleet manager or automatically cost the
  operator nothing and are not in `a`, so raising the manager's autonomy
  lowers `a` and grows `O`. _Amended 2026-11-25:_ `a` is the steering a
  session needs, and detailed specs, well-defined issues with clear
  verification criteria and codified policies lower it as well
  ([Operator-Remedies.md → Summary](Operator-Remedies.md#summary)); it is
  the one lever on `O` the suite pulls. Without attention signals, `a` is the operator
  items per session-hour times the median handling time of their channels.
  Before `fleet.balance.operator.min-observed-hours` of present time, the
  prior `attention-per-session-hour` (default 3 minutes) applies.
- `A_present` is the attention the operator gives per present hour: the 90th
  percentile of their active seconds per present hour over the footprint
  window, so a quiet week does not read as a smaller operator; the prior is
  `attention-per-present-hour` (default 40 minutes). `p_present(h)` is the
  [presence](Operator-Capacity.md#presence) forecast for hour `h`. So `A_H` is
  low over a horizon that covers the night, and the history shows the hours
  the operator bound while away.
- **The latency cap.** When the [verdict](Operator-Capacity.md#the-verdict) is
  `overwhelmed`, the measured queue overrides the fit: `demand` is the running
  sessions plus the sessions waiting on the operator, and scaling it by
  `target / p50` estimates the load at which the operator's latency would meet
  the target. It is a first-order estimate (latency grows faster than
  linearly near saturation), to be calibrated from the history.
- `O` is fleet-wide; each pool's share is proportional to its running and
  ready work, as for inference.
- **Several people.** With several people answering a workspace's items, `O`
  is the largest decision load the people can serve when each waiting item
  can go only to the people eligible to answer it (its route and the grants
  it needs), each person's capacity being their own `A_H / a` from their own
  signals or priors; when anyone may answer anything this is the sum. Two
  people of ten sessions each give `O = 20` only when either may answer every
  item; when every waiting item can go to one of them, `O = 10`. An item
  counts against the person who answers it. The hub shows one supply for the
  workspace, and each person sees their own supply only on their own
  surfaces.
- An `unknown` verdict makes `O` unknown, listed under `unknown.operator`;
  it is never counted as zero supply.
- **No upper bound.** A fleet whose questions are all answered by the manager
  has `a → 0` and a very large `O`. The snapshot reports `O` capped at
  `fleet.balance.operator.max-sessions` (default 1000) with
  `operator.capped = true`, and the fleet dialog's capacity rows draw it at
  their scale's end ([Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog)).

## Binding resource and state

Per pool, with `T = min(C, I, B, O)` (_amended 2026-11-24_; the rules read
the same for three or four resources):

| State        | Rule                                                                                                                                                                                     |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `balanced`   | `max(C, I, B, O) ≤ T × (1 + fleet.balance.tolerance)` (default 0.25): no resource has meaningful slack                                                                                   |
| `<resource>` | One resource is the strict minimum and the others exceed `T × (1 + tolerance)`. That resource is the **binding resource**                                                                |
| `<r1>+<r2>…` | Two or three resources are within the tolerance of `T` and at least one other exceeds it: all of them bind                                                                               |
| `unknown`    | More than `fleet.balance.unknown-limit` (default 30%) of the executors or accounts are `unknown`, or the operator verdict is `unknown`, or the backlog is unknown (_decided 2026-11-27_) |

_Design choice, agent-upgrades 2026-12-07 (the operator may overrule):_ until
an operator-signal source exists, an `unknown` operator verdict is left out of
the pool state and reported only under `unknown.operator`. Without that source
the verdict is always `unknown`, which would hold every pool `unknown` for
good. The rule above applies once a source exists.

An `unknown` pool has no binding resource and raises no deficit. It is raised
as a level-triggered condition keyed `balance:unknown:<pool>`, naming the
executors and accounts that are `unknown` or offline, so that the remedies that
recover them ([Compute-Remedies.md → Revive](Compute-Remedies.md#2-revive))
have a condition to answer (☐ Proposed 2026-11-30). It is built with the list
of those executors and accounts, in FBAL-M6 of the Fleet Balance plan
(agent-upgrades, 2026-12-07).

A state is reported once it has held for `fleet.balance.window` (default 30
minutes). Until then the previous state stands. This prevents a burst of
finished sessions from flipping the verdict back and forth.

## Deficits

A **deficit** is the binding resource of a pool together with its size:

```text
deficit_r = min(supply of the other resources) − supply_r
```

The size is in sustainable sessions, the amount by which the binding resource
would have to grow before the next resource binds. Remedies are sized against
it, so a compute deficit of 3 sessions is offered a 4-core executor and not a
fleet of them ([Remedies.md → Sizing](Remedies.md#sizing)). A deficit is raised
as a level-triggered condition keyed `balance:deficit:<pool>:<resource>`
([Notification-Routing.md → Level-triggered notifications](../Notification-Routing.md#level-triggered-condition-mirrored-notifications)).
An operator deficit is raised only while the operator verdict is `ok` or
`overwhelmed`, never while the operator is `away`
([Operator-Capacity.md → The verdict](Operator-Capacity.md#the-verdict)). Its
remedies are [Operator-Remedies.md](Operator-Remedies.md)'s.

_Design choice, agent-upgrades 2026-12-07 (the operator may overrule):_ the
condition is a level-triggered notification whose correlation id is the
condition id. Its recipients are the operator and the fleet manager's inbox;
the manager is woken when the condition starts or clears, as for the capacity
signals ([Fleet-Capacity.md → Delivery](../Fleet-Capacity.md#delivery),
[Manager-Agent.md → Triggers](../Manager-Agent.md#triggers)). Its urgency is
Medium, the lowest routed level above Low: a deficit is a planning signal, not
an outage. One notification goes to each recipient, with distinct correlation
ids. It is updated in place while the deficit lasts and retracted when it
clears. FBAL-M11 builds it, once notification routing keeps a level-triggered
notification that expects no response live until it is retracted (decided
2026-12-09 by agent-upgrades).

## Perishable surplus

A surplus is **perishable** when its value is lost if it goes unused.

| Surplus                | Measure                                                                                                                                                                         |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Quota resetting unused | Per account window, Fleet-Capacity's projected unused fraction at reset, divided by `burn_per_session_w`: session-hours lost                                                    |
| Rented compute idling  | Per rented executor, the hours it has run with no session in the last `fleet.balance.window` (`idle_hours`), and separately projected to its auto-stop (`projected_idle_hours`) |

_Decided by the operator 2026-11-27:_
`idle_hours` is the elapsed idle time only. `projected_idle_hours` is
`idle_hours` plus the time left until the auto-stop, and it is `null` without
an auto-stop. The popup's "idle for more than an hour" reads `idle_hours`.

_Known gap (FBAL-M2, 2026-11-27, accepted by agent-upgrades):_ nothing yet
records when an executor last ran a session. So a live server has no
`idle_since` for any executor and reports no `rented_compute_idling` entries.
A "last session ended" record on executor presence, a follow-up milestone of
the Fleet Balance plan, supplies it.

Idle owned compute is reported as slack but is not perishable: its cost is the
same whether it works or not. The exception is the away hours (_amended
2026-11-26_): compute and inference left unused while the operator is away,
when their unused share raises the `away-capacity-unused` evidence, are reported
as waste beside the perishable surplus, in the snapshot's `away_waste`
([Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)). They do
not raise any remedy's urgency the way perishable surplus does.

Perishable surplus raises the urgency of whichever remedy would use it.
(_Amended 2026-11-26:_ it no longer makes the fleet manager start a
hunting campaign without waiting for the operator; hunting starts from the
triggers the manager sets up with the operator,
[Backlog-Remedies.md → Hunt](Backlog-Remedies.md#6-hunt), and quota about
to reset is one reason the guide gives for such a trigger.)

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

The server samples every pool's `C`, `I`, `B`, `O`, `T`, state and waiting work once
per `fleet.balance.sample-interval` (default 5 minutes). It also records
**waste events** as they happen:

- `quota_expired`: at a window's reset, the session-hours of quota that went
  unused, measured from the last reading before the reset and not projected.
- `executor_idle`: an executor's hours with no session, tagged with its
  `ownership`.
- `backlog_starved`: hours in which the backlog bound while compute and
  inference had slack.
- `operator_bound` (_amended 2026-11-24_): hours in which the operator bound
  while the other three had slack, tagged `present` or `away`.
- `away_unused` (_approved 2026-11-26 with [Away-Hours.md](Away-Hours.md)_): per [away window](Away-Hours.md#away-windows),
  the session-hours of compute and of inference no session used, and the
  session-hours worked by origin. The samples also record `I_away`, the
  inference the operator's own hours do not need
  ([Away-Hours.md → The evidence](Away-Hours.md#the-evidence-away-capacity-unused)).

Samples roll up to hourly after 7 days. History is kept for
`fleet.balance.retention` (default 400 days), long enough to compare seasons and
a year of hardware use. It is the measurement behind the decision to buy, rent
or retire capacity, which [Fleet-Economics.md](Fleet-Economics.md) prices and
turns into recommendations.

_Choices made in implementation, 2026-12-11 (decided by agent-upgrades for
FBAL-M4; ☐ not yet approved by the operator):_

- A step longer than the sample interval aggregates its samples: each number
  is the mean of the known values (null when none is known) and `state` the
  most frequent, ties to the latest. Hourly rollups aggregate the same way.
  A step shorter than the interval returns the raw samples, and
  `step_seconds` reports the interval.
- `pool` defaults to `any`, and a response holds one pool. A pool with no
  samples returns `samples: []`.
- `from` and `to` default to the last 24 hours. `from` not before `to`, a
  malformed `step`, or more than 10 000 steps is a `400`.
- `backlog_starved` and `operator_bound` hold while the pool's reported
  state is exactly `backlog` or exactly `operator`. One event per pool and
  UTC hour, at the hour's end, with `hours` = the samples in that state ×
  the sample interval and `subject` the pool; `operator_bound` carries
  `tag`, `away` when the operator verdict is `away`, else `present`.
- `quota_expired` counts the windows Loss-Metrics.md's rollover detector
  judges a loss: `at` is the window's end, `session_hours` the unspent share
  over the window's burn prior, `subject` the account. Each window is
  recorded once.
- _2026-12-14 (agent-upgrades; ☐ not yet approved by the operator):_
  `quota_expired` is an upper bound on the Loss-Metrics loss. The hub has
  no account-health records, so it cannot exclude a window that ended while
  the account was suspended, which Loss-Metrics.md counts as unreachable,
  not wasted (LOSS-INV5). Follow-up FBAL-M4-FAULTS brings the proxy's
  health episodes to the hub so that the two agree.
- At most one sample per pool is stored per sample interval: a sample taken
  less than 95% of an interval after the pool's last stored sample is not
  stored.
- A sample also carries `operator` and `operator_verdict`; `spare_compute`
  and `I_away` wait for their sources (FBAL-M7). `running` and `ready` are
  fleet-wide: the pool `any` carries them, other pools `null`.
- Once an hour, samples older than 7 days are rolled up into hours, and
  rollups and waste older than `fleet.balance.retention` (default 400 days)
  are removed.
- The route is a read data endpoint of the `account-limits` source, with
  the balance's visibility; it is not tray traffic.

## Interfaces

- **REST.** `GET /api/v1/fleet/balance` returns the current snapshot.
  `GET /api/v1/fleet/away` and `GET /api/v1/fleet/away/evidence` (_proposed
  2026-11-25_) return the away condition and the away evidence
  ([Away-Hours.md → REST and CLI](Away-Hours.md#rest-and-cli)).
  `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=` returns samples and
  waste events. A `balance` SSE event on the fleet event stream fires on every
  state change and at most once per sample interval otherwise. A state change
  is a change in the set of `(pool, state)` pairs, a pool appearing or
  disappearing included. A pool's state names its binding resources, so a
  change of binding resource is a state change; a change in `deficit_sessions`
  alone is not (_design choice, agent-upgrades 2026-12-07; the operator may
  overrule_). _Implementation choice of FBAL-M3 (2026-12-09):_ the interval
  is measured on the snapshots' own `at` with a 5% allowance, because a
  sample's `at` is read after the timer wakes; two events that are not state
  changes are at least 95% of a sample interval apart, and a client that
  connects mid-interval gets each periodic sample at once. Visibility follows
  [Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces).
- **Metrics.** Exported per [Fleet-Observability.md §5](../Fleet-Observability.md#5-metrics):
  `ah_fleet_balance_sessions{pool,resource}` (gauge),
  `ah_fleet_balance_binding{pool,resource}` (0 or 1),
  `ah_fleet_balance_waiting_on_operator{pool}` (gauge),
  `ah_fleet_quota_expired_session_hours_total{provider,plan}` (counter) and
  `ah_executor_idle_seconds_total{executor,ownership}` (counter).
  _Amended 2026-11-24:_ `resource` takes `operator` as well, and the full
  table of balance and operator-capacity metrics, with types, labels, units
  and HELP text, is
  [Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics).
  _Choices made in implementation, 2026-12-13 (decided by agent-upgrades for
  FBAL-M4; ☐ not yet approved by the operator):_
  - The hub exports the first four of this list: `ah_fleet_balance_sessions`,
    `ah_fleet_balance_binding`, `ah_fleet_balance_waiting_on_operator`
    (labelled `{pool}`, the sum of the kinds) and
    `ah_fleet_quota_expired_session_hours_total`. `ah_executor_idle_seconds_total`
    waits for its source (FBAL-M9).
  - The gauges are reset on every snapshot, so a pool that disappears reads
    0 rather than its last value. _Superseded 2026-12-16, see below: a pool
    that disappears has no series._
  - They are exported only by a single-user hub, on its `--metrics-listen`,
    until the metrics carry an organization label: on a multi-tenant hub two
    organizations' pools would share series.
  - `quota_expired`'s `provider` is the account's agent and its `plan` the
    account's plan tier, or `unknown`.

  _Choice made in implementation, 2026-12-15 (decided by agent-upgrades
  2026-12-15, ☐ awaiting the operator):_
  - Absent = unknown. A supply the snapshot does not know (an unknown
    backlog or operator supply) has no `ah_fleet_balance_sessions` series,
    never 0. A supply known in one snapshot and unknown in the next loses its
    series, rather than reading 0 sustainable sessions, which would look like
    a starved backlog or an operator with no capacity.

  _Design choice, agent-upgrades 2026-12-16, reversing 2026-12-13; the
  operator may overrule (☐):_
  - A pool that disappears has no series. When a pool that one snapshot
    reported is absent from the next, its `ah_fleet_balance_sessions`,
    `ah_fleet_balance_binding` and `ah_fleet_balance_waiting_on_operator`
    series are removed, as an unknown supply's already are, instead of
    reading 0. A 0 says the pool has no capacity, which is false and stays
    on dashboards for as long as the hub runs; no series says there is no
    such pool, or it is not known, which is true.

- **CLI.** [CLI/fleet.md → `ah fleet balance`](../CLI/fleet.md#ah-fleet-balance).
- **The fleet event stream** (proposed 2026-11-25, approved 2026-11-26). The stream
  this section and [Remedies.md](Remedies.md#rest) call "the fleet event
  stream" is `GET /api/v1/fleet/events` (Server-Sent Events): it sends the
  current snapshot as a `balance` event on connect, when one exists, then the
  events above, and later the `remedy` events of Remedies.md, each under its
  own event name. A server that does not compute the balance (none does
  before FBAL-M1 and FBAL-M2) answers both with `501 Not Implemented` and a
  problem body, which the WebUI and the tray read as the designed unavailable
  state (gap G2 of [Fleet-Summary.md](Fleet-Summary.md#data-sources-and-gaps)).
  A server that computes it answers the snapshot endpoint with `501` until
  the first snapshot exists; the stream is open from the start and sends that
  snapshot when it is computed.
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
      "operator": 14,
      "throughput": 6,
      "state": "backlog",
      "deficit_sessions": 8,
      "waiting_on_operator": { "specs": 1, "plans": 2, "initiatives": 0, "inbox": 3, "issues": 0 },
      "unknown": { "executors": 1, "accounts": 1, "operator": 0 }
    },
    {
      "pool": "macos-arm64",
      "label": "macOS",
      "compute": 2,
      "inference": 18.33,
      "backlog": 5,
      "operator": 11.67,
      "throughput": 2,
      "state": "compute",
      "deficit_sessions": 3,
      "waiting_on_operator": { "specs": 0, "plans": 0, "initiatives": 0, "inbox": 0, "issues": 0 },
      "unknown": { "executors": 0, "accounts": 1, "operator": 0 }
    }
  ],
  "total": {
    "compute": 16,
    "inference": 40.33,
    "backlog": 11,
    "operator": 25.67,
    "throughput": 8,
    "waiting_on_operator": { "specs": 1, "plans": 2, "initiatives": 0, "inbox": 3, "issues": 0 },
    "unknown": { "executors": 1, "accounts": 1, "operator": 0 }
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
  },
  "operator": {
    "verdict": "ok",
    "basis": "measured",
    "attention_per_session_minutes": 1.2,
    "attention_available_minutes_per_hour": 30.8,
    "present_latency_p50_seconds": 410,
    "target_response_seconds": 900,
    "oldest_wait_seconds": 1260,
    "capped": false,
    "away_until": null
  }
}
```

### Snapshot additions

Proposed 2026-11-19 and approved with the rest of this file on 2026-11-26. They add what the approved [Fleet popup](Fleet-Popup.md#layout)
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
  each executor once. _Decided 2026-11-27 (follows from the operator's 2026-11-27 scope decision, relayed by agent-upgrades):_ `backlog` (0 or 1) is 1 when the server has no
  source of ready work ([Backlog supply `B`](#backlog-supply-b)); like
  `accounts` it is fleet-wide, the same in every pool and the total.
- **States** that name two resources join them with `+` in alphabetical order
  (`backlog+compute`), so each state has one spelling.
- **`deficit_sessions`** is the supply of the next resource to bind minus
  `throughput`, so `throughput + deficit_sessions` is always the throughput
  the next resource would allow, the second number of the popup's headline.
  For one binding resource this is the [Deficits](#deficits) formula. For several
  binding resources the next resource is the smallest of the rest (the third,
  before the operator supply was added). It is `null` exactly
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
  `idle_hours` (elapsed), `projected_idle_hours` (to the auto-stop) and
  `auto_stop_at`, the last two `null` without an auto-stop
  (_decided by the operator 2026-11-27_, [Perishable surplus](#perishable-surplus)). The two
  measures are in different units, so the list holds the quota entries first,
  largest `session_hours` first, then the compute entries, largest
  `idle_hours` first. The popup shows the first entry that qualifies (quota
  resetting within 24 hours, or rented compute whose elapsed `idle_hours`
  exceed one hour).
- **`away_waste`** (_proposed 2026-11-26_): present only while the
  `away-capacity-unused` evidence holds. `away_nights`, and `compute` and
  `inference`: the session-hours each left unused per night over the
  evidence's span, capped by the observed peak, `null` for a resource whose
  unused share does not raise the evidence
  ([Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)). The
  presentations list them after the perishable entries; the popup shows
  them only when no perishable entry qualifies.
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
- **`operator`** (_amended 2026-11-24_). Each pool and the total carry the
  operator supply `operator` in sustainable sessions (the pools' shares of
  the fleet-wide `O`, so the total's is their sum, `O` itself), and the snapshot
  carries one `operator` block: the
  [verdict](Operator-Capacity.md#the-verdict); `basis`, which says what `O`
  was computed from (`measured` with attention signals, `responses_only`
  from S1 and S2, `priors`); the two derived numbers `a` (in minutes per
  session-hour) and `A_H` (in minutes per hour); the median present latency
  of the last 2 hours and the target; the oldest present wait; and `capped`.
  _Approved fix, 2026-11-26:_ `away_until` is when the operator is expected
  back, the end of the current away span in the
  [presence](Operator-Capacity.md#presence) forecast, so the headline can say
  "Limited by you, away until 09:00". It is `null` when the verdict is not
  `away` or the forecast does not say. The example's operator supply is
  `A_H / a = 30.8 / 1.2 = 25.67`, split by running and ready work as
  [Capacity pools](#capacity-pools) requires: 6 of 11 to `any` (14) and 5 of
  11 to macOS (11.67), as its inference is (22 and 18.33).
  `unknown` gains `operator` (0 or 1). The states gain `operator` and its
  combinations, joined by `+` in alphabetical order (`backlog+operator`).

## Testing Strategy

Per [Designing Automated Tests](../../docs/contributors/Designing-Automated-Tests.md):

- **Supplies.** Table-driven tests of `C`, `I` and `B` over synthetic verdicts,
  footprints and windows, including a window resetting inside the horizon, an
  `exhausted` account, an `unknown` executor and the footprint fallbacks.
- **Operator supply.** `O` over synthetic `a`, presence forecasts and
  latencies: a horizon over the night lowers `A_H`; an `overwhelmed` verdict
  applies the latency cap; manager-answered items do not raise `a`; the cap
  at `max-sessions` sets `capped`; two people of ten sessions each give
  `O = 20` when either may answer every item and `O = 10` when every waiting
  item may go to only one of them.
- **Pools.** An executor satisfying two pools is never counted twice. With a
  Mac whose 2 spare sessions could serve `any` or `macos`, 10 ready `any`
  items, ample Linux spare and 2 ready macOS items, the Mac's spare goes to
  macOS and macOS has no compute deficit. A pool with ready work and no executors reports a compute
  deficit equal to its demand.
- **State.** Every boundary of `tolerance`, the `window` hysteresis with a test
  clock, and `unknown-limit`.
- **History.** A window rollover with known unused quota records one
  `quota_expired` event of the expected size. A rented executor idle for two
  hours records two idle hours tagged `managed`.
- **Fixtures** (proposed 2026-11-25, approved 2026-11-26). `fixtures/fleet-balance/`
  holds complete snapshots for each state (each resource binding, two and
  three binding, balanced, unknown), perishable surplus and a fleet of more
  than six machines, with offered-remedy lists and a scenario index (render
  time, daemon awake or asleep) for the popup's screenshot tests. A contract
  test validates every snapshot against the schema and checks its arithmetic
  against the rules above, so the fixtures cannot drift from this file.
- **End to end.** A hub with two enrolled test executors, the LLM proxy scenario
  mock reporting limit headers, and a fixture milestones file. Making each
  resource scarce in turn names it the binding resource in REST, SSE and the
  CLI. This is FBAL-AREQ1's observation. The operator is made scarce by a
  scripted operator who answers questions slower than the target while the
  other three have slack (FBAL-AREQ12's observation).
