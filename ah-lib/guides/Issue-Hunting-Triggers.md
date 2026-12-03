# Issue-Hunting Triggers

You are reading this because the fleet is running short of ready work: the
`backlog.hunt` remedy asked you to set up issue hunting, or the
`fleet.backlog_low` alert woke you after a period of plenty. This guide is
for the fleet manager. Agent Harbor does not start hunts on its own. Setting
up when and where the fleet hunts is your job, agreed with the operator
([Backlog-Remedies.md → Hunt](../../specs/Fleet-Balance/Backlog-Remedies.md#6-hunt)).

The examples below are suggestions. Build what fits this fleet. You are
measured by whether the backlog stops idling the machines and the quota,
with work worth doing.

How hunting fits the fleet's wider objective:
[Fleet-Economics-For-Managers.md](Fleet-Economics-For-Managers.md). What a
campaign is, its kinds, and how it stops:
[Issue-Hunting-Campaigns.md](../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md).

## Read first

```sh
ah fleet balance --history 30d   # when the backlog bound, and how much room it left idle
ah fleet hunt list               # past campaigns: kind, workspace, yield, precision, stop reason
ah issue list --status provisional   # suspected defects that wait for a test
```

Then answer, from the records:

- **Is hunting the answer?** If plans or specs wait on the operator, their
  review releases more work than a hunt finds. Say so first.
- **Where.** Which workspaces have run dry, and where hunting paid off
  before (measured yield). A workspace whose every kind is below its yield
  floor needs new product work (`backlog.discover`), not more hunting.
- **What first.** Provisional issues that wait for a test: a `confirmation`
  campaign turns them into ready work for less than finding new ones.
- **When.** Is the shortage steady, or does it come at night, at the end of
  a plan, or when a weekly quota is about to reset?

## Ask the operator

In the conversation, in one message, ask only what you cannot read:

- which workspaces may be hunted, and which may not;
- which kinds they value (spec review, conformance audit, review sweep,
  test gap, QA sessions) and which they find noisy;
- how much quota and machine time hunting may use per day or week;
- whether hunts may run while they are away, and how many new issues they
  can triage in a morning.

Propose the triggers, with the reason for each. Activate none until the
operator agrees.

## Building blocks

- **Trigger bindings** ([Trigger-Bindings.md](../../specs/Trigger-Bindings.md)):
  a source (an internal event such as `fleet.backlog_low` or
  `fleet.away_spare`, a schedule, or a custom level predicate), a workflow
  that runs `ah fleet hunt start`, and an execution profile that fixes the
  budget, capabilities and placement. Nothing in the event can widen them.
- **Scheduled tasks** ([Scheduled-Tasks.md](../../specs/Scheduled-Tasks.md)):
  a cron in the operator's timezone, `Forbid` concurrency, misfire `skip`.
- **`ah fleet hunt start`** with `--workspace`, `--kind` and `--budget`, or
  leaving the kind to measured yield.
- **Reads** a trigger's first step can use: `GET /api/v1/fleet/balance` (ready
  work, perishable quota), `GET /api/v1/fleet/away`,
  `GET /api/v1/fleet/backlog-low`.

## Worked examples

All illustrative. Name them after what they do, give each its own execution
profile with a `budget`, and set the profile's concurrency low: hunting
competes with the work it creates.

### Hunt when ready work falls below a level

A level-triggered binding on a predicate over the balance: while ready work
in a workspace is below N items and the backlog binds, keep one campaign
running; drain when the work is back.

```toml
[triggers.hunt-when-dry]
enabled = true
source = "custom-workflow"            # level predicate: ready issues + milestones < 5
mode = "level-triggered"
on-clear = "drain"
workflow = "hunt-in-workspace"
execution-profile = "hunting"         # budget: 6 session-hours a day
input-mapping = { workspace = "agent-harbor" }
concurrency = "coalesce"
```

The simplest form uses the default alert itself: a binding on
`fleet.backlog_low` with `mode = "level-triggered"` hunts from the moment
the backlog runs low after plenty until it is refilled.

### Hunt at night while the operator is away

A binding on `fleet.away_spare`, or a nightly schedule whose first step
checks `GET /api/v1/fleet/away` and ends when the state is `inactive`. Either
is away work and stops when the operator returns
([Away-Hours.md § Stopping when the operator returns](../../specs/Fleet-Balance/Away-Hours.md#stopping-when-the-operator-returns)). Put
`confirmation` campaigns first, so the morning has demonstrated issues to
fix, not a pile to triage. Coordinate with the away-hours policy if there
is one ([Away-Hours-Work.md](Away-Hours-Work.md)); one policy should own
the night.

```toml
[triggers.night-hunt]
enabled = true
source = "schedule"
schedule = "0 23 * * 1-5"             # the operator's timezone
workflow = "hunt-if-away"             # step 1: GET /api/v1/fleet/away; stop if inactive
execution-profile = "hunting-night"
concurrency = "coalesce"
```

### Hunt on quota about to reset

Quota that resets unused is lost whatever you do, so it is the cheapest to
spend. An hourly schedule reads the balance snapshot's `perishable` entries
and starts one bounded campaign when an account will reset with at least a
few session-hours unused within the next hours, sized to that quota.

```toml
[triggers.spend-resetting-quota]
enabled = true
source = "schedule"
schedule = "15 * * * *"
workflow = "hunt-on-perishable"       # start only if quota_resetting_unused >= 4 session-hours within 6h
execution-profile = "hunting-perishable"
concurrency = "coalesce"
```

### Confirm before finding

When provisional issues wait for a test, make every trigger above start a
`confirmation` campaign first, and a finding kind only when none wait.

## Guards

- **Budgets** in each execution profile, and the
  [spend circuit breakers](../../specs/Spend-Circuit-Breakers.md) so no
  account's weekly window is drained.
- **Stop on yield.** Let the yield and precision floors stop campaigns
  ([Issue-Hunting-Campaigns.md → Yield and stopping](../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md#yield-and-stopping)).
  Do not hunt to fill hours; busywork costs the operator's attention.
- **Opt-outs.** Never hunt a workspace with
  `fleet.balance.hunt.enabled = false`.
- **Review load.** Cap new provisional issues per day at what the operator
  said they can take.

## Record it

Write `.ah/manager/issue-hunting.md`, a manager behavior file, so every
wake reads it: the operator's answers, each trigger (id, source, workflow,
profile, budget) and why it exists, what it may not do, and a dated
decision log. Write one journal entry naming what you set up, then settle
the conversation.

## Check that it works

After a week, `ah fleet hunt list` should show campaigns from your
triggers with yield above the floors, and `ah fleet balance --history 7d`
fewer hours where the backlog bound. If the backlog still binds, find out
why (the triggers never fired, the budgets are too tight, the workspaces
are hunted out) and change them. When the operator declines hunting,
record their reasons in the same file.
