# Away-Hours Work

You are reading this because the fleet's compute or inference went unused
while the operator was away, and the operator asked you to put those hours to
work. This guide is for the fleet manager. It lists what Agent Harbor offers
for running work while nobody is watching, the questions to settle with the
operator first, and how to tell whether what you built works.

There is no required design. You are measured by one thing: whether the
capacity is still unused during the operator's away hours. Agent Harbor's
evidence (`away-capacity-unused`,
[Away-Hours.md](../../specs/Fleet-Balance/Away-Hours.md)) does not look for
any particular mechanism. If a custom arrangement uses the hours well, it
counts, and the remedy stops being offered. If what you built runs but leaves
the capacity idle, the remedy comes back.

How this fits the fleet's wider objective, and when buying more inference is
the better answer than rationing it:
[Fleet-Economics-For-Managers.md](Fleet-Economics-For-Managers.md).

## Read the evidence first

```sh
ah fleet away --span 7d          # the evidence: away hours, unused compute and inference, worked by origin
ah fleet away --windows          # each away window of the span, with what went unused in it
ah fleet balance --history 30d   # the four supplies over a month, to see the weekly pattern
```

Note which capacity was unused, when, and in which pool:

- **Both compute and inference unused**: agent sessions can run. This is the
  common case.
- **Compute unused, inference spent**: agent sessions cannot run, but work
  that needs no model can: full test matrices, fuzzing, mutation testing,
  benchmark baselines, building caches and images ahead of the morning.
- **Unused in one pool only** (macOS, a GPU class): the work must fit that
  pool, or it does not use the capacity.
- **Quota reset unused** (`perishable_session_hours`): this quota is lost
  whatever you do, so it is the cheapest to spend.

While the workspace's policy caps buying more subscriptions, `I_away`, the
inference the evidence counts, reserves what the operator's own hours used
before, and spending more than it shows takes quota the operator will want
the next day. While acquisition is open (`inference_acquisition` in the
evidence), nothing is reserved: Agent Harbor's objective is speed, and quota
can be bought. If the away work would leave the operator short
(`inference_shortfall`), recommend another subscription to the operator
beside any rationing you propose, and let them choose.

## Before building: ask

Do not set up away-hours work from inference alone. It spends the operator's
quota and machines while they cannot watch. Ask in the remedy's
conversation, in one message, only what you cannot read from the records:

