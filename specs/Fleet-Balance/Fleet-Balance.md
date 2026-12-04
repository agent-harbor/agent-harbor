---
status: Draft
last_updated: 2026-11-26
---

<!-- cspell:ignore shuold -- verbatim operator quotes keep their typos -->

# Fleet Balance

> **Status:** ☐ Proposed, 2026-11-09. Nothing here is implemented. The capacity
> signals this suite builds on are themselves proposed
> ([Fleet-Capacity.md](../Fleet-Capacity.md)). The authoritative requirements
> below are the operator's; everything after them is design, open to review.

## Objective and the end state

<!-- cspell:disable -- the operator's verbatim words keep their typos -->

The operator, 2026-11-25 (verbatim, typos included;
[FBAL-AREQ16](#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):
"The ultimate objective of agent harbor is to develop projects as fast as
possible. The ultimate bottleneck is decision making. When the operator is
present, their time is used to steer sessions that need steering. More
detailed specs reduce the need for steering. well defined issues with clear
verification criteria can often be fixed without steering. [...] when
looked through the lens of the ultimate objective, the operators can just
obtain more subscriptions (unless they have set a hard budget/limit on that
in their workspace policy I guess). If there are more subscriptions, we need
more hardware to utilize them, then we need enough of a backlog to define
what the agents should be working on. Ultimately, our goal is to bring
everything to the state where the operator is the bottleneck and we've
exhausted the resounable remedies to improve things further."

<!-- cspell:enable -->

Every part of this suite serves one objective and one end state:

- **The objective** is to develop the operator's projects as fast as
  possible. Money is a means: inference and compute can be bought, up to
  the budgets and limits the workspace's policy sets
  ([Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped),
  [Remedies.md → Spend authority](Remedies.md#spend-authority)). Waste is
  still avoided (perishable surplus, idle rentals), but spending less is not
  the goal when it costs speed.
- **Decisions are the ultimate bottleneck.** While present, the operator
  spends their time steering the sessions that need it. Of the four
  capacities, theirs is the only one that cannot be bought.
- **Steering is reduced, not sped up.** Detailed specs, well-defined issues
  with clear verification criteria, policies codified from past sessions and
  an interview ([Operator-Remedies.md](Operator-Remedies.md)), and the
  manager's autonomy each lower the attention a session needs, so the same
  operator sustains more sessions.
- **The other three are grown in a chain.** More inference (subscriptions)
  needs compute to use it, and compute needs a backlog of well-specified work
  to run. Each is grown until the next one binds
  ([Remedies.md → Sizing](Remedies.md#sizing)).
- **The end state** is a fleet where the operator binds and the reasonable
  remedies are exhausted: nothing applicable is left that grows inference,
  compute or backlog, and no remedy that reduces steering is left
  unaddressed. There Agent Harbor reassures instead of naming a deficit
  ([Remedies.md → Near the practical limit](Remedies.md#near-the-practical-limit)).
- **So remedies are ranked** in that order: unblock acquisition, compute and
  backlog first; then reduce what the fleet needs of the operator; at the
  practical limit, reassure ([Remedies.md → Ranking principles](Remedies.md#ranking-principles)).

The fleet manager reasons with this framework through the ah-lib guide
[`Fleet-Economics-For-Managers.md`](../../ah-lib/guides/Fleet-Economics-For-Managers.md),
the agent-facing summary. The specs of this suite stay authoritative; where
the guide and a spec differ, the spec governs and the guide is corrected.

## Summary

An operator's agentic development throughput is bounded by four resources
(the fourth added on 2026-11-24,
[FBAL-AREQ12](#fbal-areq12-operator-capacity-is-the-fourth-capacity), ☐ proposed):

1. **Inference**: the LLM quota on their subscription and API accounts.
2. **Compute**: the executors that run sessions. These are machines the operator
   owns, rented machines, and cloud capacity they hold credits for.
3. **Backlog**: ready work. This means planned milestones whose dependencies are
   done, open issues worth fixing, and approved initiatives waiting for a plan.
4. **Operator**: the operator's capacity to answer, approve, review and decide
   what the sessions need, measured by their reaction time and the time
   sessions spend waiting on them
   ([Operator-Capacity.md](Operator-Capacity.md)).

The fleet completes work at the rate of the scarcest of the four. Surplus in
the others is wasted, and some of it is **perishable**: quota that resets
unused, and rented compute that idles, are lost for good.
[Fleet-Capacity.md](../Fleet-Capacity.md) already raises one signal per
resource. This suite adds four things:

- A **balance model** that puts the four resources in one unit, so the
  operator can see which one binds and how much slack the others have, drawn
  at a glance as the current bottleneck and the four capacities on one scale
  ([Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog)).
- A **fleet popup** that opens from the tray icon and shows the balance and
  the fleet's vital statistics at a glance, and the WebUI's **fleet pulse**
  (the sidebar's top row and its dialog), both presenting one
  [fleet summary](Fleet-Summary.md).
- **Remedies** for each kind of deficit. These are offered, prepared or carried
  out by Agent Harbor: buying LLM capacity, adding or renting compute
  (including the Agent Harbor team's managed TEE-based executors), growing
  the backlog by planning, issue intake and issue-hunting campaigns (whose
  triggers the fleet manager sets up with the operator, _amended
  2026-11-26_), and
  reducing what the fleet needs of the operator by dreaming sessions and an
  operator interview that codifies policy
  ([Operator-Remedies.md](Operator-Remedies.md)).
- A **balance history** that records which resource bound and what was wasted.
- **Fleet economics** built on that history. It measures what each owned host,
  rental and subscription costs per unit of work delivered and where compute
  fell short, and runs **acquisition reviews**: agent sessions that recommend
  how to grow or shrink the fleet by following the workspace's own compute
  acquisition document
  ([Acquiring-Compute.md](../../ah-lib/guides/Acquiring-Compute.md)).

## Authoritative Requirements

<!-- provenance: developer -->

Stated by the operator on 2026-11-09. They govern this suite; milestones refer
to them by ID. [FM-AREQ6](../Manager-Agent.md#fm-areq6-capacity-signals) (the
capacity signals) and [FM-AREQ15](../Manager-Agent.md#fm-areq15-specs-describe-the-product-not-one-operators-fleet)
(specs describe the product, not one operator's fleet) continue to apply.

### FBAL-AREQ1: The balance of inference, compute and backlog is measured and shown

Agent Harbor tells the operator how their available inference, compute and
backlog compare, which of them limits throughput, and how much of the others
goes unused. Rationale: the operator gets the most work done when the three are
in balance. Observed: with ample quota and idle executors but no ready work,
Agent Harbor names the backlog as the limit. Each resource, made the scarcest in
turn, is named the same way.

### FBAL-AREQ2: The tray icon opens a fleet popup

Clicking the Agent Harbor tray icon opens a popup window with more statistics
about the fleet at a glance than the icon and its menu carry, including a
visualization of the balance. Rationale: the tray is where the operator already
looks to see whether their agents are working. Observed: one click on the icon
shows the popup with the balance, on every desktop platform that has a tray.

### FBAL-AREQ3: An inference deficit can be remedied with automated help

When inference is the scarce resource, Agent Harbor offers ways to add LLM
capacity and automates parts of the process of purchasing more accounts.
Rationale: buying and onboarding an account is tedious, so it gets put off while
the fleet idles. Observed: from an inference-deficit notice, the operator
reaches the provider's purchase step with the choice prepared, and the new
account joins rotation without further setup.

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):_
the operator: "the operators can just obtain more subscriptions (unless they
have set a hard budget/limit on that in their workspace policy I guess)". So
buying more inference is a normal remedy whenever the workspace's policy
leaves acquisition open, and is not offered while the policy caps it; the
deficit is then named as one the workspace chose
([Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)).

### FBAL-AREQ4: A compute deficit can be remedied with automated help

When compute is the scarce resource, Agent Harbor offers ways to add compute
and automates them, including renting the managed TEE-based executors that the
Agent Harbor team offers. Rationale: renting compute should be no harder than
noticing the need for it. Observed: from a compute-deficit notice, the operator
can rent a managed executor that enrolls and takes work without manual setup.

### FBAL-AREQ5: A backlog deficit can be remedied with automated help

When the backlog is the scarce resource, Agent Harbor helps grow it: planning
more work, letting the operator tell it about more issues, and running
issue-hunting campaigns that review specs and implementations and subject the
software to QA sessions. Rationale: idle inference and compute are paid for
whether or not there is work for them. Observed: from a backlog-deficit notice,
the operator can start a planning step, an issue intake or a hunting campaign,
and the ready work it produces is counted in the balance.

_Amended 2026-11-26 (☐ proposed):_ the operator: "I think it's the manager
agent job to set up the workspace properly with triggers for issue hunting
campaigns. our guide can provide suggestions and examples. We may have some
default alert that prompts the manager agent to start a conversation when
the backlog runs quite low after a period of plenty". Hunting campaigns run
from the triggers the fleet manager sets up in the workspace with the
operator's agreement, or by hand; the remedies never decide on their own to
hunt. The `backlog.hunt` remedy asks the manager to set the triggers up,
and the default `fleet.backlog_low` alert prompts the same conversation
when ready work runs low after a period of plenty
([Backlog-Remedies.md → Hunt](Backlog-Remedies.md#6-hunt)). Observed: with
a backlog deficit and quota about to reset, no campaign starts until a
trigger the operator agreed to fires; after a period of plenty, a drop in
ready work starts one conversation in which the manager proposes hunting
triggers.

### FBAL-AREQ6: Agent Harbor helps decide how to grow or shrink the fleet

Agent Harbor measures the economic utility of the operator's existing fleet and
helps with the decisions that follow: whether to buy, rent or retire compute
(hardware included), and which LLM subscriptions to add, change or cancel.
Rationale: the operator decided on 2026-11-09 that Agent Harbor can help with
decisions earlier specs had left out of scope, and these decisions use the same
measurements as the balance. Observed: for each owned host, rented executor and
subscription, Agent Harbor shows its cost per session-hour delivered. When a
pool was compute-bound for long enough, an acquisition review recommends what to
do, following FBAL-AREQ8.

### FBAL-AREQ7: Automatic rentals are a policy the user or a workspace admin enables

Agent Harbor rents compute without asking only where the user (for their own
fleet) or a workspace admin (for the workspace) has enabled it in the
configuration. Rationale: renting costs money, so it happens automatically only
by an explicit choice of whoever pays. Observed: with the policy off, a compute
deficit produces an offer and no rental. With it on, rentals stay within the
configured caps
([Compute-Remedies.md → Rental policy](Compute-Remedies.md#rental-policy)).
Whether an executor rented through an untrusted hub may receive work is decided
by [Hub-Trust.md](../Hub-Trust.md) (HTRUST-AREQ1, HTRUST-AREQ2).

### FBAL-AREQ8: Each workspace defines how it acquires compute; agents apply judgement

Circumstances for buying compute differ widely between users, so Agent Harbor
does not decide by formula. It defines the measurements it provides and the
agentic and human procedures every user must define. An ah-lib guide lists the
possibilities to consider and recommends a workspace-specific document stating
how this team or user acquires compute. Agents follow that document with their
own judgement, which leaves room for any situation. Rationale: the operator,
2026-11-09; how one operator obtains compute is explored in that operator's own
documents, not in the product. Observed: with two workspaces whose documents
differ (one rents only, one buys for steady demand), the same measurements lead
to different recommendations, each citing its document. Without a document,
Agent Harbor reports the measurements and asks for one.

### FBAL-AREQ9: An acquisition recommendation becomes an order a person only has to complete

When an acquisition review recommends buying, colocating or leasing a machine,
Agent Harbor turns the recommendation into a prepared order: the vendor, the
lines, each price with its source and date, the delivery or hosting details
from the workspace's compute acquisition document, and an expiry. The order is
raised as an approval request
([Interactive-Login-Requests.md → Approval requests and session capabilities](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5))
that needs `spend.approve`, and `legal.approve` for a contract or lease. The
person completes it on a surface prepared up to the payment, unless the
operator granted the session the payment capability and, for a contract or
lease, the signing capability, in which case the session completes it within
those grants' limits (the payment grant's caps and payees, the signing grant's
counterparties and caps). Rationale: the operator, 2026-11-12: agents carry the
acquisition, and what they may do alone, up to paying, is the operator's grant;
the manager, 2026-11-16 ([Fleet-Economics.md](Fleet-Economics.md)): a contract
or lease also needs the signing capability. Observed: a review recommending a purchase
yields one approval request with the order lines; a session without the
payment capability cannot complete it; it is marked verified when a machine
matching the order enrolls.

### FBAL-AREQ10: A hunted finding is provisional until a test demonstrates it

A suspected issue that a hunting campaign finds is filed through the
workspace's issue filing process with a provisional status. It becomes ready
work only when an adversarial test demonstrates it, and once the issue is fixed
that test stays as a regression test. The mechanism is general: Agent Harbor
applies it to any project a workspace manages, third-party projects included.
Rationale: the operator, 2026-11-14: a finding made by reading is a suspicion
until someone watches it fail, and a fix session spent on a suspicion is
wasted. Observed: every issue a campaign made ready names a test that failed
for the stated reason, and the fix of each ships that test passing.

### FBAL-AREQ11: The fleet summary is specified once and governs the tray popup and the WebUI

<!-- provenance: developer -->

Stated by the operator on 2026-11-24: "I think we can split the "New
Conversation" button into an area that displays something close to the
information that the agent harbor tray icon is supposed to display (number of
active sessions, are we below or above the desired token burn rate, what's the
actual burn rate, etc). [...] we can draw the information as time-series
(similar to a plot). Clicking on this control can open a dialog present
similar information to what we present in the agent harbor popup dialog (the
balance between inference capacity, compute capacity and backlog with the
remedies). When I click one of the factors (e.g. the compute capacity), I can
see some kind of plot showing the CPU utilization on the executors over time,
etc, the CPU induced inference losses, etc. When I click the inference factor,
I can see the idle times where we had CPU capacity, but no accounts to use,
etc. BTW, what I'm describing here shuold be specified once in the spec and it
should govern both the tray icon popup and this popup." Rationale: one
definition keeps the tray and the WebUI from disagreeing. Observed: the WebUI
sidebar's top row shows active sessions and the burn rate against the target
as time series beside a + New button; it opens a dialog with the balance and
remedies; each factor opens its plots over time; the tray popup and the
dialog read the same sources ([Fleet-Summary.md](Fleet-Summary.md)).

<!-- cspell:disable -- FBAL-AREQ12 to FBAL-AREQ16 quote the operator verbatim, typos included -->

### FBAL-AREQ12: Operator capacity is the fourth capacity

<!-- provenance: developer -->

Stated by the operator on 2026-11-24: "In the shared popup design that
appears when I click on the stats indicators and the agent harbor tray, I
actually think that there should 4 compared capacities - the existing ones
(inference, compute, backlog) and a new one called operator capacity.
operator capacity is measured by the reaction time of the operator. If tasks
spend too much time waiting for input this is an indication that the
operator is overwhelmed. We can also measure the time operator spends in
various UI surfaces, how much they have inputed in the system and
potentially how much they have read (this is a bt harder to measure, but it
can be estimated roughly and slighly more accurately when gaze tracking
hardware is available - there is already a spec for this). We can have
metrics for all of these that are ready to export to Prometheus/Grafana -
you can document them in the approprite specs. The 4 capacities can be drawn
as a diagram that ideally looks like a square, but a deficit in one area or
excess in another make the square uneven (does this make sense?). The
proposed ready for management capacity deficits could be dreaming/traiting
sessions, followed by interview of the operator aiming to codify certain
policies of the project in the behavior files of the manager, repo specs or
the workspace knowledge base (a set of wiki-like documents it can maintain in
the workspace, typically made discoverablf from the behavior files as
annotated links, similar to skill files). Make sure to update the specs both
in agent harbor in my dotfiles that currently discuss the capacities to add
the notion of operator capacity."

The balance compares four capacities: inference, compute, backlog and
operator capacity, in the same unit
([Balance-Model.md → Operator supply](Balance-Model.md#operator-supply-o)).
Operator capacity is measured primarily by the operator's reaction time and
the time sessions spend waiting for input, and secondarily by time in
surfaces, input volume and estimated reading, with gaze where eye tracking is
enabled ([Operator-Capacity.md](Operator-Capacity.md)). The fleet summary
draws the four as a square that is even when they balance
([Fleet-Summary.md → The balance square](Fleet-Summary.md#the-balance-square)).
Rationale: when sessions wait on the operator, more quota, compute or ready
work only lengthens the queue, and the operator should see that their
attention is the limit. Observed: with ample quota, executors and ready work
and a scripted operator who answers slower than the target, the operator is
named the binding resource and the square's operator corner is the short
one; the attention signals stay on the operator's machine unless the
operator shares them.

_Amended 2026-11-25:_ the operator chose a fleet dialog that draws the four
as bars on one scale with the throughput as a rule and names the current
bottleneck in a sentence; the square is superseded
([Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog)). The
observation reads the same with the operator's bar the short one.

### FBAL-AREQ13: An operator deficit is remedied by dreaming and an interview that codifies policy

<!-- provenance: developer -->

Stated by the operator on 2026-11-24 (in FBAL-AREQ12: "The proposed ready
for management capacity deficits could be dreaming/traiting sessions,
followed by interview of the operator aiming to codify certain policies of
the project in the behavior files of the manager, repo specs or the
workspace knowledge base [...]"), with two clarifications the same day: "By
dreaming and training, I refer to the practice of examining past sessions to
learn from them" and "The interview can also be informed just from first
principle thinking regarding the software being implemented, aiming to ask
questions that will allow the manager to become more autonomous in the
future".

When operator capacity is the scarce resource, Agent Harbor runs dreaming
sessions that examine past sessions for the decisions the operator keeps
making, and prepares an interview of the operator whose questions come from
those findings or from first-principles analysis of the software being
built. The interview's goal is the manager's autonomy: its answers are
codified as policies in the manager's behavior files, the repository specs
or the workspace knowledge base, so that fewer future questions reach the
operator ([Operator-Remedies.md](Operator-Remedies.md)). Rationale: the
remedy for a scarce operator is needing less of them, not asking them to
answer faster. Observed: after an interview codifies a policy covering the
fleet's most frequent kind of question, sessions of the following week raise
fewer operator items of that kind, and the operator supply grows.

### FBAL-AREQ14: The capacity metrics are ready for Prometheus and Grafana

<!-- provenance: developer -->

Stated by the operator on 2026-11-24 (in FBAL-AREQ12): "We can have metrics
for all of these that are ready to export to Prometheus/Grafana - you can
document them in the approprite specs."

The four capacities, the binding resource, and every operator signal are
metrics with names, types, labels, units and help text, served on the
metrics surfaces of
[Fleet-Observability.md §5.1](../Fleet-Observability.md#51-where-metrics-are-read)
(a Prometheus `/metrics` endpoint and OTLP), with a reference Grafana
dashboard ([§5.2](../Fleet-Observability.md#52-fleet-balance-and-operator-capacity-metrics)).
Rationale: operators who run Prometheus and Grafana watch the fleet there.
Observed: a Prometheus scraping the daemon's endpoint graphs the four
capacities and the operator's response latency with the documented queries;
attention metrics appear only on the operator's own daemon unless they share
them.

### FBAL-AREQ15: Capacity unused while the operator is away is remedied by a policy the manager sets up

<!-- provenance: developer -->

Stated by the operator on 2026-11-25: "One of the possible remedies could be
"set up activities while you are away". This is applicable if any of the
other factors have been underutilized during the hours the operator is not
active. The simplest activity that can be ramped up during such hours are
fixing already filed issues and hunting for more issues", and, the same day:
"Perhaps the remedy should be proposed when there is evidence of
inefficiency and the manager agent should be given a guide how to set up
this sort of policies in agent harbor while taking into account the
specifics of the user fleet/projects/history/etc. The idea here is that the
manager may come up with some kind of custom solution potentially and as
long as this works, the remedy won't be suggested again (because it
measures only the evidence of underutilization)."

When compute or inference goes unused during the hours the operator is away,
Agent Harbor offers a remedy whose action is to ask the fleet manager to set
up away-hours work, with the evidence and a guide to the building blocks
Agent Harbor offers (an alert raised while the operator is away and capacity
is spare, scheduled tasks, issue fixing and issue-hunting campaigns, budget
guards). The remedy is offered on measured evidence only, never on whether a
policy exists, so any policy that uses the capacity, the manager's own
included, ends it ([Away-Hours.md](Away-Hours.md)). Rationale: the operator
reads "the operator is detected inactive and we have space capacity" as an
alert, and the best use of the hours depends on the fleet, its projects and
its history, which the manager can weigh and a fixed policy cannot.
Observed: on a fleet whose machines and quota idle overnight, the remedy is
offered; after the manager sets up work that uses them, the evidence clears
within a week and the remedy is not offered again; a policy that runs but
leaves the capacity idle does not clear it.

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):_
the operator: "You may be right that spending subscriptions during the
offline hours of the operators may just move the spendind around, but when
looked through the lens of the ultimate objective, the operators can just
obtain more subscriptions". The evidence reserves weekly quota for the
operator's own hours only while inference acquisition is capped; while it
is open, quota left unused in the away hours counts in full, and the remedy
also weighs recommending more subscriptions over rationing the ones held
([Away-Hours.md → Inference the operator's hours do not need](Away-Hours.md#inference-the-operators-hours-do-not-need)).

### FBAL-AREQ16: Throughput grows until the operator binds and the reasonable remedies are exhausted

<!-- provenance: developer -->

Stated by the operator on 2026-11-25 (quoted in full under
[Objective and the end state](#objective-and-the-end-state)): "The ultimate
objective of agent harbor is to develop projects as fast as possible. The
ultimate bottleneck is decision making. [...] Ultimately, our goal is to
bring everything to the state where the operator is the bottleneck and we've
exhausted the resounable remedies to improve things further. If this sort of
analysis is not already well integrated in the documetns describing the
balance between the 4 factors in the agent harbor specs and my dotfiles, you
can update them now to capture these clarifications".

Agent Harbor treats inference, compute and backlog as capacities to grow
until the operator binds: inference by more subscriptions unless the
workspace's policy caps acquisition, compute to use the inference, and
ready, well-specified work to keep both busy. Once the operator binds, its
remedies reduce how much steering sessions need: detailed specs,
well-defined issues with clear verification criteria, codified policies and
the manager's autonomy. Remedies are ranked in that order
([Remedies.md → Ranking principles](Remedies.md#ranking-principles)), and
the fleet is reported as near the practical limit only when the operator
binds and no applicable remedy of another capacity and no unaddressed
steering-reduction remedy is left
([Remedies.md → Near the practical limit](Remedies.md#near-the-practical-limit)).
Rationale: decisions are the one input that cannot be bought, so everything
else is grown until they are the limit, and then the need for them is
reduced. Observed: an inference-bound fleet with acquisition open is offered
a subscription, and one whose policy caps acquisition is not; an
operator-bound fleet with high autonomy and a full load but an interview
agenda still open is offered the interview and is not reassured; with the
interview taken and nothing else applicable, it is reassured.

<!-- cspell:enable -->

## Non-Goals

- **Paying and placing orders without a grant.** Agent Harbor enters payment
  details, confirms a charge, places an order or cancels a subscription only in
  a session the operator granted the payment capability, within its limits
  ([Interactive-Login-Requests.md APR-AREQ4, APR-AREQ5](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)).
  Otherwise it prepares each of these up to that step, and a person takes it.
  See [Remedies.md → Spend authority](Remedies.md#spend-authority).
- **API-price dollar figures as spend.** The balance is shown in sessions and
  time. Token costs follow [WUI-AREQ1](../WebUI-PRD.md#wui-areq1):
  subscription-equivalent dollars, savings against API rates, and API-rate
  equivalents only labelled as such. Other money appears only as what the
  operator actually pays: offer list prices where the operator decides
  on an offer ([Remedies.md → Prices](Remedies.md#prices)), and costs from
  prices and inputs the operator has recorded, on the
  [fleet economics](Fleet-Economics.md) page.
- **Creating busywork.** Backlog remedies produce work grounded in specs and
  observed defects. When a hunting campaign stops finding real issues, it stops
  ([Issue-Hunting-Campaigns.md → Yield](Issue-Hunting-Campaigns.md#yield-and-stopping)).

## Documents

| Document                                                 | Owns                                                                                                                                     |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| [Balance-Model.md](Balance-Model.md)                     | Capacity pools, the common unit, the four supplies, the binding resource, deficits, waste, balance history                               |
| [Fleet-Summary.md](Fleet-Summary.md)                     | The fleet summary's content once: vital signs, balance, remedies, drill-downs, losses, data sources and gaps; the WebUI strip and dialog |
| [Fleet-Popup.md](Fleet-Popup.md)                         | The popup window opened from the tray icon: layout, balance visualization, data feed, platform behaviour                                 |
| [Remedies.md](Remedies.md)                               | The remedy record and lifecycle, autonomy levels, spend authority, prices, delivery, REST                                                |
| [Inference-Remedies.md](Inference-Remedies.md)           | Adding LLM capacity: reclaiming accounts, plan upgrades, new subscriptions, the purchase request                                         |
| [Compute-Remedies.md](Compute-Remedies.md)               | Adding compute: reclaiming executors, enrolling owned machines, managed TEE executors, cloud credits                                     |
| [Backlog-Remedies.md](Backlog-Remedies.md)               | Growing ready work: unblocking, planning, issue intake, the hunting request, and the `fleet.backlog_low` alert                           |
| [Operator-Capacity.md](Operator-Capacity.md)             | The operator signals (response latency, waiting, handling, surfaces, input, reading), presence, verdict, privacy                         |
| [Operator-Remedies.md](Operator-Remedies.md)             | Needing less of the operator: delegation, dreaming, the operator interview, codification, the knowledge base                             |
| [Away-Hours.md](Away-Hours.md)                           | Capacity unused while the operator is away: the evidence, the `operator.away_work` remedy, the `fleet.away_spare` condition              |
| [Fleet-Economics.md](Fleet-Economics.md)                 | Cost inputs and measurements, and acquisition reviews that follow the workspace's compute acquisition document                           |
| [Issue-Hunting-Campaigns.md](Issue-Hunting-Campaigns.md) | Campaigns that find issues: spec review, conformance audits, code review sweeps, QA sessions                                             |
| [CLI/fleet.md](../CLI/fleet.md)                          | `ah fleet balance`, `ah fleet remedy`, `ah fleet hunt` and `ah fleet economics`                                                          |

Terms are defined in the [Glossary](../Glossary.md#fleet-balance): **Capacity
Pool**, **Sustainable Sessions**, **Binding Resource**, **Deficit**,
**Perishable Surplus**, **Remedy**, **Purchase Request**, **Managed Executor**,
**Issue-Hunting Campaign**, **Cost per Session-Hour**, **Compute Acquisition
Document**, **Operator Capacity**, **Attention Signals**, **Balance Square**,
**Operator Interview**, **Away Window**, **Away-Hours Policy**; and, under
[Memory & Knowledge](../Glossary.md#memory--knowledge), **Dreaming Session**
and **Workspace Knowledge Base**.

## Relationship to existing specs

- [Fleet-Capacity.md](../Fleet-Capacity.md) owns the three per-resource signals
  (host room, token surplus, backlog pressure) and placement. The balance model
  reads those verdicts and does not redefine them. The operator signals and
  their verdict are [Operator-Capacity.md](Operator-Capacity.md)'s.
- [Manager-Agent.md → FM-AREQ30](../Manager-Agent.md#fm-areq30-self-adjusting-manager-autonomy-driven-by-operator-response-time-and-concurrent-session-count)
  raises the manager's autonomy as the operator's response time grows. It
  reads the response latency Operator-Capacity.md defines.
- [Eye-Tracking.md](../Eye-Tracking.md) supplies the gaze records the reading
  estimate may use, under its own consent.
- [Manager-Agent.md → The fleet manager](../Manager-Agent.md#the-fleet-manager)
  acts on the balance. Its duty to keep the fleet used now covers growing the
  backlog when the backlog is the short side.
- [Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md) owns the
  account windows and each plan's worth (AL-AREQ12). Inference supply and
  inference offers are computed from them.
- [Credentials-Management.md → Multi-Account Selection Policy](../Credentials-Management.md#multi-account-selection-policy)
  spends the quota that exists. This suite decides when to get more.
- [Hub-Trust.md](../Hub-Trust.md) decides who verifies a rented executor's
  attestation and authorizes a hub to use it.
- [Spend-Circuit-Breakers.md](../Spend-Circuit-Breakers.md) and
  [Organizational-Context.md](../Organizational-Context.md) (`spend.approve`,
  `[org.spend]`) bound every remedy that costs money.

## Open Questions

1. **Popup wakes the daemon.** [Fleet-Popup.md](Fleet-Popup.md#when-the-daemon-is-asleep)
   shows the last snapshot and does not start the daemon, consistent with the
   tray. Should explicitly opening the popup start it?
   **Proposed answer (2026-11-19, awaiting the operator):** no. Opening the
   popup does not start the daemon. The approved
   [Fleet-Popup.md](Fleet-Popup.md#when-the-daemon-is-asleep) already gives the
   explicit action, the **Wake Agent Harbor** button, so a glance at the popup
   never costs a daemon start and waking stays one deliberate click. The
   balance feed (FBAL-M3) adds no wake path of its own.
2. **Who sees costs.** [Fleet-Economics.md → Visibility](Fleet-Economics.md#visibility)
   shows money to people who hold `spend.approve`. Should a wider role, such as
   every member of an org, see cost per session-hour without the absolute
   amounts?
3. **Measured power.** [Fleet-Economics.md](Fleet-Economics.md#cost-inputs)
   takes a host's power draw from the operator, or from a power meter the host
   can read (RAPL, a smart plug). Which meters should the first version support?
4. **What limits concurrency on a host.** [Balance-Model.md → Compute supply](Balance-Model.md#compute-supply-c)
   limits an executor's spare sessions by CPU, memory and free slots. An
   alternative under exploration by the operator: storage and RAM, per class of
   project (by footprint and by whether builds run under a resource-lease
   coordinator that turns memory pressure into stalls instead of OOM kills),
   are the limits, and CPU acts only through latency, which shows up as longer
   tasks and as cache losses. Until the measurements settle it, the design
   stays as written.
   **Proposed deferral (2026-11-19, awaiting the operator):** the first
   implementation (FBAL-M1) computes `spare_sessions` as written, by CPU,
   memory and `free_slots`, inside one function of the model that takes the
   executor's measures and footprints and returns its spare sessions. The
   alternative replaces that function and nothing else: the snapshot reports
   sessions, not which limit bound, so the change does not alter the
   [snapshot shape](Balance-Model.md#interfaces). Storage already acts
   through the host-room verdict, which is `full` under 50 GiB free. The
   question is revisited when measurements of per-session storage and memory
   by project class exist. Nothing records them today, and recording them
   needs its own approved proposal.
5. **Operator capacity with several people.** [Balance-Model.md → Operator
   supply](Balance-Model.md#operator-supply-o) sums each answering person's
   supply. Which items count against which person (the one they are routed
   to, or whoever answers), whether a person who may not answer an item (it
   is routed to someone else, or needs a grant they lack) adds supply for it,
   and whether a team sees one square or one per person are open. The plain
   sum assumes that anyone can answer anything: two people of ten sessions
   each give `O = 20` even when every waiting approval can go to only one of
   them. **Proposed answer (2026-11-24, awaiting the operator):**
   items count against the person who answers them, the hub shows one square
   for the workspace, and each person sees their own supply only on their
   own surfaces. **Proposed addition (2026-12-01, awaiting the operator):**
   `O` is the decision load the people can serve given who may answer each
   item (a flow from items to the people eligible for them), which equals the
   sum when everyone may answer everything.
