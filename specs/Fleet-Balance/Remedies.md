---
status: Approved
last_updated: 2026-12-17
---

<!-- cspell:ignore autonous resounable -- the operator's verbatim quotes keep their typos -->

# Remedies

> **Status:** ✓ Approved by the operator, 2026-11-26 (FBAL-M0): "Approve,
> with both fixes" (the fixes are in [Balance-Model.md](Balance-Model.md)).
> Proposed 2026-11-09. Serves
> [FBAL-AREQ3](Fleet-Balance.md#fbal-areq3-an-inference-deficit-can-be-remedied-with-automated-help),
> [FBAL-AREQ4](Fleet-Balance.md#fbal-areq4-a-compute-deficit-can-be-remedied-with-automated-help) and
> [FBAL-AREQ5](Fleet-Balance.md#fbal-areq5-a-backlog-deficit-can-be-remedied-with-automated-help),
> and (☐ amended, proposed 2026-11-24)
> [FBAL-AREQ13](Fleet-Balance.md#fbal-areq13-an-operator-deficit-is-remedied-by-dreaming-and-an-interview-that-codifies-policy).
> Part of the [Fleet Balance](Fleet-Balance.md) suite.
>
> ✓ Five amendments approved by the operator, 2026-12-10 (relayed by
> agent-upgrades): the lifecycle's transitions (2026-11-30: ranked out,
> declined, a cancelled or expired request), ranking out keeping the id
> (2026-11-30), an action's own verification with its `inconclusive` end
> (2026-12-05), condition 4 of `near_limit` counting any pool (2026-11-30),
> and an action's default autonomy below its highest (2026-12-01). The
> admission reserve (2026-11-30) is not among them: it waits for the rental
> plan.

## Summary

A **remedy** is a proposed action that grows the binding resource of a pool, or
releases perishable surplus that nothing can use. The server generates remedies
from the [balance model](Balance-Model.md), ranks them, and offers the best ones.
Depending on the action, it then carries them out, or prepares them up to the
step a person must take. This document defines what all remedies share: the
record, the lifecycle, how much Agent Harbor may do on its own, who may approve
spending, and how prices are shown. The actions themselves are catalogued by
resource:

- [Inference-Remedies.md](Inference-Remedies.md)
- [Compute-Remedies.md](Compute-Remedies.md)
- [Backlog-Remedies.md](Backlog-Remedies.md)
- [Operator-Remedies.md](Operator-Remedies.md) (_amended 2026-11-24_):
  delegating answers, preferring work that needs the operator least,
  dreaming sessions, the operator interview, and codifying its answers
- [Away-Hours.md](Away-Hours.md) (_approved 2026-11-26_): `operator.away_work`,
  offered on evidence that compute or inference went unused while the
  operator was away; it asks the fleet manager to set up away-hours work

## The remedy record

```text
Remedy
  id            rem_<ulid>
  kind          inference | compute | backlog | operator | release
  action        catalog name, e.g. inference.upgrade_plan, compute.rent_managed, backlog.hunt,
                operator.interview
  pool          the capacity pool it serves (Balance-Model.md § Capacity pools)
  condition     correlation id of the deficit, perishable surplus or evidence it answers,
                e.g. balance:deficit:any:backlog, balance:unknown:any,
                balance:away-capacity-unused
  options       1–2 concrete choices, each with:
                  effect_sessions   expected change in the pool's supply (sustainable sessions)
                  time_to_effect    expected delay until the supply changes
                  price             optional; see Prices
                  detail            action-specific (plan, machine class, campaign kind, …)
  autonomy      recommend | prepare | execute     (see Autonomy)
  status        see Lifecycle
  accepted_by   the person who accepted it, or the configuration policy it ran under
  evidence      ids of what it produced: requests, sessions, accounts, executors, issues
  created_at, updated_at
```

`release` remedies give capacity back: stopping a rented executor that idles,
downgrading or cancelling a subscription whose quota has gone unused for
several windows, and retiring an owned machine an acquisition review recommends
retiring. They are generated from perishable surplus and from
[fleet economics](Fleet-Economics.md), not from deficits. Lasting additions,
such as buying a machine, likewise come from an
[acquisition review](Fleet-Economics.md#acquisition-reviews) of the history
(`compute.acquire`), never from a single deficit.

## The summary line

Every offered remedy carries a **`summary`**: one line, rendered by the
server in the operator's words, that the fleet summary's presentations list
under the bottleneck ([Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog)).
The operator, 2026-11-25 (verbatim): "The remedies should also be described
in a different language such as "Make agent harbor more autonous by ..."".
So a summary names **the outcome the operator wants first, then the
action**:

```text
summary = <outcome> " by " <what Agent Harbor or the operator does, as a gerund phrase>
```

One outcome per kind (and `backlog.unblock`, whose outcome is the sessions it
frees), so a glance at the list says what each line buys:

| Remedies                       | Outcome                           | Example                                                                                           |
| ------------------------------ | --------------------------------- | ------------------------------------------------------------------------------------------------- |
| `operator.*` (but `away_work`) | Make Agent Harbor more autonomous | Make Agent Harbor more autonomous by letting the manager answer routine permission prompts        |
| `operator.away_work`           | Use the hours you're away         | Use the hours you're away by asking the manager to plan for them (about 60 session-hours a night) |
| `backlog.unblock`              | Get _n_ sessions moving again     | Get 13 sessions moving again by answering them                                                    |
| the other `backlog.*`          | Keep the fleet busy               | Keep the fleet busy by planning the next milestone: 3 approved specs wait for a plan              |
| `inference.*`                  | Get more quota                    | Get more quota by signing in to review-pool again                                                 |
| `compute.*` (adding machines)  | Get more throughput               | Get more throughput by renting a managed 16-core machine for 4h (about 4 more sessions)           |
| `compute.acquisition_review`   | Decide how to grow the fleet      | Decide how to grow the fleet by reviewing the last month's compute-bound hours                    |
| `release.*`                    | Stop paying for idle capacity     | Stop paying for idle capacity by stopping rent-01, idle 1.4 h                                     |

The rules: no price in the line (prices stay on the remedy's page,
[§ Prices](#prices)); at most about 100 characters; the action's own numbers
where they say what it buys ("about 4 more sessions"); the same words in
every presentation, because the server renders them. The phrases of the
operator's own actions are in
[Operator-Remedies.md → Catalogue](Operator-Remedies.md#catalogue).

## Ranking principles

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted))._
The operator: "Ultimately, our goal is to bring everything to the state
where the operator is the bottleneck and we've exhausted the resounable
remedies to improve things further." The objective is speed
([Fleet-Balance.md → Objective and the end state](Fleet-Balance.md#objective-and-the-end-state)),
and the operator's decisions are the one capacity money cannot add. So the
remedies move the bottleneck towards the operator, then shrink what the
operator is needed for:

1. **Grow what can be grown.** While inference, compute or backlog binds,
   its remedies come first: more subscriptions while acquisition is open
   ([Inference-Remedies.md → Acquisition open or capped](Inference-Remedies.md#acquisition-open-or-capped)),
   compute to use the inference, and ready, well-specified work to keep
   both busy. They are sized so that each stops where the next resource
   would bind ([§ Sizing](#sizing)), so the chain advances one link at a
   time.
2. **Need less of the operator.** Once the operator binds, the remedies
   reduce the steering a session needs:
   [Operator-Remedies.md](Operator-Remedies.md)'s delegation, dreaming,
   interview and autonomy changes, and the backlog remedies that make work
   need less steering: plans from detailed specs, and issues with clear
   verification criteria (a hunted issue becomes ready only with a failing
   test, [FBAL-AREQ10](Fleet-Balance.md#fbal-areq10-a-hunted-finding-is-provisional-until-a-test-demonstrates-it)).
   None asks the operator to answer faster.
3. **Reassure at the limit.** When the operator binds and nothing reasonable
   is left, the presentations say so ([§ Near the practical limit](#near-the-practical-limit)).

A capacity held down by the workspace's own cap is not a remedy target: the
bottleneck names the cap, and only the free remedies within it are offered.
[§ Ranking](#ranking) orders the remedies within these steps.

## Near the practical limit

The operator, 2026-11-25 (verbatim): "I guess the autonomy metric
("resolved without you") can also inform how we frame the remedies that we
suggest. If this metric is already very high, and the operator attention
seem to be the limiting factor and the operator is already putting in a lot
of hours, etc, we can say something reassuring that the fleet is already
operating near what's practically possible".

The fleet is **near the practical limit** when, over the operator's activity
span ([Fleet-Summary.md → The dialog](Fleet-Summary.md#the-dialog), the last
7 days by default), all four hold (the fourth _amended 2026-11-25_,
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):

1. **The operator binds** the pool `any` (alone or with another capacity).
2. **Resolved without you is high**: the blocked items answered by the
   fleet manager or an automatic answer are at least
   `fleet.balance.operator.near-limit-autonomy` (default `0.8`) of all
   answered items, over at least 20 of them
   ([Fleet-Summary.md → The operator's numbers](Fleet-Summary.md#the-operators-numbers)).
3. **The operator already puts in a full load**: their active time is at
   least `fleet.balance.operator.healthy-active-hours` (default `25` per 7
   days, scaled to the span; at the prior 40 active minutes per present
   hour of [Balance-Model.md → Operator supply](Balance-Model.md#operator-supply-o)
   that is about 37 present hours a week).
4. **The reasonable remedies are exhausted** (the operator: "we've
   exhausted the resounable remedies to improve things further"):
   - no remedy of another kind applies to any pool: no `inference.*`,
     `compute.*` or `backlog.*` remedy (but `backlog.unblock`) and no
     `operator.away_work` is open, where a remedy kept from the offers only
     by the workspace's cap ([§ Ranking principles](#ranking-principles))
     does not count. A remediable deficit in one pool (macOS work with no
     macOS executor) keeps the fleet at `remedies-left` however the operator
     binds `any` (✓ approved 2026-12-10); and
   - no steering-reduction remedy is unaddressed: no `operator.*` remedy
     (but `away_work`) is `proposed`, `offered` or snoozed by a dismissal.
     One that ended `done`, `verified`, `unverified` or under a standing
     "Don't suggest this again" rule is addressed.

Then the fleet runs close to what is practically possible: more of the
operator's time is not a remedy, the manager already handles most of what
reaches it, and nothing reasonable is left to try. The state is
`near-practical-limit`. When 1 to 3 hold and 4 does not, the state is
`remedies-left`; otherwise it is `normal`. The presentations, at
`near-practical-limit`:

- **Reassure** instead of naming a deficit: "The fleet is running close to
  what's practically possible: the manager already resolves _s_% of blocked
  sessions on its own, and you've been active _h_ h over _the span_.", then
  the bottleneck sentence in the secondary text and "That is expected at
  this level of autonomy."
- **Do not ask the operator to answer faster**: `backlog.unblock` is not
  offered, and "Nothing to do: this is a healthy load." takes the remedies'
  place.

**Release remedies stand apart** (_settled 2026-11-25_, the operator: "Own
'Going to waste' line"). A `release.*` remedy gives back capacity nothing
uses; it does not raise throughput or move the fleet toward the limit. So
in every state, `near-practical-limit` included, the presentations never
list it among the remedies or under "What's left before the practical
limit": it has its own line under a **Going to waste** label below them
(under "Nothing to do: this is a healthy load." near the limit), and it
does not count against condition 4.

**Away hours' unused capacity is waste** (_amended 2026-11-26_, the
operator: "what truly was wasted was the CPU capacity for example. The
things that triggered the suggestion of the remedy in the first place.").
While `operator.away_work` is offered, its remedy line stays the action
("… plan for them") and the resources whose unused share raised it are listed
as going to waste, in their own terms: "Machine capacity unused while
you're away, about 45 session-hours a night", "Inference quota unused
while you're away, …" ([Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)).
They follow the perishable surplus in the list, so the summary never says
"Nothing is going to waste" while the away remedy is open.

At `remedies-left` (_amended 2026-11-25_), the operator already gives a
full load and the manager already resolves most items, but the fleet has
not reached the limit: the bottleneck sentence stands, `backlog.unblock` is
not offered, and the remaining remedies are listed under "What's left
before the practical limit", ranked by [§ Ranking principles](#ranking-principles),
the first one highlighted. (Before this amendment, the reassurance showed
at 1 to 3 with the remaining remedies under "If you have time".)

The server computes the state with the snapshot (the operator block's
`verdict` gains `near_limit`, ☐ with G2; _amended 2026-11-25:_ its value is
the state, `normal`, `remedies-left` or `near-practical-limit`) and ranks
remedies accordingly; until it does, the presentations compute it from G7
and G8 (`practicalLimit` in `webui/shared/src/lib/fleet-summary/operator-numbers.ts`)
and the open remedies they list (☐ condition 4 is not yet computed there).

## Away hours

Capacity left unused while the operator is away has its own evidence and
remedy, `operator.away_work`, specified in [Away-Hours.md](Away-Hours.md).

## Lifecycle

```mermaid
stateDiagram-v2
  [*] --> proposed
  proposed --> offered: ranked into the top offers
  offered --> proposed: ranked out of the top offers
  proposed --> expired: its condition clears
  offered --> accepted: a person accepts, or a policy admits it
  offered --> dismissed: a person dismisses it
  offered --> expired: its condition clears
  accepted --> in_progress
  in_progress --> waiting_on_person: a step only a person can take
  waiting_on_person --> in_progress: the request completes
  in_progress --> dismissed: the person declines it
  waiting_on_person --> dismissed: the person declines it
  waiting_on_person --> failed: the request is cancelled or expires
  in_progress --> done: every step finished
  in_progress --> failed
  done --> verified: the pool's supply moved
  done --> unverified: verification window passed without the move
  done --> inconclusive: the action's own verification could not judge
  verified --> [*]
  unverified --> [*]
  inconclusive --> [*]
  failed --> [*]
  dismissed --> [*]
  expired --> [*]
```

- **Waiting on a person.** A step that needs a login, a payment or a decision
  raises a durable request in the inbox and parks the remedy, as a
  `LoginRequest` parks its requester
  ([Interactive-Login-Requests.md](../Interactive-Login-Requests.md#the-login-as-inbox-task-model)).
  The remedy resumes when the request completes and fails when it is cancelled
  or expires. A person who declines the decision, in the request or in the
  conversation the remedy runs in, dismisses the remedy, with the same snooze
  as a dismissal of the offer.
- **Ranking out.** An offered remedy that falls out of the top offers while its
  condition holds goes back to `proposed`, keeping its id, and its
  notification is retracted; it is offered again under the same id when it
  ranks back in (✓ approved 2026-12-10).
- **Verification.** A remedy is `verified` when its artifact exists and the
  pool's supply has grown by at least half the chosen option's `effect_sessions`
  within `fleet.balance.verify-window` (default 2 hours, or 24 hours for
  campaigns, or 7 days for operator remedies, whose effect shows only as new
  sessions meet the codified policies). The artifact is an account in rotation, an executor that has run a
  session, or ready work that has been counted. Otherwise it ends `unverified`.
  Unverified remedies lower the ranking of their action for that pool until the
  next success, so an action that does not help stops being offered first.
  An action's catalogue may define its own verification instead;
  [Away-Hours.md → Lifecycle](Away-Hours.md#lifecycle) does, and adds the
  `inconclusive` end for a window whose evidence cannot judge the remedy.
- **Running an accepted action.** _Choice 2026-12-17 (decided by
  agent-upgrades for FBAL-M5; ☐ not yet approved by the operator):_ an
  accepted remedy's action is carried out by the **action runner** of its
  action. The server stores `offered → accepted` (with `accepted_by` and the
  chosen option) and `accepted → in_progress` before it calls the runner, so
  a second accept of the same remedy is refused by the lifecycle. At
  `execute` the runner carries the action out; at `prepare` it prepares the
  action up to the step a person takes
  ([§ Autonomy](#autonomy)). For `operator.away_work`, which runs inline
  ([Away-Hours.md → The remedy](Away-Hours.md#the-remedy-operatoraway_work)),
  preparing opens the Manager conversation with the prepared request
  ([Away-Hours.md → The action](Away-Hours.md#the-action-a-request-to-the-fleet-manager),
  [Fleet-Summary.md → Remedies](Fleet-Summary.md#remedies)). Its states
  follow its own table ([Away-Hours.md → Lifecycle](Away-Hours.md#lifecycle));
  the `prepare` rule below applies to the other kinds. The runner's answer
  moves the record:
  - it finished every step: `in_progress → done`, and verification follows
    as above;
  - it failed: `in_progress → failed`;
  - the action is still in flight: the record stays `in_progress`, with the
    ids of what it has produced so far in `evidence`, until the runner
    reports one of the other answers;
  - a step only a person can take, which is where every `prepare`-level
    action stops: `in_progress → waiting_on_person`, with the request's id
    in `evidence`, as in Waiting on a person above.

  Each move is a stored state change, so it is a key event and a `remedy`
  event like any other. The runner sets only the status and `evidence`. When
  the server starts, a record left `in_progress` whose runner is gone moves
  to `failed`, with `interrupted` in its `evidence`; a runner may add
  resumption later. Until the catalogue actions are implemented by their own
  plans, no runner exists outside tests.

## Autonomy

| Level       | Agent Harbor does                                                   | The person does                                 |
| ----------- | ------------------------------------------------------------------- | ----------------------------------------------- |
| `recommend` | Names the action, its expected effect and where to do it            | Everything                                      |
| `prepare`   | Every step up to the one that needs a person, then raises a request | The decision, login or payment, in that request |
| `execute`   | The whole action, then reports it                                   | Nothing; may reverse it                         |

Each action in the catalogues declares the highest level it supports, and
its default level when that is lower than the highest. The operator sets an
action's level, up to its highest, with
`fleet.balance.remedies.<action>.autonomy`; a level above the highest is
refused. _Amended 2026-12-01 (✓ approved 2026-12-10): the default level._ An action runs
at `execute` only when all of these hold:

- it is free, or it costs money under a **remedy policy** (below);
- it is reversible or self-limiting, such as a rental that auto-stops when idle;
- the principal that runs it holds the grants it needs, such as `task.create`
  for a planning session started by the fleet manager
  ([Organizational-Context.md → Request categories](../Organizational-Context.md#request-categories)).

_Choice 2026-12-17 (decided by agent-upgrades for FBAL-M5; ☐ not yet approved
by the operator):_ the key is read with the rest of `[fleet-balance]`
([Configuration.md → `[fleet-balance]` Section](../Configuration.md#fleet-balance-section)),
as `[fleet-balance.remedies.<category>.<name>] autonomy`. An action runs at
its configured level, else its default level, else its highest. A configured
level above the action's highest is an error reported, naming its key, when
the configuration is loaded and by `ah health`; the action runs at its
default level, and the rest of the configuration loads, as for the burn
priors. An action name that matches no action is an unknown key of
`[fleet-balance]` and, like that section's other unknown keys, fails the
schema validation of the whole configuration load.

## Spend authority

- Accepting an option that has a price is a `spend.approve` request. Only a
  person who holds the grant, within their `[org.spend]` envelope, can accept it.
  The fleet manager never exercises `spend.approve` on its own authority
  ([Organizational-Context.md → Consent-boundary mapping](../Organizational-Context.md#consent-boundary-mapping)).
- A **remedy policy** in the configuration lets a costing action run at
  `execute`. The user enables it in their user scope for their own fleet, or a
  workspace or org admin enables it in the DB workspace or org scope. It caps
  the monthly amount and the units held at once. Policies are security-critical
  keys, so a repository's configuration can only narrow them. Spending under a
  policy is charged to the [Spend-Circuit-Breakers.md](../Spend-Circuit-Breakers.md)
  budgets of the scope that enabled it, and when a cap is reached the action
  falls back to `prepare`. Renting executors is the action that has one
  ([Compute-Remedies.md → Rental policy](Compute-Remedies.md#rental-policy)).
- **Admission reserves.** The server admits a policy action in one
  transaction per enabling scope that checks the caps and reserves, before
  anything is provisioned, one unit and the option's highest cost to the end
  of the month, as dispatch admission reserves spend
  ([Spend-Circuit-Breakers.md](../Spend-Circuit-Breakers.md)). Concurrent
  admissions therefore cannot pass the caps together. A failed provisioning
  releases its reservation; a held unit's reservation is replaced by its
  metered charges as they are reconciled, and released when it is terminated
  (☐ Proposed 2026-11-30). Its verification,
  `test_concurrent_rental_admissions_never_pass_the_caps`, waits under
  FBAL-M4's Deferred work in
  [the Fleet-Balance plan](../../milestones/2026-11-18-Fleet-Balance-Feed.milestones.org)
  for the rental plan.
- No remedy policy makes Agent Harbor buy a subscription or a machine. A
  purchase is paid by Agent Harbor only in a session the operator granted the
  payment capability, within its caps and payees, from a vault payment method
  the agent never sees
  ([Interactive-Login-Requests.md APR-AREQ4, APR-AREQ5](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)).
  Otherwise the payment is made by a person, for LLM subscriptions on the
  provider's own page
  ([Inference-Remedies.md → The purchase request](Inference-Remedies.md#the-purchase-request)).

## Prices

[WUI-AREQ1](../WebUI-PRD.md#wui-areq1) governs what tokens cost: in
subscription-equivalent dollars, with API-rate equivalents only labelled as
such, because API list prices are not what a subscriber pays. A remedy's
`price` is something else: the list price of what the operator would
buy, from the seller. The costs on the [fleet economics](Fleet-Economics.md)
page are likewise built only from prices and charges the operator pays, and
follow that page's visibility rule.

- Prices appear only on a remedy's offer page in the WebUI or app, and in
  `ah fleet remedy show`. They never appear in the popup, notifications, inbox
  lines or session views.
- Every price carries its `source` and `fetched_at`: the plan catalogue entry
  ([Subscription-Model.md](../Subscription-Model.md)) or the managed-executor
  price book. The seller's checkout is authoritative, and the offer page says
  so.
- An option whose price is unknown says "price on the provider's page" rather
  than guessing one.

## Sizing

An option is sized to the deficit, not to the largest unit on sale: the smallest
unit whose `effect_sessions` covers the deficit, plus at most one larger
alternative. A remedy is never sized past the point where another resource would
bind, since that capacity would be idle on arrival. The operator sees, for
example, "adds about 3 sessions; backlog binds after that".

## Ranking

Open remedies of all kinds are ranked by, in order:

1. **Cost class.** Free with no decision, then free with a decision, then
   costing money. _Amended 2026-11-24:_ while the operator binds, a remedy
   that needs the operator's time (an interview, `backlog.unblock`) ranks
   after the free ones that do not, because the operator's attention is the
   resource in deficit. _Amended 2026-11-25:_ cost class orders the ways
   of growing the same capacity; it never holds back a costing remedy that
   the free ones do not cover, because the objective is speed
   ([§ Ranking principles](#ranking-principles)). Nor does it put first a
   free remedy that frees a resource other than the one in deficit
   (reclaiming disk while the machines' CPU binds): it gains nothing by
   rule 3 and ranks after the remedies that relieve the bottleneck.
2. **Perishability.** Remedies that use perishable surplus before its deadline.
3. **Throughput gained.** `min(effect_sessions, deficit)`.
4. **Time to effect.** Shorter first.

The top `fleet.balance.remedies.offer-count` (default 3) are `offered`. The
popup shows two of them ([Fleet-Popup.md → Remedies](Fleet-Popup.md#remedies)).

_Choices made in implementation, 2026-12-10 (decided by agent-upgrades for
FBAL-M4; ☐ not yet approved by the operator):_

- An action whose last remedy for the pool ended `unverified`
  ([§ Lifecycle](#lifecycle)) ranks after the other remedies of its own cost
  class only, so a free unverified action still ranks before a costing
  verified one.
- "Never holds back a costing remedy that the free ones do not cover" is
  judged per pool and capacity kind, the same capacity, not across kinds.
- Release remedies relieve no bottleneck, so they are ranked in a list of
  their own; at most one is offered beside the top offers.
- The baseline that verification compares the pool's supply against is taken
  when the remedy is accepted.
- "Open", for condition 4 of
  [§ Near the practical limit](#near-the-practical-limit), means every status
  that is not terminal, including `done` while verification is pending.
- Rule 3 gains nothing in a pool with no deficit: such a remedy ranks by
  rules 1, 2 and 4 only.
- Rules 3 and 4 judge one option of a remedy, the one with the greatest
  throughput gained, ties going to the quicker, so the two rules never mix
  two options.

## Delivery

- Each offered remedy is a level-triggered notification keyed `remedy:<id>`
  ([Notification-Routing.md → Level-triggered notifications](../Notification-Routing.md#level-triggered-condition-mirrored-notifications)).
  It is updated in place while it is open and retracted when it leaves
  `offered`. Remedies costing money go to the operator's routes. Free ones go to
  the WebUI inbox only, unless routed elsewhere.
- The fleet manager is woken when a remedy is offered or ends
  ([Manager-Agent.md → The fleet manager](../Manager-Agent.md#the-fleet-manager)).
  It accepts `execute`-level remedies within its grants and explains the rest
  to the operator when asked.
- **Dismissal** snoozes the same action for the same pool for
  `fleet.balance.remedies.snooze` (default 24 hours). "Don't suggest this
  again" records a standing rule, listed and removable in
  `ah fleet remedy rules`.
- Every state change is a key event
  ([Fleet-Observability.md → FOBS-AREQ1](../Fleet-Observability.md#fobs-areq1-key-transitions-are-named-events))
  naming the person or policy behind it.

## REST

| Method | Path                                   | Purpose                                                       |
| ------ | -------------------------------------- | ------------------------------------------------------------- |
| GET    | `/api/v1/fleet/remedies?status=&kind=` | List remedies visible to the caller                           |
| GET    | `/api/v1/fleet/remedies/{id}`          | One remedy with options, prices and evidence                  |
| POST   | `/api/v1/fleet/remedies/{id}/accept`   | Accept an option (`{"option": 0}`); `spend.approve` if priced |
| POST   | `/api/v1/fleet/remedies/{id}/dismiss`  | Dismiss (`{"snooze": "24h"}` or `{"rule": true}`)             |

A `remedy` SSE event on the fleet event stream carries each state change.
_Choice 2026-12-10 (decided by agent-upgrades for FBAL-M4; ☐ not yet approved
by the operator):_ a subscriber whose requests are tagged as the tray's
receives the popup's projection of the remedy, with no options, prices or
evidence, since the tray never shows prices; other subscribers receive the full
record. The CLI
is [CLI/fleet.md → `ah fleet remedy`](../CLI/fleet.md#ah-fleet-remedy).

_Choice 2026-12-17 (decided by agent-upgrades for FBAL-M5; ☐ not yet approved
by the operator):_ accept is served first only for an option that runs inline
(no money and no decision), at `execute` or `prepare` ([§ Lifecycle](#lifecycle),
running an accepted action); an inline remedy at `recommend`, which has
nothing to run, and an option that does not run inline are refused as
needing confirmation on the remedy's page. A caller accepts when they may see
the organization's fleet, as for the balance, and hold the grants the action
runs with; the fleet manager's principal accepts `execute`-level remedies
within its grants ([§ Delivery](#delivery)). The status codes are in
[REST-Service/API.md](../REST-Service/API.md), Fleet remedies.

_Choice 2026-12-17 (decided by agent-upgrades for FBAL-M5; ☐ not yet approved
by the operator):_ client-only navigation, such as opening the inbox from the
popup ([Fleet-Popup.md → Remedies](Fleet-Popup.md#remedies)), is not a
remedy accept, and the server runs nothing for it.

## Testing Strategy

- **Lifecycle.** A state-machine test over every transition, with a test clock
  for expiry and verification windows.
- **Authority.** Accepting a priced option without `spend.approve`, or beyond
  the person's `[org.spend]` envelope, is refused. The fleet manager's principal
  cannot accept one. An `execute` action whose policy cap is reached falls back
  to `prepare`, and a policy set only in a repository scope enables nothing.
- **Ranking and sizing.** Table-driven over synthetic deficits and catalogues:
  options never exceed the next binding resource, and perishable remedies outrank
  equal non-perishable ones.
- **Delivery.** One notification per remedy, updated and retracted. A dismissal
  suppresses the same action and pool for the snooze, and a rule suppresses it
  until the rule is removed.
- **No prices leak.** The popup fixture, notification payloads and inbox lines
  of a priced remedy contain no currency amount.
