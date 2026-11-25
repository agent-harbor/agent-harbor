---
status: Draft
last_updated: 2026-11-25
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
issues from the operator and from external trackers, and runs
[issue-hunting campaigns](Issue-Hunting-Campaigns.md) that find defects worth
fixing. Every remedy here is free in money. They cost quota and compute, which
is exactly the surplus a backlog deficit leaves unused.

_Amended 2026-11-25 (☐ proposed,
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

## Catalogue

| #   | Action                | When it is generated                                                      | Highest autonomy                          |
| --- | --------------------- | ------------------------------------------------------------------------- | ----------------------------------------- |
| 1   | `backlog.unblock`     | Work is [waiting on the operator](Balance-Model.md#backlog-supply-b)      | `recommend`                               |
| 2   | `backlog.assign`      | An approved plan has no `:manager:`                                       | `execute`                                 |
| 3   | `backlog.plan`        | An approved spec change has no milestones plan                            | `execute` (the plan still needs approval) |
| 4   | `backlog.parallelize` | A running plan's ready width is 1 while its remaining milestones are many | `prepare`                                 |
| 5   | `backlog.intake`      | Configured trackers have unimported issues, or local issues are untriaged | `execute` for import and triage           |
| 6   | `backlog.hunt`        | Actions 1–5 do not cover the deficit                                      | `execute` within the hunt budget          |
| 7   | `backlog.discover`    | Hunting yield in a workspace has fallen below its floor                   | `recommend`                               |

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

Starts an [issue-hunting campaign](Issue-Hunting-Campaigns.md) in a managed
workspace. The kind of campaign, its scope and its budget are chosen by
[Issue-Hunting-Campaigns.md → Choosing a campaign](Issue-Hunting-Campaigns.md#choosing-a-campaign).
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
in the managed workspaces). Hunting at `execute` is bounded by a **hunt budget**:

```text
hunt_budget = min(perishable quota session-hours resetting within 24 h,
                  fleet.balance.hunt.daily-max)          (default 24 session-hours)
```

Hunts use quota that would otherwise be lost, and stop when that quota is gone or
the deficit clears. With no perishable surplus, hunts are offered as `prepare`
and start when the operator accepts. A workspace opts out with
`fleet.balance.hunt.enabled = false` in its `.agents/config.toml`.

**Order of produced work.** Ready work from remedies follows the fleet's priority
order: build breakage, then confirmed defects, then features. A hunt's findings
never displace an operator-approved plan's milestones in placement.

## Testing Strategy

- **Generation.** Fixture states with work waiting on the operator, an unassigned
  plan, an unplanned approved spec, a chain-shaped plan, untriaged issues and none
  of these produce actions 1 to 6 in that order of rank.
- **Unblock first.** With one plan awaiting review that would release 4 ready
  milestones against a deficit of 3, no hunt is offered.
- **Budget.** A hunt at `execute` stops when its session-hours reach the hunt
  budget. With no perishable surplus, no hunt starts without acceptance.
- **Opt-out.** A workspace with `fleet.balance.hunt.enabled = false` is never
  hunted.
- **Discover.** Findings below the yield floor in every workspace produce a
  `recommend` discovery remedy and no further hunts.
