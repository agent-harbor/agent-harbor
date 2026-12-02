---
status: Draft
last_updated: 2026-11-25
---

# Fleet Economics

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ6](Fleet-Balance.md#fbal-areq6-agent-harbor-helps-decide-how-to-grow-or-shrink-the-fleet).
> Part of the [Fleet Balance](Fleet-Balance.md) suite.

## Summary

The [balance history](Balance-Model.md#balance-history) says which resource
bound and what went unused. Fleet economics adds what each part of the fleet
costs, and defines the **measurements** an operator needs to decide how to grow
or shrink the fleet:

- each owned host's, rented executor's and subscription's **cost per
  session-hour** delivered, and its utilization;
- what idle and expired capacity cost;
- per pool, the **unmet demand**: how often and by how much compute was short,
  and whether the shortage was steady or came in bursts.

It does not define a rule that turns them into a decision. Whether to buy, rent,
colocate or retire depends on circumstances that differ enormously between
users: budgets, physical space, procurement, data rules, platforms. Each
workspace (or person) describes its own in a **compute acquisition document**,
written with the ah-lib guide
[Acquiring-Compute.md](../../ah-lib/guides/Acquiring-Compute.md). An
**acquisition review**, an agent session, reads the measurements and that
document and recommends what to do, following the document's agentic and human
procedures. Agent Harbor prepares decisions. People order, sign and cancel.

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted))._
The operator: "the operators can just obtain more subscriptions (unless they
have set a hard budget/limit on that in their workspace policy I guess). If
there are more subscriptions, we need more hardware to utilize them, then we
need enough of a backlog to define what the agents should be working on."
The measurements serve the suite's objective, speed
([Fleet-Balance.md → Objective and the end state](Fleet-Balance.md#objective-and-the-end-state)),
so they answer two questions, in this order:

1. **Is the fleet held back by something money can fix?** Hours in which
   inference, compute or backlog bound are the case for growing it, within
   the workspace's budgets and policies. Hours in which the operator bound
   are not: their remedy is less steering, never more machines or
   subscriptions.
2. **Which way of growing it, and what to release?** Cost per session-hour
   chooses among options that give the same throughput, and finds capacity
   that idles. It does not decide whether to grow: a cheaper fleet that
   delivers less is not the objective.

The chain links the reviews: inference added while acquisition is open
([Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped))
moves the next deficit to compute, so an acquisition review counts the
compute the planned inference would need, and recommends nothing that the
backlog could not keep busy (the next resource binds,
[Remedies.md → Sizing](Remedies.md#sizing)).

## Cost inputs

| Resource         | Inputs                                                                                                                                                                                                                             | Source                                                                                                                                                                 |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Owned executor   | Purchase price and date, service life (default 36 months), residual value (default 0), average power draw, electricity tariff, fixed monthly upkeep (hosting, network share), optional operator hours per month at an hourly value | Entered by the operator per executor. Power draw can instead come from a meter                                                                                         |
| Managed executor | Actual charges per executor                                                                                                                                                                                                        | The platform's usage ledger                                                                                                                                            |
| Cloud executor   | Charges reported by the adapter, or the adapter's hourly rate × running hours                                                                                                                                                      | The cloud VM adapter ([Cloud-VM-Adapters.md](../Cloud-VM-Adapters.md))                                                                                                 |
| Subscription     | Plan price per month (`plan_price_usd_month`) plus extra-usage charges                                                                                                                                                             | The account configuration ([Account-Limits-Dashboard.md → AL-AREQ12](../Account-Limits-Dashboard.md#al-areq12-what-each-plan-is-worth-from-the-operators-own-traffic)) |

- **Power.** A host that can read its own draw reports it with its heartbeat,
  from a CPU energy counter (RAPL on Linux, the SMC on Apple silicon) or from a
  smart plug the operator assigns to it. A measured draw replaces the entered
  average from the day it starts.
- **Currency.** Each org has one reporting currency (`fleet.economics.currency`).
  Inputs are recorded in it, except the subscription price, which the account
  configuration keeps in US dollars (`plan_price_usd_month`). When the
  reporting currency is not the dollar, the org records a dollar exchange
  rate with its inputs, kept with their history like every input, and a
  period converts each dollar figure at the rate that held then.
- **Missing inputs.** A host without a purchase price contributes only its power
  and upkeep, and every figure that depends on it is marked incomplete. No input
  is ever guessed.
- **Storage.** Inputs are org data on the server, edited in the WebUI's economics
  page or with `ah fleet economics set`
  ([CLI/fleet.md](../CLI/fleet.md#ah-fleet-economics)), and kept with their
  history so that past periods are reported at the inputs that held then.

## Measures

For a period `P` (default the last 90 days):

```text
owned_cost_h   = (purchase_price − residual) / service_life_months × months(P ∩ life_h)
               + power_kwh(P) × tariff
               + upkeep_per_month × months(P ∩ owned_h)
               + operator_hours × hourly_value × months(P ∩ owned_h)
delivered_h    = session-hours executor h ran in P
capacity_h     = sustainable sessions of h × hours(P)      (Balance-Model.md § Compute supply)
utilization_h  = delivered_h / capacity_h
cost_per_sh_h  = cost_h / delivered_h
```

`owned_h` is the time from the host's purchase date until it leaves the
fleet, and `life_h` its first `service_life_months` from the purchase date:
a host bought half-way through `P` is charged half of `P`'s depreciation,
and a host past its service life is charged none.

- **Cost per session-hour** is computed in the same way for managed and cloud
  executors (charges over delivered session-hours) and for subscriptions (price
  and extra usage over the session-hours the account's quota served).
- **Cost of waste.** For idle rented hours, it is their charges. For quota that
  expired, it is the expired share of the account's pricing window times its
  price per window $P_w$, both as
  [Credentials-Management.md → Plan cost](../Credentials-Management.md#mas-plan-cost)
  defines them: the weekly window when the account has one, else its longest
  window. The account's other windows (a 5-hour window beside the weekly one)
  are limits on the same purchase: their expiry is reported in session-hours
  ([Balance-Model.md → Perishable surplus](Balance-Model.md#perishable-surplus))
  and is not priced, so a month of unused quota costs at most the plan's price.
  For idle owned hosts, it is their power and upkeep while idle. Idle owned
  hosts are reported separately because their purchase cost is already spent.
- **Fleet total.** Total cost, total delivered session-hours and their ratio,
  with the share of each resource kind.
- **Unmet demand**, per pool. For every balance sample in which compute bound
  the pool, the deficit in sessions × the sample's duration gives the unmet
  session-hours. They are reported as a daily profile (hours short, and by how
  many sessions), with the share of days that had any, so a reader can tell a
  steady shortage from bursts.
- **Rental equivalent**, per pool. What covering the unmet demand with each
  rental option available to the workspace would have cost at its current
  rate. It is a reference point for the review, not a verdict.

## Acquisition reviews

An acquisition review is a short agent session whose prompt is the
measurements over the review period, the workspace's compute acquisition
document (`fleet.compute-acquisition.guide-path`), its decision log, and the
current fleet inventory. The agent uses its own judgement within the document.
Its output is a written recommendation: what it relied on, the options it
compared, what it recommends and why, and which steps the document assigns to
agents and to people. The recommendation is filed where the document says, and
offered as a remedy ([Remedies.md](Remedies.md)).

- **When it runs.** When the document's triggers say so. Without triggers, it
  runs when a pool has been compute-bound on at least a quarter of the days of
  the last 30, when rented compute idled for a significant share of its hours,
  or on request (`ah fleet economics review`).
- **What it may do.** The agentic procedures of the document, within Agent
  Harbor's limits: research prices and offers with sources and dates, draft
  comparisons and purchase requests, prepare an enrollment or a retirement plan,
  propose a change to the [rental policy](Compute-Remedies.md#rental-policy).
  Renting itself happens only under that policy. Ordering hardware and signing a
  contract or lease are done by a person, unless the operator granted the
  session the payment capability and, for a contract or lease, the signing
  capability, within their limits
  ([Interactive-Login-Requests.md APR-AREQ4, APR-AREQ5](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5));
  retiring a machine is never done by an agent.
- **Without a document.** The review reports the measurements, recommends only
  free remedies, and asks the developer to write the document, citing the guide.
- **When the evidence outruns the document.** The review says so, recommends
  within the document's limits, and proposes an amendment for the developer.

| Action                         | Generated when                                        | Highest autonomy | Steps                                                                                       |
| ------------------------------ | ----------------------------------------------------- | ---------------- | ------------------------------------------------------------------------------------------- |
| `compute.acquisition_review`   | A review's trigger fires                              | `execute`        | Runs the review session. Its recommendation becomes the remedy below                        |
| `compute.acquire`              | A review recommends adding compute other than renting | `prepare`        | What the document's agentic procedures allow, then the human procedures as an inbox request |
| `release.retire_owned`         | A review recommends retiring an owned machine         | `recommend`      | The plan for moving its work, wiping and disposal, for the people the document names        |
| Inference options and releases | [Inference-Remedies.md](Inference-Remedies.md)        | as there         | Ordered by cost per session-hour when prices are known                                      |

## Report and visibility

- **Surfaces.** The WebUI's fleet economics page shows the totals, one row per
  executor, rental and subscription, unmet demand and its rental equivalent per
  pool, the cost of waste over time, and the latest acquisition review. `ah fleet economics` prints the same, and its
  `--json` and `--csv` exports carry every input and measure for the operator's
  own analysis.
- <a id="visibility"></a>**Visibility.** Amounts of money are shown only to
  people who hold `spend.approve`
  ([Organizational-Context.md → Request categories](../Organizational-Context.md#request-categories)).
  Others see utilization and session-hours. The popup, notifications and session
  views never show these amounts; their own money is the subscription-equivalent
  and saving figures of
  [WUI-AREQ1](../WebUI-PRD.md#wui-areq1).
- **Prices paid.** Every amount on these surfaces comes from prices and charges
  the operator actually pays, never from token prices.

## Testing Strategy

- **Measures.** Table-driven tests of every formula with fixture inputs and
  history, including a missing purchase price (marked incomplete, not guessed),
  measured power replacing the entered draw, and an input changed mid-period.
- **Unmet demand.** Fixture histories with a steady shortage, bursts and none
  produce the expected daily profiles and day shares.
- **Reviews.** A review session over fixture measurements receives the
  configured document and decision log in its prompt. Without a document it
  recommends only free remedies and cites the guide. Its recommendation never
  produces an order, a contract or a retirement, only a `prepare` or
  `recommend` remedy, and any rental goes through the rental policy.
- **Visibility.** A principal without `spend.approve` receives no currency amount
  from the REST resource, the CLI or the page.