- **The hours.** When are they away on a normal day and week? Offer to set
  quiet hours ([Notification-Routing.md → Quiet Hours](../../specs/Notification-Routing.md#quiet-hours)).
  Quiet hours make the away condition reliable: without them, an operator
  who reads without answering looks away.
- **The machines.** May each machine run at night? Laptops sleep, home
  machines make noise and use power, shared machines have other users.
- **The projects.** Which workspaces may get away work, and which may not.
- **What may happen unreviewed.** The default is that away work only pushes
  branches and files issues, and never merges, publishes, deploys, pays or
  writes to external services. Ask before assuming more.
- **The budget.** How much of the weekly quota away work may use, and
  whether any account is reserved for the operator.
- **The morning report.** Where they want it, and how short.

Write the answers into the policy document (below) as the operator gave
them. Where the operator did not answer, write the section as a proposal and
say so.

## The building blocks

### The away condition: `fleet.away_spare`

The hub raises it while the operator is away and capacity is spare, and
clears it when the operator returns (`clear_reason: operator_returned`) or
the capacity is gone. Away work that fills the capacity does not clear it. Its payload names the away window, the
expected return, the spare sessions by pool and account, the perishable
quota, the ready work, and the away work already running
([Away-Hours.md → The away condition](../../specs/Fleet-Balance/Away-Hours.md#the-away-condition-fleetaway_spare)).
It never pages a person. It reaches you three ways:

1. **It wakes you.** You are woken on `started` and `cleared`. If your
   behavior file holds an away-hours policy, act on it then. This needs no
   configuration and is the simplest solution, but the work runs only as
   well as your wake does.
2. **A trigger binding.** Source `internal-event`, event `fleet.away_spare`
   ([Trigger-Bindings.md → Fleet conditions](../../specs/Trigger-Bindings.md#fleet-conditions-as-internal-events)).
   Use `mode = "level-triggered"` for a campaign that runs while the
   condition holds and drains when it clears, or `per-event` for one run per
   window. The binding's execution profile fixes its budget, capabilities
   and placement, so nothing in the event can widen them. Activating a
   binding is a configuration change: propose it, and activate it only as
   the operator's answers and your grants allow.
3. **A read.** `GET /api/v1/fleet/away` returns the condition now, so any
   task can check it before it starts work.

```toml
# Illustrative: a level-triggered binding that fixes ready issues while the operator is away
[triggers.away-fixes]
enabled = true
source = "internal-event"
event = "fleet.away_spare"
mode = "level-triggered"
on-clear = "drain"
workflow = "away-hours-fixes"
execution-profile = "away-hours"
concurrency = "coalesce"
```

### Scheduled tasks

When the operator keeps regular hours, a [scheduled task](../../specs/Scheduled-Tasks.md)
is easier to read and predict: a cron in their timezone, `Forbid` concurrency,
misfire `skip`. Make its first step check `GET /api/v1/fleet/away` and stop
when the state is `inactive`, so a late evening costs one short run, and have
it check again before each further item, so it stops when the operator
returns ([Away-Hours.md § Stopping when the operator returns](../../specs/Fleet-Balance/Away-Hours.md#stopping-when-the-operator-returns)). Use a
schedule for work that must happen at a time whatever the presence: a
nightly full test run, a weekly dreaming session. Your tools are
`manager.scheduled_task.*`; `parse_natural` turns "weekdays at 23:00 Berlin"
into a schedule for you to check.

### Work that needs no operator

- **Fix filed issues.** Ready issues: open, unclaimed, prioritized, not
  awaiting a decision ([Agentic-Issue-Tracking.md](../../specs/Agentic-Issue-Tracking.md)).
  Fix the most severe first, each on its own branch against the test that
  demonstrates it ([Provisional-Issues.md](Provisional-Issues.md)). Skip
  issues whose fix needs a design decision; list them in the report instead.
- **Confirm provisional issues.** A `confirmation` campaign turns suspected
  defects into ready work and costs less than finding new ones
  ([Issue-Hunting-Campaigns.md → Choosing a campaign](../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md#choosing-a-campaign)).
- **Hunt for more.** `ah fleet hunt` starts a campaign; choose the kind by
  measured yield, and let the yield and precision floors stop it
  ([Issue-Hunting-Campaigns.md → Yield and stopping](../../specs/Fleet-Balance/Issue-Hunting-Campaigns.md#yield-and-stopping)).
  The night hunt is one of the triggers in
  [Issue-Hunting-Triggers.md](Issue-Hunting-Triggers.md); if hunting
  triggers already exist, extend them rather than adding a second policy
  for the night.
- **Advance ready milestones** of approved plans whose next items need no
  decision, at the priority the plans already have.
- **Dream.** A dreaming session reads past sessions for the decisions the
  operator keeps making, and its findings feed the next interview
  ([Operator-Remedies.md → Dream](../../specs/Fleet-Balance/Operator-Remedies.md#3-dream)).
  The night is a good time for it.
- **Compute-only work** when only compute is spare (above).

### Guards

- **Budget.** Give the away work its own execution profile with a `budget`
  ([Execution-Profiles.md](../../specs/Execution-Profiles.md)), and use the
  [spend circuit breakers](../../specs/Spend-Circuit-Breakers.md)
  (`subscription_window_max_percent`) so no account's weekly window is
  drained. Prefer quota that resets before the operator returns.
- **Concurrency.** Cap the sessions; the spare sessions in the payload are an
  upper bound, not a target. Leave room for what the operator starts on
  return.
- **No questions to the operator.** Away sessions run on your answers and the
  workspace's autonomy policy. What needs the operator is parked for the
  morning, never sent to their routes at night.
- **Reversible output only**, unless the operator said otherwise: branches,
  issues, test results, reports.
- **Stop on yield.** Hunting stops when it stops finding real issues; do not
  create busywork to fill the hours.

### Stopping when the operator returns

When the condition clears, away work starts nothing more; what counts as away
work and how running sessions stop is in
[Away-Hours.md § Stopping when the operator returns](../../specs/Fleet-Balance/Away-Hours.md#stopping-when-the-operator-returns).
A level-triggered binding does this itself, and its `on-clear` chooses between
draining (the default), pausing at once, or continuing. Do the same for work
you started from your behavior file or a schedule. The away work's review items enter the
inbox after what was already waiting.

### The morning report

When an away window that ran work ends, start one conversation
(`ah agent conversation start --reason event`, with `originEvent.kind`
`away-report`): what ran and under which policy, the issues fixed and the
branches waiting for review, the issues found (confirmed and provisional),
the quota spent and left, what stopped early and why, and what waits on the
operator, most important first. Keep it short enough to read over coffee,
link everything, and settle it once read. No work, no report.

## Tailor it to this fleet

Read before deciding: the evidence above, the
[Workspace Index](../../specs/Manager-Agent.md#fm-areq22-unified-three-part-manager-context-workspace-index-manager-behavior-files-manager-journal),
your journal, the operator's interview answers and the workspace knowledge
base. Weigh, for example:

- **Which hours.** Nights, weekends, the operator's travel. A weekday-only
  schedule wastes weekends; a presence-driven binding covers them.
- **Which machines.** Servers that run all night against a laptop that
  sleeps; pools that idle against pools that are full.
- **Which accounts.** Windows that reset overnight are free to spend; weekly
  windows need the reserve while acquisition is capped, and otherwise a
  look at whether another subscription is the better answer.
- **Which projects.** Where ready issues wait, where hunting has paid off,
  where the test suites are long enough to deserve the night.
- **The operator's history.** What they approved, rejected or reverted from
  earlier unattended work, and how much review they can take in a morning.
  Twenty branches nobody reviews are not a gain.
- **Solo or team.** In a team, the away hours are those when nobody answers,
  and the report goes where the team reads.

Then propose. A good proposal names the hours, the work, the budget, the
guards and the report, and says why each fits this fleet. Custom solutions
are welcome: a nightly release-candidate build and soak test, dependency
upgrade sweeps, benchmark tracking, documentation sweeps, pre-warmed caches
for the morning's sessions, or research the operator asked for. Anything
that uses the capacity for work the operator values counts.

## The policy document

Write the policy into `.ah/manager/away-hours.md`, a manager behavior file,
so every future wake reads it. Start from
[`templates/Away-Hours-Policy.md`](../templates/Away-Hours-Policy.md). It
holds the operator's answers, the mechanisms you set up (binding and
schedule ids, profiles, budgets), what each run may and may not do, the
report, and a decision log. Link it from the knowledge-base index if worker
sessions need it. Write one journal entry naming what you set up.

## Check that it works

After a few away windows:

```sh
ah fleet away --span 7d   # `worked` by origin should show your policy; the unused shares should fall
```

The evidence clears when the unused share falls below its clear threshold,
and the remedy then ends `verified`. If after a week the capacity is still
unused, find out why (the work ran out, the guards are too tight, the
binding never fired, the machines slept) and change the policy. When the
operator declines away work, record their reasons in the policy document and
dismiss the remedy as they ask; the evidence keeps being measured.
