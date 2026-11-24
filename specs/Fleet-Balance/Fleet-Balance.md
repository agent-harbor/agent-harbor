---
status: Draft
last_updated: 2026-11-24
---

<!-- cspell:ignore shuold -- verbatim operator quotes keep their typos -->

# Fleet Balance

> **Status:** ☐ Proposed, 2026-11-09. Nothing here is implemented. The capacity
> signals this suite builds on are themselves proposed
> ([Fleet-Capacity.md](../Fleet-Capacity.md)). The authoritative requirements
> below are the operator's; everything after them is design, open to review.

## Summary

An operator's agentic development throughput is bounded by three resources:

1. **Inference**: the LLM quota on their subscription and API accounts.
2. **Compute**: the executors that run sessions. These are machines the operator
   owns, rented machines, and cloud capacity they hold credits for.
3. **Backlog**: ready work. This means planned milestones whose dependencies are
   done, open issues worth fixing, and approved initiatives waiting for a plan.

The fleet completes work at the rate of the scarcest of the three. Surplus in
the other two is wasted, and some of it is **perishable**: quota that resets
unused, and rented compute that idles, are lost for good.
[Fleet-Capacity.md](../Fleet-Capacity.md) already raises one signal per
resource. This suite adds four things:

- A **balance model** that puts the three resources in one unit, so the
  operator can see which one binds and how much slack the others have.
- A **fleet popup** that opens from the tray icon and shows the balance and
  the fleet's vital statistics at a glance, and the WebUI's **fleet pulse**
  (the sidebar's top row and its dialog), both presenting one
  [fleet summary](Fleet-Summary.md).
- **Remedies** for each kind of deficit. These are offered, prepared or carried
  out by Agent Harbor: buying LLM capacity, adding or renting compute
  (including the Agent Harbor team's managed TEE-based executors), and growing
  the backlog by planning, issue intake and issue-hunting campaigns.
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

## Non-Goals

- **Paying and placing orders without a grant.** Agent Harbor enters payment
  details, confirms a charge, places an order or cancels a subscription only in
  a session the operator granted the payment capability, within its limits
  ([Interactive-Login-Requests.md APR-AREQ4, APR-AREQ5](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)).
  Otherwise it prepares each of these up to that step, and a person takes it.
  See [Remedies.md → Spend authority](Remedies.md#spend-authority).
- **API-price dollar figures.** [WUI-AREQ1](../WebUI-PRD.md#wui-areq1-no-dollar-costs-in-the-ui)
  still holds. The balance is shown in sessions and time. Money appears only as
  what the operator actually pays: offer list prices where the operator decides
  on an offer ([Remedies.md → Prices](Remedies.md#prices)), and costs from
  prices and inputs the operator has recorded, on the
  [fleet economics](Fleet-Economics.md) page.
- **Creating busywork.** Backlog remedies produce work grounded in specs and
  observed defects. When a hunting campaign stops finding real issues, it stops
  ([Issue-Hunting-Campaigns.md → Yield](Issue-Hunting-Campaigns.md#yield-and-stopping)).

## Documents

| Document                                                 | Owns                                                                                                                                     |
| -------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| [Balance-Model.md](Balance-Model.md)                     | Capacity pools, the common unit, the three supplies, the binding resource, deficits, waste, balance history                              |
| [Fleet-Summary.md](Fleet-Summary.md)                     | The fleet summary's content once: vital signs, balance, remedies, drill-downs, losses, data sources and gaps; the WebUI strip and dialog |
| [Fleet-Popup.md](Fleet-Popup.md)                         | The popup window opened from the tray icon: layout, balance visualization, data feed, platform behaviour                                 |
| [Remedies.md](Remedies.md)                               | The remedy record and lifecycle, autonomy levels, spend authority, prices, delivery, REST                                                |
| [Inference-Remedies.md](Inference-Remedies.md)           | Adding LLM capacity: reclaiming accounts, plan upgrades, new subscriptions, the purchase request                                         |
| [Compute-Remedies.md](Compute-Remedies.md)               | Adding compute: reclaiming executors, enrolling owned machines, managed TEE executors, cloud credits                                     |
| [Backlog-Remedies.md](Backlog-Remedies.md)               | Growing ready work: unblocking, planning, issue intake, and when hunting is chosen                                                       |
| [Fleet-Economics.md](Fleet-Economics.md)                 | Cost inputs and measurements, and acquisition reviews that follow the workspace's compute acquisition document                           |
| [Issue-Hunting-Campaigns.md](Issue-Hunting-Campaigns.md) | Campaigns that find issues: spec review, conformance audits, code review sweeps, QA sessions                                             |
| [CLI/fleet.md](../CLI/fleet.md)                          | `ah fleet balance`, `ah fleet remedy`, `ah fleet hunt` and `ah fleet economics`                                                          |

Terms are defined in the [Glossary](../Glossary.md#fleet-balance): **Capacity
Pool**, **Sustainable Sessions**, **Binding Resource**, **Deficit**,
**Perishable Surplus**, **Remedy**, **Purchase Request**, **Managed Executor**,
**Issue-Hunting Campaign**, **Cost per Session-Hour**, **Compute Acquisition
Document**.

## Relationship to existing specs

- [Fleet-Capacity.md](../Fleet-Capacity.md) owns the three per-resource signals
  (host room, token surplus, backlog pressure) and placement. The balance model
  reads those verdicts and does not redefine them.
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
