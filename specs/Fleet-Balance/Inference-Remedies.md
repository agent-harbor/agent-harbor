---
status: Draft
last_updated: 2026-11-25
---

# Inference Remedies

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ3](Fleet-Balance.md#fbal-areq3-an-inference-deficit-can-be-remedied-with-automated-help).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Record, lifecycle,
> autonomy and spend rules: [Remedies.md](Remedies.md).

## Summary

When inference binds, the fleet has executors and ready work but not enough
quota to run them. The catalogue below goes from free actions that recover
quota the operator already pays for, to purchases. Purchases are prepared by
Agent Harbor and paid for by a person on the provider's own page. Agent Harbor
then onboards the new capacity into rotation without further setup.

## Catalogue

| #   | Action                        | When it is generated                                                                                         | Highest autonomy | Costs money |
| --- | ----------------------------- | ------------------------------------------------------------------------------------------------------------ | ---------------- | ----------- |
| 1   | `inference.relogin`           | An account in rotation is logged out, or a surface needs reauthentication                                    | `prepare`        | No          |
| 2   | `inference.probe`             | Accounts are `unknown` and their quota would change the verdict                                              | `execute`        | No          |
| 3   | `inference.reenable`          | An account is out of rotation (disabled, excluded by policy) and has quota                                   | `prepare`        | No          |
| 4   | `inference.widen_agents`      | Another agent family has surplus and the ready work does not pin its agent                                   | `prepare`        | No          |
| 5   | `inference.extra_usage`       | An account's plan offers metered extra usage or credits                                                      | `prepare`        | Yes         |
| 6   | `inference.upgrade_plan`      | A higher tier of an existing subscription covers the deficit                                                 | `prepare`        | Yes         |
| 7   | `inference.new_subscription`  | No action above covers the deficit                                                                           | `prepare`        | Yes         |
| R   | `release.downgrade_or_cancel` | An account's quota went mostly unused across `fleet.balance.release.windows` (default 4) consecutive windows | `prepare`        | Saves money |

Ranking among them follows [Remedies.md → Ranking](Remedies.md#ranking), so free
actions come first whenever they cover the deficit.

### 1. Relogin

Raises a `LoginRequest` for the account
([Interactive-Login-Requests.md](../Interactive-Login-Requests.md)). The effect is
the account's `I_account` from the [balance model](Balance-Model.md#inference-supply-i)
as it stood before it was logged out. Verified when the account returns to
rotation with a fresh reading.

### 2. Probe

Runs the probe of
[Fleet-Capacity.md → Know the quota before using it](../Fleet-Capacity.md#know-the-quota-before-using-it)
for each `unknown` account, cheapest collector first. It is the only inference
action that may run at `execute` without a policy, because a probe spends no
model quota or at most one minimal request
([Account-Limits-Dashboard.md → AL-AREQ11](../Account-Limits-Dashboard.md#al-areq11-collecting-limits-spends-no-model-quota)).

### 3. Re-enable

Lists accounts with quota that the account registry or a repository policy
keeps out of rotation ([Fleet-Account-Repo-Policy.md](../Fleet-Account-Repo-Policy.md)),
with the rule that excludes each one. The person changes the rule. Agent Harbor
never overrides a policy on its own.

### 4. Widen agents

When the binding quota belongs to one agent family (for example every Claude
account `exhausted`) and another family has surplus, this offers to let ready
work that does not pin its agent run on the other family. It is a decision
about quality as well as capacity, so it is `prepare`. The person chooses the
workspaces and the period, and the choice is written as a time-limited override
of the workspace's default agents
([Model-Selection.md](../Model-Selection.md)). It expires with the deficit.

### 5–7. Buying capacity

Options are drawn from the plan catalogue
([Subscription-Model.md](../Subscription-Model.md), keyed by provider family and
tier). Each option's `effect_sessions` is the plan's capacity per window, from
its measured worth or its prior
([Account-Limits-Dashboard.md → AL-AREQ12](../Account-Limits-Dashboard.md#al-areq12-what-each-plan-is-worth-from-the-operators-own-traffic)),
divided by the measured burn per session over the horizon. Options are sized
by [Remedies.md → Sizing](Remedies.md#sizing). When prices are known, options that cover
the same deficit are ordered by their expected cost per session-hour
([Fleet-Economics.md → Measures](Fleet-Economics.md#measures)).

- **Extra usage** buys metered capacity on an account the operator already has.
  It suits a short deficit, such as one that ends at the next weekly reset.
- **Upgrade plan** moves an existing subscription to a higher tier. It is
  preferred over a new subscription when the provider prices a higher tier
  below two lower ones, and the offer page shows that comparison.
- **New subscription** adds a seat to a team or business plan, a new account,
  or an API-key account billed by usage.

**Provider terms.** Each catalogue entry records what the provider's terms say
about how many individual accounts one person may hold:
`accounts_per_person = one | several | unknown`, with the terms URL and the date
it was read. Where the terms allow one individual account per person, Agent
Harbor does not offer a second individual account for the same person. It
offers a seat on a team plan, a higher tier, extra usage or an API-key account
instead. Where the entry says `unknown`, the offer shows the terms link and the
person confirms they have read them before the purchase request opens.

## Acquisition open or capped

_Amended 2026-11-25 (✓ approved by the operator 2026-11-26, "Yes, approve both",
[FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted))._
The operator: "the operators can just obtain more subscriptions (unless they
have set a hard budget/limit on that in their workspace policy I guess)".
Since the objective is speed, quota held is not a fixed budget to ration:
while acquisition is **open**, actions 5 to 7 are ordinary remedies, and the
other documents of the suite reason as if more inference can be had. It is
**capped** for a workspace when any of these holds:

1. **Policy.** `fleet.balance.inference.acquisition = "capped"`, or the plans
   held already reach `fleet.balance.inference.monthly-limit`, in the scope
   that pays for subscriptions. Both are security-critical keys, set by the
   user for their own fleet or by a workspace or org admin, and a
   repository's configuration can only narrow them.
2. **Authority.** No holder of `spend.approve` has room in their
   `[org.spend]` envelope for the smallest option that covers the deficit
   ([Remedies.md → Spend authority](Remedies.md#spend-authority)).
3. **Supply.** The catalogue and the provider terms leave no option for the
   agent families the ready work can use (above, **Provider terms**).
4. **The operator's rule.** A standing "Don't suggest this again" rule
   covers actions 6 and 7 for the fleet.

While capped, actions 5 to 7 are not offered, the free actions 1 to 4
still are, and the bottleneck sentence says the workspace chose it: "The
current bottleneck is inference: 18 sessions can run; 30 could without it.
Inference is at the workspace's limit." (the operator, 2026-11-25). Quota is then a budget, and
[Away-Hours.md](Away-Hours.md#inference-the-operators-hours-do-not-need)
reserves the weekly windows the operator's own hours need. The snapshot
reports `inference.acquisition = open | capped` with the reason
(`policy`, `authority`, `supply`, `rule`).

```toml
[fleet.balance.inference]
acquisition = "open"     # | "capped": the workspace buys no more subscriptions
# monthly-limit = 400    # optional, in the reporting currency: capped once the plans held cost this much a month
```

## The purchase request

A **purchase request** is an
[approval request](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)
for a subscription purchase: a durable inbox request, modelled on the
`LoginRequest` and built on the same substrate
([Interactive-Login-Requests.md → The Login-as-Inbox-Task Model](../Interactive-Login-Requests.md#the-login-as-inbox-task-model)):

1. **Prepared.** Accepting option 5, 6 or 7 (a `spend.approve` action) creates
   the request. The remedy parks in `waiting_on_person`.
2. **Surface.** The inbox card embeds a live browser surface with navigation
   chrome, never a chromeless screencast
   ([Credential-Automation.md → CRED-AREQ5](../Credential-Automation.md#cred-areq5-login-flow-coverage-and-navigation-chrome-escalation)).
   It opens the provider's page for the chosen option: the account's billing or
   upgrade page in that account's browser profile for 5 and 6, and the plan's
   sign-up page in a fresh profile for 7. Agent Harbor navigates to the page and
   selects the plan where the page allows it. Unless the session holds the
   payment capability (APR-AREQ5, which fills payment fields from the vault),
   it never types into payment, identity or address fields; the surface is not
   recorded.
3. **Completion.** The request completes when the subscription probe
   ([Subscription-Model.md](../Subscription-Model.md)) reports the new tier, the
   extra usage or a new active subscription. For a new subscription, completion
   continues into onboarding: the provider's login in the same surface, then
   probe and seal ([Account-Onboarding.md → Probe-then-seal](../Account-Onboarding.md#probe-then-seal)),
   then the account joins rotation under the workspace's account policy.
4. **End.** The remedy moves to `done` and is verified when the new capacity
   appears in `I`. Cancelling the request fails the remedy. An untouched request
   expires after `fleet.balance.purchase-expiry` (default 24 hours).

The person can also complete a purchase outside Agent Harbor and press **I did
this** on the card. Completion detection then runs as above.

## Release

`release.downgrade_or_cancel` is generated from perishable surplus. For several
consecutive windows an account's quota reset largely unused (more than
`fleet.balance.release.unused` of the window, default 0.5), and no inference
deficit occurred in that period. The offer names the account, the measured
unused share and the next renewal date, and links to the provider's billing
page. It shows the account's cost per session-hour beside the fleet's
([Fleet-Economics.md](Fleet-Economics.md#measures)).

It is `prepare`. Accepting it opens a request like a
[purchase request](#the-purchase-request), with a navigation-chrome surface on
the provider's billing page in the account's browser profile, where the person
downgrades or cancels. Agent Harbor never confirms the change itself. Completion
is detected by the subscription probe, and the account leaves rotation at the end
of its paid period, not before.

## Testing Strategy

- **Generation.** Fixture balances with each trigger produce the expected
  actions, in ranked order. A deficit covered by a relogin produces no purchase
  option.
- **Terms.** A catalogue entry with `accounts_per_person = one` and an existing
  individual account for the same person never produces a second individual
  account option.
- **Purchase request.** Against the provider mock server
  ([Mock-Server-Design.md](../Mock-Server-Design.md)) serving a scripted upgrade
  page: the request opens a navigation-chrome surface on the right profile, no
  input event reaches a payment field, a scripted tier change completes the
  request, and the account's `I_account` grows. A scripted new-subscription
  flow continues into probe-then-seal, and the account appears in rotation.
- **Release.** Four consecutive windows with 60% unused and no deficit produce
  one `prepare` remedy. Accepting it opens the billing page surface, and a
  scripted cancellation keeps the account in rotation until its paid period
  ends.
