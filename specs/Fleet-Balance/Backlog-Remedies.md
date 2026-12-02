---
status: Draft
last_updated: 2026-11-26
---

# Backlog Remedies

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ5](Fleet-Balance.md#fbal-areq5-a-backlog-deficit-can-be-remedied-with-automated-help).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Record, lifecycle,
> autonomy and spend rules: [Remedies.md](Remedies.md).

## Summary

When the backlog binds, executors and quota are available but there is not
enough ready work to use them. Often the work exists and is waiting on the
operator, so the first remedies bring that to their attention. After that, Agent
Harbor turns approved specs into plans, widens plans that run serially, takes in
issues from the operator and from external trackers, and asks the fleet
manager to set up [issue-hunting campaigns](Issue-Hunting-Campaigns.md) that
find defects worth fixing. Every remedy here is free in money. They cost quota and compute, which
is exactly the surplus a backlog deficit leaves unused.

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted))._
The operator: "If there are more subscriptions, we need more hardware to
utilize them, then we need enough of a backlog to define what the agents
should be working on." The backlog is the last link of the chain that grows
throughput towards the operator
([Fleet-Balance.md → Objective and the end state](Fleet-Balance.md#objective-and-the-end-state)),
and the work it adds should need little steering, or it moves the deficit
straight to the operator: plans are made from detailed specs, and an issue
is well defined when it states how its fix is verified ("well defined issues
with clear verification criteria can often be fixed without steering").
Triage records those criteria (below, **Untriaged issues**), and a hunted
issue becomes ready only with a failing test
([FBAL-AREQ10](Fleet-Balance.md#fbal-areq10-a-hunted-finding-is-provisional-until-a-test-demonstrates-it)).

_Amended 2026-11-26._ The operator (verbatim): "I think it's the manager
agent job to set up the workspace properly with triggers for issue hunting
campaigns. our guide can provide suggestions and examples. We may have some
default alert that prompts the manager agent to start a conversation when
the backlog runs quite low after a period of plenty". So the remedies never
start a hunt on their own: `backlog.hunt` asks the fleet manager to set up
hunting triggers with the operator
([§ 6. Hunt](#6-hunt)), and the
[`fleet.backlog_low`](#the-low-backlog-condition-fleetbacklog_low) alert
prompts the same conversation when ready work runs low after a period of
plenty. The hunt budget that let the manager start hunts on perishable quota
is removed.

## Catalogue

| #   | Action                | When it is generated                                                      | Highest autonomy                                                      |
| --- | --------------------- | ------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| 1   | `backlog.unblock`     | Work is [waiting on the operator](Balance-Model.md#backlog-supply-b)      | `recommend`                                                           |
| 2   | `backlog.assign`      | An approved plan has no `:manager:`                                       | `execute`                                                             |
| 3   | `backlog.plan`        | An approved spec change has no milestones plan                            | `execute` (the plan still needs approval)                             |
| 4   | `backlog.parallelize` | A running plan's ready width is 1 while its remaining milestones are many | `prepare`                                                             |
| 5   | `backlog.intake`      | Configured trackers have unimported issues, or local issues are untriaged | `execute` for import and triage                                       |
| 6   | `backlog.hunt`        | Actions 1–5 do not cover the deficit                                      | `execute` (sending a request to the fleet manager), default `prepare` |
| 7   | `backlog.discover`    | Hunting yield in a workspace has fallen below its floor                   | `recommend`                                                           |

### 1. Unblock

Lists, in [inbox priority order](../Inbox-Prioritization.md#session-priority),
what waits on the operator and how much ready work each item would release:

- spec changes awaiting approval, with the plans they would allow;
- plans awaiting review;
- sessions blocked on a question, a permission or a login.

Only the operator can approve a spec change or a plan
([FM-AREQ1](../Manager-Agent.md#fm-areq1-one-point-of-contact-who-turns-requests-into-owned-initiatives)).
The fleet manager can still prepare drafted answers where the answering timeline
allows them
([Agent-Question-Automation.md → The answering timeline](../Agent-Question-Automation.md#the-answering-timeline)).
The effect is the ready work released, so an unblock remedy usually outranks
every other backlog action.

### 2. Assign

Approved plans without a campaign manager are the last stage of the initiative
pipeline
([Manager-Agent.md → The fleet manager](../Manager-Agent.md#the-fleet-manager)).
Under a backlog deficit the fleet manager assigns one at once instead of in turn.

### 3. Plan

Starts an `ah plan` session ([Iterative-Planning.md](../Iterative-Planning.md))
for an approved spec change that has no plan. The plan is shown to the operator
before it lands, as the pipeline requires. Its milestones count as ready work
only once it has landed, so the remedy is verified then.

### 4. Parallelize

A plan whose dependency graph is a chain keeps one session busy however much
capacity is idle. When a running plan's ready width has been 1 for
`fleet.balance.window` and it has at least `fleet.balance.parallelize-min`
(default 4) milestones left, its campaign manager is asked to review the
`:depends_on:` edges for ones that are not real dependencies. Splitting is a
plan change, so the campaign manager proposes it and the operator approves it as
with any plan edit ([Milestones-Files.md](../Milestones-Files.md)).

### 5. Intake

- **External trackers.** Issues from the trackers configured for a workspace
  ([Agentic-Issue-Tracking.md → Configuration](../Agentic-Issue-Tracking.md#configuration)),
  filtered by the workspace's intake rule (labels, assignee, milestone), are
  mirrored into the issue index and become ready issues once they have a
  priority.
- **Untriaged issues.** Open issues without a priority are not ready
  ([Balance-Model.md → Backlog supply](Balance-Model.md#backlog-supply-b)). An
  investigator session triages them, setting priority, checking
  reproducibility and (_amended 2026-11-25_) stating the verification
  criteria a fix must meet where the issue lacks them, following the method
  of [Recording-Issues.md](../../ah-lib/guides/Recording-Issues.md).
- **The operator.** The remedy reminds the operator that issues they know about
  can be filed in one line from the launcher, by voice, or with `ah issue new`
  ([Agentic-Issue-Tracking.md → `ah issue`](../Agentic-Issue-Tracking.md#ah-issue--filing-and-searching)).
  It never asks them to invent work.

### 6. Hunt

_Amended 2026-11-26_ (it started a campaign itself, within a hunt budget).
`backlog.hunt` asks the fleet manager to set up issue hunting for the
fleet: the triggers that start [issue-hunting campaigns](Issue-Hunting-Campaigns.md)
in the managed workspaces, agreed with the operator. Agent Harbor does not
decide on its own when to hunt; the triggers the manager sets up do.

- **Generated** while the backlog binds and actions 1 to 5 do not cover the
  deficit, one open remedy at a time, for a pool whose workspaces have not
  opted out (`fleet.balance.hunt.enabled = false` in a workspace's
  `.agents/config.toml`).
- **`summary`**: "Keep the fleet busy by asking the manager to set up issue
  hunting".
- **The action.** Accepting it opens a Manager conversation for the fleet
  manager, as accepting
  [`operator.away_work`](Away-Hours.md#the-action-a-request-to-the-fleet-manager)
  does (`origin: "event"`, `originEvent.kind: "remedy"`, `runs_inline:
true`, `href` `/c/<conversation id>` once accepted). Its first turn, of
  author `system`, states the deficit, the ready work and the work waiting
  on the operator per workspace, the hunting triggers already set up and
  what their last campaigns yielded, and the request: "Fleet manager: set
  up issue hunting for this fleet. Follow
  .ah/ah-lib/guides/Issue-Hunting-Triggers.md. Propose the triggers here
  before any is active." While a
  [`backlog-low`](#the-low-backlog-condition-fleetbacklog_low) conversation
  is open, accepting the remedy goes to that conversation instead of
  opening a second one.
- **Autonomy.** Highest `execute`, default `prepare`: at `prepare` a
  person sends the prepared request; with
  `fleet.balance.remedies.backlog.hunt.autonomy = "execute"` the fleet
  manager sends it itself when the remedy is offered. Either way
  the triggers become active only as the operator agrees in the
  conversation and the manager's grants allow.
- **Lifecycle.** `done` when the manager settles the conversation with
  triggers active (or with the operator's reasons for none, recorded in its
  behavior file); `verified` when the backlog stops binding within
  `fleet.balance.remedies.backlog.hunt.verify-window` (default `7d`) after
  `done`; `unverified` otherwise, and the remedy is generated again with
  the triggers named in its request.

The guide,
[`ah-lib/guides/Issue-Hunting-Triggers.md`](../../ah-lib/guides/Issue-Hunting-Triggers.md),
gives the manager suggestions and worked examples: hunt when ready work
falls below a level, hunt at night while the operator is away, hunt when
quota is about to reset unused, and confirm provisional issues first. The
manager records what it set up in `.ah/manager/issue-hunting.md`. A
campaign started by a trigger, or by hand with
[`ah fleet hunt`](../CLI/fleet.md#ah-fleet-hunt), picks its workspace, kind
and scope as
[Issue-Hunting-Campaigns.md → Choosing a campaign](Issue-Hunting-Campaigns.md#choosing-a-campaign)
describes, and spends the budget its trigger's execution profile gives it.
The confirmed issues it files become ready issues.

### 7. Discover

When hunting in a workspace stops finding real issues, the remaining way to grow
its backlog is new product work. The remedy recommends a feature-discovery or
research session (`ah research`, [Feature-Catalog.md](../Feature-Catalog.md))
whose output is a proposal for the operator. Proposals add to work waiting on
the operator, never to `B`, until the operator approves a spec. Agent Harbor
does not start new features on its own.

## Who acts

The fleet manager carries out backlog remedies within its grants (`task.create`
in the managed workspaces). Hunting campaigns start only from the triggers
it set up with the operator ([§ 6. Hunt](#6-hunt)) or by hand; no remedy
starts one (_amended 2026-11-26_: the hunt budget, which let the manager
start hunts on its own with perishable quota, is removed). Quota about to
reset unused is a reason the guide gives for a trigger, not a rule of the
remedies.

**Order of produced work.** Ready work from remedies follows the fleet's priority
order: build breakage, then confirmed defects, then features. A hunt's findings
never displace an operator-approved plan's milestones in placement.

## The low-backlog condition: `fleet.backlog_low`

☐ Proposed 2026-11-26. A default alert, on in every fleet, that prompts the
fleet manager to start a conversation with the operator when ready work
runs quite low after a period of plenty. It is the moment the operator
named: the fleet had more ready work than it could run, and now it has too
little, so the backlog will soon idle the machines and the quota. The
conversation proposes setting up hunting triggers (or adjusting the ones
there are).

### Plenty and low

The hub evaluates it at every balance sample for the pool `any`, from the
balance's supplies ([Balance-Model.md → The four supplies](Balance-Model.md#the-four-supplies)):

```text
room   = min(C, I)          sessions compute and inference could run
cover  = B / room           ready work against that room (B counts running work too)
```

`cover` is defined only while `room` is above 0. A sample with `room` at 0
counts toward neither plenty nor low: it adds no hours to a period of
plenty and breaks a low that is being held, and only `room_gone` reads it.

- **Plenty**: `cover` at least `fleet.balance.backlog-low.plenty-cover`
  (default `1.5`) for at least `fleet.balance.backlog-low.plenty-hours`
  (default `24`) hours in all within the last
  `fleet.balance.backlog-low.lookback` (default `14d`). The fleet had half
  again as much work as it could run, for a day's worth of hours.
- **Quite low**: `cover` at most `fleet.balance.backlog-low.low-cover`
  (default `0.8`), held for `fleet.balance.backlog-low.settle` (default
  `4h`). A fifth of the room idles for lack of ready work, for longer than
  a lull between plans.

It **starts** when it is quite low and the lookback held a period of
plenty. It **clears** with a reason:

| `clear_reason`     | When                                                                                       |
| ------------------ | ------------------------------------------------------------------------------------------ |
| `backlog_refilled` | `cover` at least `fleet.balance.backlog-low.clear-cover` (default `1.2`) held for `settle` |
| `room_gone`        | `room` falls to 0 (machines offline, quota spent) for `settle`                             |
| `disabled`         | `fleet.balance.backlog-low.enabled` turned false                                           |

**Hysteresis.** The gap between `low-cover` and `clear-cover`, each held
for `settle`, keeps it from flapping around one level. After it clears it
is **re-armed** only by a new period of plenty that begins after the
clear, so a backlog that hovers low starts it once, not every few hours.
And it starts at most once per `fleet.balance.backlog-low.cooldown`
(default `7d`). The last start, the last clear and whether it is re-armed
survive a hub restart, as the away condition's state does
([Away-Hours.md → Rate limits](Away-Hours.md#rate-limits)). A sample with `C`, `I` or `B` unknown is skipped. The
defaults are guesses to calibrate, like those of
[Away-Hours.md → Configuration](Away-Hours.md#configuration).

### Payload

`fleet.backlog_low` (schema `fleet-backlog-low.v1`):

```json
{
  "condition": "fleet.backlog_low",
  "state": "started",
  "at": "2026-11-26T15:20:00Z",
  "since": "2026-11-26T11:20:00Z",
  "cover": 0.55,
  "room": 12,
  "plenty": { "hours": 61, "last_at": "2026-11-24T18:00:00Z", "cover_median": 1.9 },
  "ready_work": {
    "milestones": 2,
    "issues": { "urgent": 0, "high": 1, "normal": 3 },
    "provisional_awaiting_test": 6
  },
  "waiting_on_operator": { "specs": 1, "plans": 1, "initiatives": 0, "inbox": 2, "issues": 0 },
  "workspaces": [
    {
      "workspace": "agent-harbor",
      "ready": 4,
      "hunting_triggers": 0,
      "last_campaign": { "kind": "spec-review", "ended_at": "2026-11-12T03:10:00Z", "yield": 1.4 }
    }
  ],
  "clear_reason": null
}
```

`state` is `started` or `cleared`. `workspaces` lists the managed
workspaces that have not opted out of hunting, with their ready items, the
hunting triggers set up in them, and their last campaign.

### Delivery and the conversation

- **Never a page.** It reaches no person's routes. It wakes the fleet
  manager ([Manager-Agent-Invocations.md → Fleet wake](../Manager-Agent-Invocations.md#-fleet-wake))
  and feeds trigger bindings as an internal event (source
  `internal-event`, event `fleet.backlog_low`,
  [Trigger-Bindings.md → Fleet conditions](../Trigger-Bindings.md#fleet-conditions-as-internal-events)),
  so a hunting trigger may itself be a binding on it.
- **The conversation.** On `started`, the fleet manager starts one Manager
  conversation with the operator (`origin: "event"`,
  `originEvent.kind: "backlog-low"`, title for example "Ready work is
  running low: 4 items for 12 sessions of room"). In it, following
  [`ah-lib/guides/Issue-Hunting-Triggers.md`](../../ah-lib/guides/Issue-Hunting-Triggers.md),
  it:
  1. says what changed: the period of plenty, the ready work now, and which
     workspaces dried up;
  2. puts unblocking first when the work waiting on the operator would
     cover the gap (plans and specs to review), naming the items;
  3. reports the hunting triggers already set up and what their campaigns
     yielded;
  4. proposes hunting triggers for the workspaces that have none, or
     changes to the ones that underperform: which workspaces and kinds, the
     mechanism (a binding on `fleet.backlog_low` or on ready work below a
     level, a nightly schedule in the away hours, a hunt on quota about to
     reset), the budget of each, and how they stop;
  5. activates nothing until the operator agrees, then records the triggers
     in `.ah/manager/issue-hunting.md` and settles the conversation.

  A workspace with yield below its floor in every kind gets
  [`backlog.discover`](#7-discover) in the proposal instead of a trigger.
  If the operator declines, the manager records their reasons in the same
  file; the condition does not start again before a new period of plenty.

- **Readers.** `GET /api/v1/fleet/backlog-low` returns the current state in
  the payload's shape (`state` `active` or `inactive`); `ah fleet balance`
  prints it ([CLI/fleet.md → `ah fleet balance`](../CLI/fleet.md#ah-fleet-balance)).

### Configuration

```toml
[fleet.balance.backlog-low]
enabled = true
plenty-cover = 1.5      # ready work at least this many times the room …
plenty-hours = 24       # … for this many hours in all …
lookback = "14d"        # … within this lookback
low-cover = 0.8         # quite low: at most this, held for `settle`
clear-cover = 1.2       # cleared: at least this, held for `settle`
settle = "4h"
cooldown = "7d"         # at most one start per cooldown

[fleet.balance.remedies.backlog.hunt]
autonomy = "prepare"    # | "recommend" | "execute" (the manager sends the request itself)
verify-window = "7d"
```

`enabled = false` stops the condition; a workspace cannot turn it on for a
user who turned it off, as with the other balance keys. Metrics:
[Fleet-Observability.md §5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics)
(`ah_fleet_backlog_low`, `ah_fleet_backlog_cover`).

## Testing Strategy

- **Generation.** Fixture states with work waiting on the operator, an unassigned
  plan, an unplanned approved spec, a chain-shaped plan, untriaged issues and none
  of these produce actions 1 to 6 in that order of rank.
- **Unblock first.** With one plan awaiting review that would release 4 ready
  milestones against a deficit of 3, no hunt is offered.
- **No autonomous hunt** (_amended 2026-11-26_). With a backlog deficit and
  quota resetting unused, no campaign starts until a trigger the manager
  set up fires or a person starts one. Accepting `backlog.hunt` opens one
  Manager conversation whose first turn names the guide; with a
  `backlog-low` conversation open, it opens that one.
- **Opt-out.** A workspace with `fleet.balance.hunt.enabled = false` is never
  offered `backlog.hunt` and is left out of `fleet.backlog_low`'s
  `workspaces`.
- **Low backlog.** With a test clock over a balance history: 30 hours at
  `cover` 1.8 then 4 hours at 0.6 starts `fleet.backlog_low` once; 3.9
  hours at 0.6 does not; a history that never reached plenty never starts
  it; `cover` moving between 0.7 and 1.1 after a start neither clears nor
  restarts it; 4 hours at 1.2 clears it `backlog_refilled`; a second drop
  with no new period of plenty, or within the cooldown, starts nothing;
  unknown supplies are skipped. On `started` the manager starts exactly one
  `backlog-low` conversation, and no person's route receives the event.
- **Discover.** Findings below the yield floor in every workspace produce a
  `recommend` discovery remedy and no further hunts.
