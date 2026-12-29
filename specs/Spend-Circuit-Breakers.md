---
title: Hard Per-Department, Per-Campaign, and Per-Role Dollar & Token Spend Circuit-Breakers
status: Draft
last_updated: 2026-10-22
---

<!-- cspell:ignore PausedByBudget unthrottled unpriced Enforcer rollups overage FinOps Langfuse OTel microdollar microdollars -->
<!-- cspell:ignore preferrably blockchage (the operator's words, quoted verbatim with their spelling) -->

# Hard Per-Department, Per-Campaign, and Per-Role Dollar & Token Spend Circuit-Breakers

> **Status:** 🚧 In Progress. ✓ M1 (policy schema and layered resolution),
> ✓ M2 (spend ledger, window rollups, subscription quota equivalence and the
> pre-turn admission decision), ✓ M3 (the proxies' turn gate and settlement)
> and ✓ M4 (the dispatch gate and soft warnings); ◐ M5 (graceful pause and
> approval; the money figures of the Smart Inbox card wait on the server's
> plan-cost pricing and on the currency rule, which awaits approval, and the
> round H1 Spec Changes and those of the release when no cap blocks await
> approval); ◐ M6
> (the Workspace-Template breaker at dispatch, §"Workspace-Template Circuit
> Breaker"; branch promotion waits on Enabled Practices EP9); ◐ M7 (the trip's escalation page and its escalation down the chain, item 10 of that section, and the
> approval of the trip's window through the REST route and the CLI, item 11; the WebUI card waits on the currency rule and the WebUI approval path, the refusal of a capped workspace no one can be paged for waits on Workspace Templates, and the round H1 and round I Spec Changes await approval); ◐ M8 (the ledger's spend on the org chart, item 12 of that section; the per-person spend and the dollar figures in the WebUI wait on decisions, and its Spec Changes await approval); ◐ M10 (the task's own ceiling as a turn-gate scope, Boundary 1 item 1; how a raised ceiling resumes the paused session waits on a decision, installing the gate in the proxy that serves a session is an open issue, and its Spec Changes await approval); M11 (the ledger's workspace scope) is planned, its specification approved; M12 (the session's gate in its proxy) is planned, its specification awaiting approval. M15 (Shared Principle 21: one ledger, upfront refusal and the no-budget path) is planned; its specification is approved (2026-12-26 by operator, q-20261226T070351-1acd31) except the points listed apart in its Spec Changes. M16 (caps in files of their own) is planned. Milestones M0–M16 in
> [2026-10-22-Spend-Circuit-Breakers.milestones.org](../milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org).

## Overview

Long-horizon multi-agent campaigns can run unattended for hours across dozens of
executor VMs, sub-sessions, and review rounds. Without real-time, multi-tier spend
circuit-breakers enforced at the LLM proxy and Manager dispatch boundaries, a
runaway repair loop, an unexpected long-context cache miss, or an unthrottled team
workload can exhaust an organization's monthly API budget or subscription quota
before a human operator notices.

Today Agent Harbor provides three foundational building blocks, each covering one
slice of the problem:

1. **Per-request cost and cache accounting (`crates/ah-llm-cost`)**:
   `ah_llm_cost::normalize_usage` and `PriceTable::builtin` (`data/price-table.toml`)
   compute exact token and USD breakdowns (`CostBreakdown`: `uncached_input`,
   `cache_read`, `cache_write_5m`, `cache_write_1h`, `cache_write_default`, and
   `output` including reasoning tokens), long-context tier switches, and
   subscription plan-quota consumption (`PlanQuota`, `QuotaStatus`).
2. **Task-level admission budgets (`crates/ah-rest-server/src/budget.rs`)**:
   `TaskBudget` (`total`, `unit = "tokens" | "usd"`) on `POST /api/v1/tasks` and
   `GET /api/v1/tasks/{taskId}/budget` (`sdk.budget()`) gates _sub-session and ask
   admission_ (`spawnSession`, `ask`) using derived event-log totals and static
   per-role reservations.
3. **Org-context approval envelopes and delegated-agent quotas (`crates/ah-org-context`,
   `crates/ah-delegated-agent-session/src/quota_gate.rs`)**:
   `[org.spend]` defines monthly USD approval authority per role for the
   `spend.approve` request category, and `QuotaGate` enforces a monthly cent ledger
   for outbound AMPA delegated agents.

What is missing is **continuous, hierarchical spend enforcement across the entire
coding-agent fleet**:

- **Declarative multi-tier budgets**: Organization, department/team, role
  (`implementer`, `reviewer`, `manager`, `researcher`, `verifier`), campaign/task,
  and branch/session budgets over UTC calendar windows (**daily**, **weekly**,
  **monthly**) and lifecycle scopes (**per-campaign**, **per-branch**), expressed in
  both **USD** and **tokens** (plus subscription quota equivalents) in
  `.agents/config.toml` and the layered org/team database configuration.
- **Soft warning thresholds vs. hard circuit-breaker ceilings**: Configurable soft
  warnings (default `80%`) that notify the operator and inject a wrap-up hint to the
  Manager Agent, paired with hard circuit-breaker ceilings (`100%`) that stop new
  turns deterministically.
- **Real-time turn-boundary enforcement in `llm-api-proxy` / `ah-active-proxy` and
  `ah-manager-agent`**: Admission checks at `spawnSession` alone cannot stop a
  single already-admitted session from burning $200 across 150 tool turns. The LLM
  proxy and Manager tool dispatcher must check and commit spend on every turn.
- **Graceful pause and Smart Inbox escalation (`PausedByBudget`)**: When a hard cap
  trips, any in-flight LLM stream or tool execution completes cleanly and flushes to
  the AHR recording and snapshot store, the session and campaign transition to
  `SessionStatus::PausedByBudget`, and a high-priority approval item lands in the
  Smart Inbox where an authorized operator can resume work in one command
  (`ah session resume <id> --approve-budget +$50`) or one WebUI click.

### Related specifications

- [LLM-Request-Capture.md](LLM-Request-Capture.md) and
  [3rd-Party-Agents/Prompt-Caching.md](3rd-Party-Agents/Prompt-Caching.md):
  `ah-llm-cost` usage normalization, cache classification, and the versioned price
  table.
- [Task-Orchestration-SDK.md](Task-Orchestration-SDK.md#spend-budget):
  task-level `TaskBudget`, `sdk.budget()`, and `budget_exhausted` (`429`) semantics.
- [Organizational-Context.md](Organizational-Context.md):
  `[[org.roles]]`, `[org.escalation]`, `spend.approve`, and `[org.spend]` approval
  envelopes.
- [Organizations-and-Teams.md](Organizations-and-Teams.md):
  `org_id` billing isolation and `team_id` department/team sub-scoping.
- [Configuration.md](Configuration.md):
  layered configuration precedence and non-overridable pins at the system, org, and
  team layers.
- [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md):
  live provider rate-limit windows and subscription quota observations
  (`ah-account-limits`).
- [Inbox-Prioritization.md](Inbox-Prioritization.md) and
  [Notification-Routing.md](Notification-Routing.md):
  Smart Inbox priority levels, prompt-cache warmth boosting, and escalation routing.
- [Session-Lifecycle.md](Session-Lifecycle.md) and
  [Session-Analytics.md](Session-Analytics.md):
  canonical session states, lifecycle events, and analytics rollup tables.

---

## Goals

- **Declarative, layered budget policies**: Allow operators and org admins to
  declare daily, weekly, monthly, per-campaign, and per-branch caps in USD, tokens,
  and subscription window utilization across organization, department/team, role,
  campaign, and branch scopes.
- **Monotonic tightening across configuration layers**: Ensure an org or department
  pin in the database configuration layer cannot be widened by a workspace
  `.agents/config.toml` or CLI flag; lower layers may only tighten (lower) an
  ancestor ceiling.
- **Turn-accurate real-time enforcement**: Enforce budgets at the `llm-api-proxy` /
  `ah-active-proxy` pre-request gate and the `ah-manager-agent` dispatch boundary
  using `ah-llm-cost` pricing tables (accounting for uncached input, cache reads,
  5m/1h/default cache writes, reasoning/output tokens, and subscription API-equivalent
  cost).
- **Zero mid-turn corruption**: Never sever an in-flight SSE stream or kill an
  active tool execution to enforce a budget. Finish the current turn, record its
  usage and filesystem snapshot, and trip the circuit breaker before the next turn
  starts.
- **Actionable pause and resumption (`PausedByBudget`)**: Transition paused sessions
  and campaigns to `PausedByBudget`, surface a high-priority Smart Inbox approval
  card routed via `[org.escalation]."spend.approve"`, and support atomic top-up and
  resumption via `ah session resume <id> --approve-budget +$50` (and REST/WebUI
  equivalents) gated by the approver's `[org.spend]` authority envelope.

### One ledger, upfront refusal, and no budget

_Added 2026-12-26 for Shared Principle 21 (configurable hierarchical spend
governance, root-task attribution and multi-window subscription admission),
adopted by the operator on 2026-12-26 as "Principle 24" and published in the
shared design principles as number 21; the principle's own text is kept
there. This section carries it out for spend. Items 1-6 below are approved
2026-12-26 by operator (q-20261226T070351-1acd31), except the sentences
marked "follows from Shared Principle 21 ...; approval: pending"; each
passage they point to carries its own mark. The principle left two points
open by name. Whether creating a task is refused once a cap is exhausted is
decided for the workspace's ceiling: the task is created and its first
agent waits (2026-12-27 by operator, q-20261224T140944-6fe33a); the same
for the other caps is proposed, approval pending
(§ [Work waits at a reached ceiling](#work-waits-at-a-reached-ceiling),
item 1). How
strongly subscription admission prefers expiring quota
(q-20261224T165538-9e2b61) this specification does not decide. This
specification's own question M12-a, how a proxy learns the total it is
checked against, is settled by the decision of 2026-12-27 that the proxy
keeps a budget (q-20261226T101027-c36406,
§ [The proxy keeps a budget](#the-proxy-keeps-a-budget))._

1. **One ledger.** Every model or compute call that work makes is charged to
   the one spend ledger of § "Database Tables": a session's own requests, the
   Manager's reasoning (§ "The session's gate in its proxy" item 5), the
   requests of supervisor and engine tasks, every request of a causal message
   chain between agents, the requests a subscription serves (at their imputed
   API-equivalent cost, § "Precision and Accounting Rules" item 3) and
   self-hosted inference. A call is charged only once its caller has
   authenticated. _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26): a supervisor or engine task is a task that
   oversees or drives other work, not the local recorder's supervisor
   process; self-hosted inference is charged at the imputed cost its price
   table entry gives, and an unpriced model follows `unpriced_model_policy`;
   a request the proxy or the server refuses at authentication writes no
   ledger entry and admits nothing._
2. **Attributed to the task that started it.** A call is recorded under the
   task that initiated the work (its campaign), and its spend rolls up from
   that task to its workspace, its team (department) and its organization
   (§ "Boundary 1" item 3, "The scopes a turn is recorded under"). Work that
   a task starts indirectly, such as a supervisor or engine task or a message
   chain, is attributed to that initiating task, not to a task of its own.
   _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26): the roll-up to the workspace needs the ledger's workspace
   scope (milestone M11); until it is built, the as-built note of
   § "Workspace-Template Circuit Breaker" item 3 stands._
3. **Caps only narrow downward.** A workspace's configuration file can only
   tighten the caps of the layers above it, never raise them (§ "Layered
   Precedence and Monotonic Tightening" item 2), and a team's cap can never
   lift the organization's. Raising a top-level organization or fleet dollar
   budget requires first-hand approval by a human owner (§ "Layered
   Precedence and Monotonic Tightening" item 2, "Caps only narrow below the
   organization"); which configured roles hold the owner role is pending
   there. Authorizing external spend and changing customer pricing, which
   the principle also reserves to a human owner, are not decided by this
   specification.
4. **Refused upfront.** Where a spend ceiling applies to a session, a launch
   that no proxy can meter is refused before the agent starts (§ "The
   session's gate in its proxy" item 7). Once any cap in a work's hierarchy is
   exhausted, a new branch, a new session, a continuation of a session and
   every billable turn are refused before they start, with a refusal that
   names the cap (§ "Boundary 2" item 4), and no new task starts billable
   work. Creating a task is not refused: the task is created and its first agent
   waits (decided 2026-12-27 by operator for the workspace's ceiling,
   q-20261224T140944-6fe33a; for the other caps approval pending,
   § [Work waits at a reached ceiling](#work-waits-at-a-reached-ceiling),
   item 1).
5. **Lifetimes.** The lifetime (execution TTL) of a task or a session,
   wherever a cap or a bound measures one, starts when its first execution is
   admitted. Time spent queued before that is not part of it.
6. **No budget.** "No budget" is a configuration: no level of a work's
   hierarchy sets a ceiling, and at a single level it never lifts a ceiling
   set above it. It costs next to nothing on every code path and refuses
   nothing because no budget is set. With no cap applying to a session, a
   launch is not refused for having no gate (§ "The session's gate in its
   proxy" item 7). Its calls are still charged to the ledger (item 1).
   _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26): its calls are charged where a proxy meters them; with no cap in a session's hierarchy, a
   launch and a model request make no admission call to the server and never
   wait on the ledger or its lock (§ "The session's gate in its proxy" item
   8); the write of a call's ledger entry stays off the call's own path, made
   after its response has been forwarded, so it never delays the call, and a
   slow or failing ledger write never fails the call; a launch that no proxy
   meters runs uncharged: with no ceiling it is the one exception to item 1,
   since item 4 refuses such a launch only where a ceiling applies._

   _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26):_ a dispatch (§ "Boundary 2") starts with one check that
   decides whether any cap can count its work: its task's own ceiling, or a
   cap or workspace breaker ceiling of its organization in any layer,
   another team's or workspace's included where it weighs this work. The
   check may count a limit that cannot count the work, and then takes the
   lock for it, but never refuses for it. When the check counts none,
   everything after the check is skipped: no admission lock is taken, the
   workspace breaker is not measured or recorded, and no ledger rollup is
   read or written for the decision. So a dispatch with no cap writes no
   `workspace_breaker_states` row, and two such dispatches of one
   organization never wait on each other. A configuration that cannot be
   read is not "no budget": its caps are unknown, and what needs them stays
   refused, as § "Caps have a file of their own", items 4 and 5, says.

## Non-Goals

- **Replacing provider billing invoices or payment processing**: Spend circuit
  breakers are an operational control plane using `ah-llm-cost` versioned rates; SaaS
  Stripe invoicing lives in the commercial platform layer.
- **Estimating token limits for opaque flat-rate subscriptions**: As established in
  `ah_llm_cost::quota`, when a subscription provider reports a percentage window
  (`used_percent`), Agent Harbor tracks both the reported window percentage and the
  API-equivalent USD cost from `PriceTable`, never inventing synthetic token caps for
  provider windows.
- **Killing OS processes mid-command**: Unless an explicit runaway-turn byte/token
  safety fuse is exceeded, circuit breakers act at turn and dispatch boundaries so
  workspaces remain in a clean, buildable state.

---

## Current State

| Subsystem                                                                         | Current Implementation                                                                                                                | Gap Closed by This Spec                                                                                                                                             |
| --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cost & token calculation (`crates/ah-llm-cost`)                                   | Complete leaf crate: `UsageBreakdown`, `CostBreakdown`, `PriceTable` (`data/price-table.toml`), `CacheClassifier`, `PlanQuota`.       | Reused directly as the pricing engine for real-time proxy and manager circuit-breaker evaluation.                                                                   |
| Task admission budget (`crates/ah-rest-server/src/budget.rs`)                     | `TaskBudget` (`tokens` or `usd`) checked at `spawnSession` and `ask` against derived session event totals plus static role estimates. | Extended from static admission-only checks to live per-turn proxy enforcement, hierarchical scopes (org/department/role/campaign/branch), and UTC calendar windows. |
| Org spend authority (`crates/ah-org-context/src/lib.rs`)                          | Parses `[org.spend]` per-role monthly USD envelopes and resolves `spend.approve` grants and `[org.escalation]` chains.                | Connected to live budget-override approvals (`--approve-budget`) and Smart Inbox escalation items.                                                                  |
| Delegated-agent cost gate (`crates/ah-delegated-agent-session/src/quota_gate.rs`) | Monthly cent ledger (`delegated_agent_cost_ledger`) and `paused_due_to_cost_budget` flag for outbound AMPA bots.                      | Unified with the fleet-wide spend ledger so coding sessions, Manager loops, and delegated agents share one hierarchical budget model.                               |
| Session lifecycle (`crates/ah-rest-api-contract`)                                 | `SessionStatus` covers `Starting`, `Running`, `AwaitingInput`, `Completed`, `Failed`, `Cancelled`.                                    | Adds `SessionStatus::PausedByBudget` (`paused_by_budget`) and `SessionEvent::BudgetCircuitBreakerTripped` / `SessionEvent::SpendWarning`.                           |

**Delegated agents in the shared ledger (M2).** `QuotaGate::record_llm_turn`
records a delegated agent's settled LLM turn in the spend ledger
(`DelegatedAgentsStore::record_llm_turn_spend`), under the role
`delegated_agent` and the campaign `delegated-agent:<agent_id>`, which groups
every turn of the agent across its sessions. The agent's monthly cost
(`DelegatedAgentsStore::read_cost_total_cents`, read by the gate and by
`GET /api/v1/delegated-agents/{id}/cost-status`) is that campaign's `monthly`
rollup in cents, rounded up so the gate never under-counts, plus whatever the
pre-ledger cents ledger (`delegated_agent_cost_ledger`, still written by
`add_cost_cents` for callers that know only a cents figure) holds for the
month. Reaching `cost_budget_per_month_usd` pauses the agent as before

---

## Declarative Budget Configuration

Spend policies are authored in `.agents/config.toml` (or the user/system config
layers) and in the org/team database configuration layers
([Configuration.md](Configuration.md)).

### Schema in `.agents/config.toml`

_The caps move to a file of their own: [Caps have a file of their own](#caps-have-a-file-of-their-own)._

```toml
[spend]
# UTC calendar window caps for the workspace / organization scope (USD and/or tokens).
daily_usd = 150.00
weekly_usd = 600.00
monthly_usd = 2000.00
daily_tokens = 25_000_000
weekly_tokens = 100_000_000
monthly_tokens = 400_000_000

# Lifecycle caps applied by default to every campaign (task) and branch (session).
per_campaign_usd = 50.00
per_campaign_tokens = 8_000_000
per_branch_usd = 15.00
per_branch_tokens = 2_500_000

# Threshold percentages (0-100).
soft_warn_percent = 80
hard_limit_percent = 100

# How subscription traffic (Claude Pro/Max, ChatGPT Plus/Pro, Copilot, Cursor)
# counts toward USD caps:
# - "api_equivalent" (default): value tokens at PriceTable API-equivalent rates
# - "quota_only": ignore USD caps for subscription accounts; enforce only
#   subscription_window_max_percent and token caps
# - "both": enforce both API-equivalent USD caps and subscription window caps
subscription_accounting = "both"

# Optional cap on any single subscription account's primary rate-limit window
# utilization (0-100) before a campaign pauses or rotates accounts.
subscription_window_max_percent = 90

# Seconds a session paused by budget keeps its idle agent process before the
# process is retired; the session stays paused, and an approval or its release
# when no cap blocks resumes it on a fresh process. 0 retires it at once. Default 5400 (90 minutes).
paused_process_retire_after_secs = 5400

# Seconds a trip page of a workspace's spend circuit breaker waits for an
# acknowledgement before the next reachable person of the workspace's
# spend.approve escalation chain is paged, and so on down the chain.
# Default 1800 (30 minutes). See "Workspace-Template Circuit Breaker",
# item 10.
breaker_escalation_after_secs = 1800

# Policy when a request uses a model id absent from PriceTable (or exceeding
# max_prompt_tokens) while a USD cap is active:
# - "refuse" (default, fail-closed): refuse admission / turn before upstream send
# - "allow_if_token_capped": permit only if a finite token cap is also active on
#   the same scope
unpriced_model_policy = "refuse"

# Department / Team budgets (keyed by team slug from Organizations-and-Teams.md).
[spend.departments.platform-engineering]
daily_usd = 100.00
weekly_usd = 400.00
monthly_usd = 1200.00
per_campaign_usd = 40.00
soft_warn_percent = 75

[spend.departments.security-research]
daily_usd = 75.00
monthly_usd = 800.00
per_campaign_usd = 30.00

# Per-role budgets. `[[org.roles]]` is an array of tables, so a role's budget is
# the `budget` table of its own entry: `[org.roles.budget]` written directly
# after that entry's `[[org.roles]]` header, or an inline `budget = { ... }`.
# A `[org.roles.<role>.budget]` table cannot be used, because it would define
# `org.roles` as a table and conflict with the array.
[[org.roles]]
id = "implementer"

[org.roles.budget]
daily_usd = 80.00
per_campaign_usd = 25.00
per_branch_usd = 10.00
per_branch_tokens = 2_000_000
soft_warn_percent = 80

[[org.roles]]
id = "reviewer"

[org.roles.budget]
daily_usd = 30.00
per_campaign_usd = 10.00
per_branch_usd = 4.00
per_branch_tokens = 800_000

[[org.roles]]
id = "manager"

[org.roles.budget]
daily_usd = 25.00
per_campaign_usd = 8.00
per_branch_usd = 5.00

[[org.roles]]
id = "researcher"

[org.roles.budget]
daily_usd = 20.00
per_campaign_usd = 6.00
per_branch_usd = 3.00

# Per-role human approval envelopes for `spend.approve` (from Organizational-Context.md).
[org.spend]
founder = { monthly_usd = "unlimited" }
engineering-director = { monthly_usd = 1000 }
product-owner = { monthly_usd = 500 }
```

### Layered Precedence and Monotonic Tightening

1. **Strict schema validation**: Unknown fields inside `[spend]`,
   `[spend.departments.*]`, or `[org.roles.*.budget]` are rejected at parse time
   (`#[serde(deny_unknown_fields)]`). Just as `TaskBudget` in
   `crates/ah-rest-server/src/budget.rs` refuses misspelled keys so a typo never
   silently produces an uncapped task, a malformed `[spend]` block refuses config
   resolution rather than falling back to unlimited spend.

   **Normalisation.** A USD cap is authored as decimal dollars and stored as
   `round(usd × 1,000,000)` integer microdollars. A negative or non-finite
   value, or one whose microdollars exceed `9223372036854775807` (the ledger's
   signed 64-bit integer, about `9.22 × 10^12` USD), is refused rather than
   clamped, and so is a
   percentage outside `0..=100`, or a `soft_warn_percent` above
   `hard_limit_percent`.

2. **Monotonic minimum across layers**: When `[spend]` or role/department budgets
   are defined at multiple configuration layers (System -> Org DB -> Team DB -> Repo
   `.agents/config.toml` -> User -> CLI flags), any ceiling pinned at a higher-trust
   layer (System, Org DB, Team DB) sets an **upper bound**. A lower-trust layer (such
   as a developer's local flag or an unpinned branch `.agents/config.toml`) may
   **tighten** a cap (`effective_cap = min(upper_layer, lower_layer)`). Whether
   it may also raise an unpinned one is said under "Unpinned values" and "Caps
   only narrow below the organization" below; a raise beyond those is an
   authenticated `spend.approve` override recorded in the database ledger.
   **Which values pin.** A pin is a key a layer declares in its `enforced` list
   ([Configuration.md](Configuration.md) §"Non-overridable pins"). Any layer may
   pin: System, Org DB, Team DB, Repo, User or CLI. A plain value is a setting,
   not a pin. The `enforced` entry `spend` pins every spend key the layer sets,
   and `spend.<key>` pins one key. Layers are merged in trust order, so the pins
   from more foundational layers apply before any less-trusted value is read.
   When two layers pin the same key, the tighter pin binds and is reported as
   `pinned_by`. Pins are tightest-wins: if
   System pins a cap at $200 and Org DB at $100, the effective cap is $100, pinned
   by Org DB.

   **Unpinned values.** Where no pin applies, the most local explicit value
   wins, so a developer's unpinned override may change a setting that is not
   a cap: a threshold or a duration, and a mode as "Modes only count more
   below the organization" allows. For a cap the same holds between the
   System and Org DB layers, except that an Org DB value above a System cap
   is written only as the next paragraph requires, and for the layers that the next paragraph's pending note names
   until it is decided; the Team DB and Repo layers' caps resolve as the next
   paragraph says.

   **Caps only narrow below the organization.** _Approved 2026-12-26 by operator (q-20261226T070351-1acd31) (§ "One
   ledger, upfront refusal, and no budget" item 3):_ a workspace's
   `.agents/config.toml` (the Repo layer) can only lower the cap the layers
   above it resolve to, pinned or not:
   `effective_cap = min(upper_layers, lower_layer)`; it never raises a cap,
   and it adds one where the layers above set none. Raising a top-level organization or fleet dollar budget
   needs a human owner acting first-hand, not an agent and not a delegated or
   relayed credential. _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26):_ the Team DB layer narrows the same way,
   so below the Org DB layer a cap only narrows. Above those layers a cap is
   raised only by a more-trusted layer or by an approved `spend.approve`
   override. A top-level dollar budget is an organization-wide or System USD
   cap, and the owner is a human principal holding the owner role. The
   requirement applies to a `spend.approve` override, a write through
   `PUT /api/v1/spend/policies` and an Org DB value above a System cap, and is
   checked at the write, by the route and by the override; a System file is
   edited outside the server, and its edit is outside this check. _Pending the operator's review (M15 Spec Changes, 2026-12-26): the same narrowing for the workspace's database layer
   (§ "Workspace-Template Circuit Breaker" item 2), the User layer and CLI
   flags, and for `hard_limit_percent`, which scales every cap; which
   configured roles hold the owner role; how acting first-hand is confirmed
   (with question M5-6); and reading the fleet's dollar budget as the System
   layer's cap. Until the owner role and the confirmation are decided, a
   raise of a top-level dollar budget is refused unless it comes from a human
   principal's own sign-in (not an agent's token, an API key or a delegated
   or relayed credential) holding the authority § "Authority Check and Audit
   Trail" asks for. Until the narrowing is decided, a cap of
   those layers (and `hard_limit_percent`) resolves by "Unpinned values"
   above, the most local unpinned value winning, except that it never raises
   a top-level dollar budget above what the System, Org DB and Team DB layers
   resolve._

   _The caps move to a file of their own, where no level raises, lowers or removes another's cap: [Caps have a file of their own](#caps-have-a-file-of-their-own) (operator decision of 2026-12-27; the details there pending approval)._

   **Modes only count more below the organization.** _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26) (§ "One
   ledger, upfront refusal, and no budget" item 1)._ Below the Org DB layer
   a value of `subscription_accounting = "quota_only"` (Team DB, Repo, User
   or CLI) is not applied unless the System or Org DB layer resolves
   `"quota_only"`; the built-in default counts as `"api_equivalent"`. So no
   lower layer keeps subscription usage out of the caps above it. _Open: whether the
   organization may choose `"quota_only"` at all, against the principle's
   "Both API spend and imputed subscription usage count against the
   ceilings"._

   _The unit of a cap on subscription work is chosen by each level: [the unit of a cap on subscription work](#which-level-decides-and-the-unit-of-a-cap-on-subscription-work) (operator decision of 2026-12-27; the details there pending approval)._

   **Role and department caps.** A `[spend.departments.<slug>]` cap or an
   `[[org.roles]]` budget cap is the smallest value that any layer declaring it
   sets (`min`). The same holds for its `soft_warn_percent` and
   `hard_limit_percent`; when no layer sets them, the organization's effective
   thresholds apply. No layer can raise these caps, and pins do not change them.
   _Approved 2026-12-26 by operator (q-20261226T070351-1acd31) (§ "One ledger, upfront refusal, and no budget"
   item 3):_ a department's cap counts only the spend of its own team's work,
   and it never lifts a cap of the organization: work must fit both.

   **Built-in defaults.** The least-trusted layer carries `soft_warn_percent = 80`,
   `hard_limit_percent = 100`, `subscription_accounting = "api_equivalent"` and
   `unpriced_model_policy = "refuse"`. A pin that overrides a built-in default is
   ordinary precedence, not a refusal, so it is not reported as one.

   **Enumerated modes.** `subscription_accounting` and `unpriced_model_policy` are
   not ceilings. A pinned mode is final: a lower layer cannot change it, and a
   differing request is refused and reported with its pin.

   **Refusals.** A lower layer's request above a pin is clamped to the pin and
   recorded as a pin diagnostic naming the layer, the requested value, the value
   kept, and the pinning layer.

3. **Simultaneous evaluation of all active dimensions**: Every turn is evaluated
   against the intersection of all applicable scopes:
   `Scopes(S) = { Branch(S), Campaign(S), Role(S), Department(S), Organization(S) }`
   and all configured units (`usd`, `tokens`, `subscription_window_percent`) across
   all configured time windows (`per_branch`, `per_campaign`, `daily`, `weekly`,
   `monthly`). The **most restrictive** scope (highest utilization percentage
   `spent / limit`) governs warnings and circuit-breaker trips.

---

## Operator Decisions of 27 December 2026

This section owns four subjects: work that waits at a reached ceiling, the file
that holds the caps, the budget a proxy keeps, and the unit of a cap on
subscription work. It describes the target; none of it is built. Where an older
passage of this document says otherwise, this section holds (§ "What this
section replaces").

A paragraph marked **Decided** carries out the operator's words, quoted beside
it. Everything else here is a proposal that fills in the decision:
_approval: pending_, for every numbered item and every table.

### Work waits at a reached ceiling

**Decided** (q-20261224T140944-6fe33a, 2026-12-27): "Yes, it waits and starts by
itself later". Creating a task succeeds although the spend ceiling of its
workspace is reached. The task's first agent waits, and starts by itself when
there is money again.

_approval: pending_ for the rest:

1. **Which ceilings.** The workspace's spend breaker, and every USD or token cap
   that counts the task's work, whichever level set it: the server's, the
   account's, the user's, the repository's, the organization's or team's, with
   their department and role caps. A new task has spent nothing against its own
   ceiling, so that one holds nothing back at creation, unless it is zero.
2. **First work.** The agent session a task's creation queues, or each of them
   when it queues several, is the task's _first work_. A scheduled task's fire
   creates its task the same way, so a fire is not lost at a reached ceiling. A
   sub-session, an `ask`, a graph node and a continuation are not first work:
   they are refused with `429 budget_exhausted`, as § "Boundary 2" says.
3. **When it starts.** Waiting work is weighed again when a window rolls over, an
   approval or an edit raises a ceiling, a cap is removed, the server starts, and
   at least every 30 seconds. It reserves no amount, so it starts once the
   committed spend plus the reservations in flight are below every ceiling.
   Other waiting work is not a reservation, so waiting tasks never block each
   other. After the server starts, it waits 30 seconds, one refresh of the
   proxies, before it starts waiting work, so that the usage they kept while it
   was away is counted first. A proxy that takes longer to come back is not
   waited for; what it delivers then can leave a cap passed.
4. **Once.** One conditional write takes a session from waiting to starting and
   records which server claimed it and when. A claim with no launched process
   goes back to waiting when that server restarts or the claim expires. The
   launch is keyed by the session's id, so a repeat starts nothing twice. The
   waiting mark is part of the session's stored launch parameters.
5. **Tasks released together.** Several waiting tasks can start on the same small
   remainder. They start in the order of their creation, and each of their turns
   is held to every cap that counts it, the workspace breaker's ceilings
   included (§ "The proxy keeps a budget", item 1). The server's session slots
   limit how many run at one time.
6. **What people see.** The session stays `queued` and takes no session slot.
   The task names the ceiling it waits for and, for a calendar window, when that
   window ends. For a ceiling of zero it says that waiting does not end by
   itself. When a task waits and the ceiling has no open page yet, the first
   such task opens one, once for each ceiling and window. An approval on that
   page needs no paused session.
7. **A prompt to a waiting task** is refused with `429 budget_exhausted`, and so
   is a resume of one that is waiting and not paused. The answer says that the
   task keeps its original work and starts by itself. The prompt is not stored.
8. **Stop and pause.** A waiting task can be cancelled, and then it never starts.
   It can be paused; resuming it puts it back to waiting.
9. **Lifetime.** A session's lifetime and a scheduled run's time limit begin when
   the agent first starts, not while it waits.

### Caps have a file of their own

**Decided** (q-20261226T094137-54a4ce, 2026-12-27): "We can put spending caps in
a separate configuration file perhaps. If such a file doesn't exist, we operate
without caps. If it is broken, we fail closed".

_approval: pending_ for the rest:

1. **The files.** These levels have a spend file:

   | Level              | Spend file                                                                                               | Its scope: the work it holds, and the spend it measures |
   | ------------------ | -------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
   | System             | `spend.toml` beside the system `config.toml` (`/etc/agent-harbor/spend.toml` on Linux)                   | all work on this server                                 |
   | Managed            | `users/spend/<account>.toml` beside the system file, or instead the file `AH_MANAGED_SPEND_CONFIG` names | the work of that account                                |
   | User               | `spend.toml` beside the user `config.toml` (`$AH_HOME/spend.toml` when `AH_HOME` is set)                 | the work of that user                                   |
   | Repository         | `<repo>/.agents/spend.toml`                                                                              | work in that repository                                 |
   | Organization, team | no file: the spend settings stored in the database                                                       | the work of that organization or team                   |

   Each level's caps are ceilings of their own, weighed against the spend of
   that level's scope. Work has to fit all of them, and no level raises, lowers
   or removes another's cap. The ledger gains the scopes `server`, `user` and
   `repository` for this. A level's thresholds and modes apply to its own caps.
   No other configuration layer sets a cap (item 7).

   The database settings follow the same rules as a file: none stored means no
   caps from that level, and settings that do not validate are a broken file.

2. **What it holds.** The `[spend]` table with its departments, unchanged, and
   the role budgets as `[spend.roles.<role>]`. Its `enforced` list pins modes,
   such as `subscription_accounting`; a cap needs no pin, because no other level
   can raise it. Approval envelopes (`[org.spend]`) are authority, not caps, and
   stay in the settings file.

   ```toml
   # /etc/agent-harbor/spend.toml
   enforced = ["spend.subscription_accounting"]

   [spend]
   monthly_usd = 2000.00
   subscription_accounting = "api_equivalent"

   [spend.departments.platform-engineering]
   daily_usd = 100.00

   [spend.roles.implementer]
   per_branch_usd = 10.00
   ```

3. **No file, no caps.** A file is absent only when nothing is at its path. Work
   that no level caps, and that neither a task's own `budget` nor a workspace
   breaker holds, runs without a spend check, a lock or a wait. Its spend is
   still recorded, so a cap set later in the month counts it.
4. **Broken.** A file is broken when it is there but cannot be read, does not
   parse, or has an unknown key or a value out of range. A link whose target is
   missing is broken, not absent, and so is a file in a folder the server may
   not search. A missing file that `AH_MANAGED_SPEND_CONFIG` names is absent,
   and is reported. For a repository, the server reads the file at the tip of
   the default branch of the remote the repository is fetched from (of the
   repository itself when it has none), for all work in that repository,
   whichever revision a task started from.
5. **Fail closed, on its own scope.** While a level's file is broken, work of
   that level's scope, and no other, is treated as at a reached ceiling: a new
   task is created and waits, and new sub-sessions, asks and prompts are
   refused.
   _Approved 2026-12-27 by operator (feedback q-20261226T094137-54a4ce and
   q-20261224T140944-6fe33a)._ _Approved 2026-12-28 by policy (routine Design,
   under the operator's ruling of 2026-12-21):_
   The refusal is `503 spend_policy_unreadable` and names the level and
   the key or line, but no value and no path on the server's disk. To a proxy it
   is an answer, not an absent server: the turn in progress finishes, and the
   next one is refused. A broken repository file thus stops work in that
   repository, and nobody else's. The file is read again at each decision, so a
   repair counts at once, with no restart. The first refused or waiting work
   opens one inbox item for the broken file.
6. **The settings file.** A mistake in a `config.toml` stops no work on account
   of spend. It is reported as
   [Configuration.md](Configuration.md#a-layer-that-does-not-load) says. A cap
   left there is no mistake but a cap, and item 7 holds.
7. **A cap in the old place.** A cap in any other configuration layer (a
   `config.toml`, `.agents/config.user.toml`, `.agents/workspace.toml`, a
   `--config` file, or a role's `budget`), `subscription_window_max_percent`
   included, is not applied and not passed over: new work of that layer's scope
   waits or is refused as in item 5, and the message names the new file and the
   keys to move. Where a spend file sets caps, a key left in the old place that
   changes how they count does the same: `hard_limit_percent`,
   `subscription_accounting`, `unpriced_model_policy` or a pin of a spend key.
   Any other spend key there is reported and ignored. A `config.toml` that does
   not parse cannot be searched for caps; its report says so. One that parses is
   searched, also when it has another mistake.
8. **A file that disappears.** Deleting the file is a way to remove the caps, so
   it is allowed. The server stores each level's last valid caps. When the file
   is gone at two looks 30 seconds apart, those caps end, and one inbox item
   says which level lost its caps and when. Until the second look the last valid
   caps hold, so an editor that replaces the file causes neither a gap nor an
   item. The server records the end of the caps. The item appears once for each
   disappearance, also when the server was not running then. It goes to the
   server's owner, for a repository's file to the repository's organization. On a
   multi-tenant server the other files belong to whoever runs it, who has no
   inbox there, and the server's log says it instead.
9. **No sandboxed agent can write it.** The sandbox makes the system, managed and
   user spend files read-only for the agent, and a missing one cannot be created.
   A repository's file counts only as it stands on the default branch, so what an
   agent changes in its checkout or on its own branch has no effect; the
   repository's rules decide who may land a change there. Caps that no landed
   change may alter, and those of a repository without a remote, belong in the
   organization's settings or the system file. Where agents run
   without a sandbox, the caps belong in the system file, writable by the
   administrator only, or in the organization's settings.

10. **No transition.** The release that brings the spend files applies items 1
    to 9 at once. A server whose `config.toml` still holds a cap takes no new
    work of that file's scope after the upgrade, until the cap is moved; the
    refusal, the server's log, one inbox item and `ah config --explain spend`
    name `spend.toml`, each old key and the place it moves to. The release notes
    say so first. Work that already runs goes on.
    - **Moving a cap in time.** Before the upgrade the cap is written into
      `spend.toml` and the old key stays, because the release before does not
      know `spend.toml`. The old key is removed together with the upgrade, in the
      same switch.
    - **Role budgets in the database.** The upgrade copies the role budgets of
      the `org` settings into the organization's spend settings and leaves the
      old rows, because a server of the release before may share the database and
      reads them. The new release ignores the old rows, and they are no cap in
      the old place (item 7). A later release removes them.
    - **Going back.** The old rows keep the role budgets in force for the release
      before. For the files the release notes say: put the caps back into
      `config.toml` before going back.
    - `"both"` and `"quota_only"` keep their meaning until the release that
      brings the two units (§ "Which level decides, and the unit of a cap on
      subscription work", item 7).

11. **Departments and roles on a server with several organizations.** A cap for a
    department or a role in a system, managed or user file counts for each
    organization by itself, because a slug names a team only inside its
    organization. Whoever wants one total for the server sets the server's own
    cap.
    _Approved 2026-12-29 by policy (routine Design, under the operator's ruling
    of 2026-12-21)._
12. **A top-up of a file's cap.** An approval can raise a cap that stands in a
    file, for the current window, as it raises any other cap (§ "Resuming via
    CLI, REST, and WebUI"). It is a row in the database that names the level, it
    never changes the file, and it ends with its window.
    - It raises that level's cap alone. An approval by an organization never
      raises a server's cap. When the caps of two levels have tripped, the
      refusal and the inbox card name both, and work goes on once both are free.
    - It needs a person with authority over that level. On a single-user server
      that is its owner, for every file. On a multi-tenant server it is the
      holders of `spend.approve` in a repository's organization, for that
      repository's file. For the system, managed and user files nobody can
      approve one through Agent Harbor there: the refusal names the file, and
      whoever runs the server edits it.
    - What an agent or the Manager may approve does not change.
    - Rows from before keep the level they were given for. A row whose level
      cannot be told counts for none, and the release notes say so.

    _Approved 2026-12-29 by policy (routine Design, under the operator's ruling
    of 2026-12-21)._

### The proxy keeps a budget

**Decided** (q-20261226T101027-c36406, 2026-12-27): "Reuse the server's last
answer and maintain a budget within the proxy. I don't see an issue if the
server is not reachable for hours under this model. Whether the proxy should
refuse traffic when the server cannot be reached at all and a budget cannot be
establish should be a configuration option".

So the proxy does not ask the server before every turn.

_approval: pending_ for the rest:

1. **The server's answer.** When a session is prepared, its proxy asks the
   server once. The answer lists each cap that counts the session's work, the
   workspace breaker's ceilings included: its scope, window and the window's
   end, unit, percentages, limit with and without top-ups, and what is left. It
   also has the modes, the version of the price table, and the plan-cost factor
   of each account, model class and speed mode the session can use. "No cap" is
   an answer too: the proxy then checks nothing, but still reports usage and
   refreshes, so a cap set later reaches it. "The caps cannot be read" is the
   third answer (§ "Caps have a file of their own", item 5). The server resolves
   every policy and scope; the proxy counts.
2. **One count for each cap in a proxy process.** The process keeps one count
   for each cap, keyed by the level that set it, its scope, its window and its
   unit, and all sessions it serves share it. The scope names its organization,
   except where it spans several, as the server's does: such a cap has one count
   for all of them. A session only names the caps that count it. Before a turn
   is sent, one step under one lock checks every cap of the session and takes
   the turn's estimate (§ "Boundary 1", item 3) off each; the estimate is
   written to the proxy's file (item 5) before the turn leaves. The final usage
   then replaces it. Two sessions of one process with $1 left, and the server
   away, thus share that $1 and do not get $1 each. They can pass it by at most
   the cost of the last turn sent while something was left, plus what turns in
   flight cost above their estimates. When a cap has nothing left, the proxy
   asks the server once more, and refuses the turn on that answer, or when the
   server is away, with a `429` of type `budget_circuit_breaker_tripped`. So an
   approved top-up counts from the first turn after it. A turn in progress is
   never cut off.
3. **Refreshing.** After each turn the proxy reports the usage in the background,
   and the reply is the server's newest answer. While any of its sessions is
   active, the process also asks once every 30 seconds, for all its sessions
   together. An approval, an edited cap or other work's spend therefore reaches a
   connected proxy within 30 seconds. Each answer has a sequence number and names
   the last report of this process that it counts. The proxy takes its own turns
   that the answer does not count off what is left, and drops an answer older
   than the one it holds.
4. **Server away.** When the server does not answer (unreachable, timed out, or a
   `5xx` other than `spend_policy_unreadable`), the proxy goes on with its last
   answer, for as long as the budget in it lasts. The answer does not expire. "No
   cap" is kept in the same way: work that nothing caps goes on through the
   outage. The session shows that the server is away and since when.
   - When a calendar window ends meanwhile, the proxy counts the new window from
     zero against the same limit; a top-up approved for the old window does not
     carry over.
   - A session prepared while the server is away has no answer of its own. It is
     held to the caps the process already counts for another session and that
     count this one as well: those of the same organization, and of the same
     user, repository, team, role or task. Its budget is then incomplete, and
     item 6 decides about the caps the process does not count: `"refuse"`
     refuses the turn, `"refuse_if_capped"` refuses it when such a cap is known,
     and `"allow"` lets it through. A broken spend file that covers the session
     refuses under every value. The session shows that some of its caps may be
     unknown until the server answers. When the process holds no cap that counts
     it, item 6 decides alone.
   - A refusal of the session's credential is an answer, not an absence: the
     proxy sends nothing more for that session.
5. **Usage is delivered late, not lost.** The proxy keeps its last answer, its
   own count and the usage it has not delivered in a file outside the sandbox,
   so they outlive its restart. It delivers the usage until the server confirms
   it, trying at least every 30 seconds also while none of its sessions is
   active; `(session_id, request_id)` makes a repeat harmless. Usage carries the
   time of its turn and counts in that time's windows of the ledger. Metrics
   cannot be dated back, so the proxy's own metrics count a turn when it ends,
   with or without caps, and whether or not the server answers. After its
   session ends, the spend credential still delivers usage, and nothing else. A
   virtual machine is not removed before its undelivered usage is copied out.
6. **No budget at all.** When the server cannot be reached and there is no last
   answer, `[spend] when_server_unreachable` decides:

   | Value                          | Effect                                                                                                                                                                                      |
   | ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
   | `"refuse_if_capped"` (default) | Refuses with `503 spend_gate_unavailable` when a cap is known (in a spend file on the proxy's machine, or in an earlier answer for the same organization). Otherwise lets the turn through. |
   | `"refuse"`                     | Refuses always.                                                                                                                                                                             |
   | `"allow"`                      | Lets the turn through.                                                                                                                                                                      |

   Every turn let through shows a notice in its session, and its usage is
   reported and counted later. The proxy reads the key from the system, managed
   and user spend files on its machine; an organization's value reaches it with
   an answer. When several of them set it, the strictest holds: `"refuse"`, then
   `"refuse_if_capped"`, then `"allow"`. The proxy reads files only when it has
   no answer, and only those whose scope covers the session; a broken one among
   them refuses under every value.

7. **Several proxies can pass a cap together.** Each proxy process counts what
   is left on its own. A wrapper that serves one session is a process of its
   own; a proxy that serves many sessions is one. While the server answers, a
   cap can be passed by the turns made between two refreshes. While it is away,
   each proxy can spend all that was left in its last answer. Example: $60 is
   left of an organization's $500, and five proxies lose the server. Together
   they can spend $300, which is $240 over the cap, plus at most the last turn
   of each proxy and what turns in flight cost above their estimates. Each
   window that begins while the server is away adds up to four more times its
   limit in the same way.

   | Way                                            | Server away                                      | Cost                                                                                           |
   | ---------------------------------------------- | ------------------------------------------------ | ---------------------------------------------------------------------------------------------- |
   | **The whole rest to each proxy** (proposed)    | Work goes on until each proxy has spent the rest | The cap can be passed, up to the rest times the number of the other proxies                    |
   | A share per proxy (in the example $12 to each) | The cap holds for the turns the proxies count    | A busy session stops at $12 while four idle ones hold $48; each start and end moves the shares |

   The whole rest is proposed because it keeps work going for hours without the
   server, which is what the decision accepts. A cap that has to hold without
   the server is a branch's cap, because one proxy counts it. The exception is a
   session whose nearer proxy sends some turns past the counting one (item 10):
   then two proxies count it, and each holds the whole rest.

8. **Subscription windows.** For `subscription_window_max_percent` the proxy uses
   the newest reading it has, its own observation of the provider's answers
   included.
9. **A launch without a proxy that can count** stays refused while a cap applies
   (§ "The session's gate in its proxy", item 7).
10. **A turn that passes two proxies** is counted by exactly one. Among the
    proxies the server prepares for the session that can read the request and
    the provider's usage, it is the one furthest from the agent. That is most
    often the one many sessions share: forty wrappers in front of one remote
    proxy then share its one count, and don't hold what is left of a cap forty
    times. A relay that only tunnels the connection reads neither and never
    counts.
    - **Who counts.** The server says in each preparation which part the proxy
      has. It gives the counting part only to a proxy that has said it follows
      this rule: when the furthest has not, the next nearer one that has counts
      instead. When none has, the session goes on as before and the server
      reports it. The counting proxy is given the session's gate. A nearer one
      is told which proxy counts, and forwards turns to it without a check or a
      report. A turn that a nearer proxy sends any other way does not pass the
      counting one, so the nearer proxy counts it, with a gate of its own for
      such turns. A refusal by the counting proxy is final: the nearer one hands
      it to the agent and does not send the turn another way. When a turn did
      reach the counting proxy and is then sent another way, for example because
      the connection broke, the second attempt is a turn of its own, with its
      own request id. Nothing in a request can say who counts, because the agent
      writes the request.
    - **A part that is missing.** A proxy that follows this rule may have no
      part for a session: the server was away when the session was prepared, or
      its preparation follows the rule but the part is absent or not understood.
      The proxy asks the server for its part until it has one. Meanwhile it
      checks the turns itself, as items 4 and 6 say for a session with no answer
      of its own, and keeps their usage in its file. In the second case,
      `"refuse_if_capped"` holds even where the setting is `"allow"`: a cap is
      known from a spend file on the proxy's machine or from an earlier answer
      for the same organization. Once it knows its part, it delivers the kept
      usage if it is the counting proxy, or if the turn did not pass the
      counting one; otherwise it drops it, because the counting proxy reports
      the same turns. A session that an older server prepared goes on as before
      and is not refused for this. The preparation carries the version of the
      rule, which tells the two apart.
    - **Token metrics are separate from spending.** A proxy that several
      sessions share records the tokens of every turn it can read, also when it
      does not count the turn's spend. A label on the metric tells the records
      of one turn apart: a proxy marks a turn as counted elsewhere only when it
      was told that another proxy counts it and it forwarded the turn there.
      Every other turn is marked as counted here. A sum over the turns counted
      here therefore leaves none out, and has each turn once wherever the
      proxies know their parts. Without parts, as with an older server, two
      proxies of a chain can both mark a turn as counted here. The recorder's
      own `gen_ai.client.token.usage` describes the same turns again, so the two
      sources are never added together.

### Which level decides, and the unit of a cap on subscription work

**Decided** (q-20261226T154004-496ff4, 2026-12-27): "B: the organization
decides". Where the managed file and the organization both pin how spend is
counted, the organization's pin decides. Item 8 below proposes how far this
goes.

**Decided** (the same question, 2026-12-27): "I think the user should be able to
choose whether the caps under subscriptions should be expressed in API equivalent
terms or in our estimated real subscription dollar value terms".

_approval: pending_ for the rest:

1. **The key.** `subscription_accounting` takes the unit in which USD caps count
   a turn that a subscription served:
   - `"api_equivalent"` (default): what the turn would cost at the provider's API
     prices.
   - `"plan_cost"`: the estimated real cost, the plan's price divided by its
     worth, times the API-equivalent cost
     ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost)).

   Example: a plan costs $200 a month and is estimated to deliver work worth
   $2,000 at API prices. A turn worth $5.00 at API prices takes $5.00 off a cap
   under the first and about $0.50 under the second.

2. **Each level chooses for its own caps.** A cap counts in the unit chosen by
   the level that set it; a level that chooses none counts in
   `"api_equivalent"`. One turn can therefore count in both units, against
   different caps, and no level's choice loosens another's cap; the one
   exception is a pin, as item 8 says. Changing the unit converts no cap: $500
   stays $500, in the other unit. The settings screen and `ah config` say so
   before saving, and for an edited file the server says so once in the inbox.
   Turns billed per token count at their price under both.
3. **Always shown as an estimate.** Every plan-cost figure, in a cap, a refusal,
   a page or a report, carries `≈$` and the word "estimated", with the
   API-equivalent figure beside it. A refusal names the unit of the cap.
4. **The ledger keeps the API figure.** `cost_microdollars` stays the
   API-equivalent cost in both units. The plan cost is stored beside it, at the
   estimate in force when the turn settles, and summed in the rollups as well. A
   later, better estimate changes no past turn, so it never trips or releases a
   cap by itself. As both sums are kept, a change of the unit applies to the
   current window from the next check on.
5. **No estimate, and other amounts.** A turn whose account has no plan cost
   counts at its API-equivalent cost and is marked so. A model without a price
   follows `unpriced_model_policy` under both units. Reservations and a turn's
   pending estimate are converted like turns. A task's own `budget`, the
   workspace breaker's ceilings and a delegated agent's monthly budget stay
   API-equivalent. A top-up is in the unit of the cap it raises. An approval
   envelope of `[org.spend]` is compared with that amount as it stands, without
   conversion, so the same envelope approves more work, measured at API prices,
   for a cap in `"plan_cost"`.
6. **What the estimate is not.** It is an average. The turns of a month add up
   to the plan's price only when the plan is used up; a flat fee is owed even
   when no turn is made. A provider's own limits are capped by
   `subscription_window_max_percent`, not in dollars.
7. **`quota_only` and `both` end.** The two units replace `"quota_only"`, and
   `subscription_window_max_percent` applies whenever it is set, under both
   units, which is what `"both"` was for. `"both"` is read as
   `"api_equivalent"`. `"quota_only"` is refused when it is saved; one that is
   already stored, or in a spend file, makes that level's settings broken, with
   a message that names the two units. Until this is built, both keep their
   present meaning (§ "Precision and Accounting Rules", item 3).
8. **How far "the organization decides" goes.** It covers
   `subscription_accounting` and `unpriced_model_policy`: a pin of the
   organization, or else of the team, replaces the managed file's mode, for the
   managed file's own caps as well. This can loosen a cap of the managed file:
   in the example of item 1, tenfold. It changes nothing for the caps of the
   system, a user or a repository. The managed file's `"refuse"`, the strictest
   `unpriced_model_policy`, stays. A pin of the system file always holds.
   Without a pin, item 2 holds.

### What this section replaces

_approval: pending_, as far as a replacement goes beyond the quoted decisions.

| Passage                                                                                                                                                             | Now                                                                                                                                             |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| § "Schema in `.agents/config.toml`": the place of `[spend]` and `[org.roles.budget]`                                                                                | The spend file; the keys stay, `[org.roles.budget]` becomes `[spend.roles.<role>]`                                                              |
| § "Layered Precedence", item 1: a malformed `[spend]` refuses config resolution                                                                                     | Only the work of that file's scope stops                                                                                                        |
| § "Layered Precedence", item 2: one cap merged from all layers, with pins, CLI flags and modes                                                                      | Each level's caps stand by themselves, and work has to fit all                                                                                  |
| § "Precision and Accounting Rules", item 3: the modes `quota_only` and `both`                                                                                       | The two units                                                                                                                                   |
| § "Boundary 1", items 1 and 3: check and pending entry are one transaction under the server's lock, and what a scope can exceed its limit by                        | The proxy checks and holds the entry; item 7 of "The proxy keeps a budget" states the excess                                                    |
| § "The session's gate in its proxy", items 1 to 4 and 6: a request to the server for each turn, the credential's end, and `503` whenever the server does not answer | The proxy's own budget; the credential still delivers usage after the session; `503 spend_gate_unavailable` only without a budget               |
| § "Workspace-Template Circuit Breaker", items 2 and 6: a new task's first dispatch is refused, and the proxies do not apply the breaker                             | It waits, also when the breaker's configuration cannot be read; later dispatches are refused as before; the proxy counts the breaker's ceilings |
| § "Database Tables"                                                                                                                                                 | Scopes `server`, `user` and `repository`; the plan cost in entries and rollups                                                                  |
| § "REST Endpoints", "M1 status of the policy routes": task creation refuses a misspelled key with `400`                                                             | The task is created and waits                                                                                                                   |
| [Configuration.md](Configuration.md): "Locations", "The managed layer", "Host layers under a test run", "Non-overridable pins", "A layer that does not load"        | These get the spend files, withheld from test runs like the other host files, and the rules above for spend keys. They change with the code     |

---

## Real-Time Enforcement Architecture

```text
┌────────────────────────────────────────────────────────────────────────────┐
│                        Agent Process (Claude / Codex / …)                  │
└───────────────┬────────────────────────────────────────────▲───────────────┘
                │ 1. LLM Request (HTTPS MITM / Base-URL)     │ 5. Streamed Turn
                ▼                                            │    or 429 Pause
┌────────────────────────────────────────────────────────────┴───────────────┐
│                   llm-api-proxy / ah-active-proxy                          │
│                                                                            │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ 2. Pre-Turn Spend Gate (SpendEnforcer::check_turn_admission)         │  │
│  │    - Evaluates Branch, Campaign, Role, Dept, Org windows             │  │
│  │    - If any scope >= 100% hard cap -> Refuse new turn, emit          │  │
│  │      BudgetCircuitBreakerTripped, transition to PausedByBudget       │  │
│  └──────────────────────────────┬───────────────────────────────────────┘  │
│                                 │ Allowed                                  │
│                                 ▼                                          │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ 3. Upstream Provider Call & Active Proxy Pipeline                    │  │
│  │    - In-flight stream NEVER severed mid-turn by budget gate          │  │
│  └──────────────────────────────┬───────────────────────────────────────┘  │
│                                 │ Turn Complete                            │
│                                 ▼                                          │
│  ┌──────────────────────────────────────────────────────────────────────┐  │
│  │ 4. Post-Turn Cost Settlement (ah-llm-cost + SpendLedgerStore)        │  │
│  │    - normalize_usage() -> UsageBreakdown (uncached, cache_read,      │  │
│  │      cache_write_5m/1h/default, reasoning/output)                    │  │
│  │    - PriceTable::cost() -> CostBreakdown (USD microdollars)          │  │
│  │    - Atomically commit turn spend to SQLite/Postgres ledger          │  │
│  │    - Crossed 80%? Emit SpendWarning. Crossed 100%? Arm breaker.      │  │
│  └──────────────────────────────────────────────────────────────────────┘  │
└────────────────────────────────────────────────────────────────────────────┘
```

### Precision and Accounting Rules (`crates/ah-llm-cost`)

1. **Integer microdollars (`i64`, `1e-6 USD`) in the ledger**: Floating-point
   accumulation (`f64`) across thousands of turns can drift by sub-cent rounding.
   The spend ledger converts `CostBreakdown::total()` from `ah_llm_cost::PriceTable`
   into exact integer **microdollars** (`1 USD = 1_000_000 microdollars`, matching
   `PER_MILLION` in `crates/ah-llm-cost/src/prices.rs`) when persisting and comparing
   against ceilings. The conversion is `CostBreakdown::total_microdollars`
   (`PriceTable::cost_microdollars`): one turn's `f64` total rounded to the
   nearest microdollar, once, so rounding never accumulates beyond half a
   microdollar per turn. Every later sum and comparison is integer arithmetic;
   a limit trips when `spent × 100 >= limit × hard_limit_percent`.
2. **Full prompt-cache and reasoning token fidelity**:
   Every turn's cost is computed from `ah_llm_cost::UsageBreakdown`:
   - `uncached_input`: billed at `ResolvedRates::input` (including long-context
     rate switches above `threshold_tokens`).
   - `cache_read`: billed at `ResolvedRates::cache_read` (e.g., `0.1x` base
     input on Anthropic and OpenAI).
   - `cache_write_5m`, `cache_write_1h`, `cache_write_default`: billed at their
     respective tier multipliers (e.g., `1.25x` for 5-minute writes, `2.0x`
     for 1-hour writes).
   - `output`: includes both visible completion tokens and reasoning/thinking tokens
     normalized by `ah_llm_cost::normalize_usage`, billed at `ResolvedRates::output`.
3. **Subscription quota equivalents** (_the modes change: [the unit of a cap on subscription work](#which-level-decides-and-the-unit-of-a-cap-on-subscription-work)_):
   When a request is served by a subscription credential (`AuthMode::Subscription`
   or OAuth account in `SessionAccountBinding`), the enforcer records:
   - the API-equivalent microdollar cost from `PriceTable` (enforced against USD
     caps when `subscription_accounting` is `"api_equivalent"` or `"both"`), and
   - the latest live window utilization (`used_percent`) from
     `ah_local_db::AccountLimitStore` (enforced against
     `subscription_window_max_percent` when `subscription_accounting` is
     `"quota_only"` or `"both"`).

   **Funding.** Every ledger entry records how its turn was paid for,
   `funding`: `subscription` for a turn a subscription credential served,
   `metered` for any other. The API-equivalent cost of a `subscription` turn
   is recorded in every mode, so usage reports stay whole, and the rollups
   keep it apart from the metered cost (`subscription_microdollars`, § "Database
   Tables"). A USD cap weighs the cost its mode enforces: under `"quota_only"`
   the metered cost alone (`spent_microdollars - subscription_microdollars`),
   under `"api_equivalent"` and `"both"` the whole of `spent_microdollars`.
   Because both sums are kept, a change of `subscription_accounting` applies
   to the next check, to the window's turns before it as well. A pending entry
   carries the funding of the account it was admitted for. When settlement
   records another account (§ "Database Tables", "Pending entries", says
   which it may record), it records the funding the server's own record
   holds for that account, and `subscription_microdollars` moves by its own
   difference. An entry written
   before the ledger recorded funding is `metered`, so its cost counts against
   every USD cap in every mode.

   **The primary window.** `AccountLimitStore::subscription_window_used_percent`
   reads the account's most used account-wide plan window: of its latest
   window rows with scope `""` and a period kind (`rolling_5h`, `daily`,
   `weekly`, `monthly`), the highest `used_percent` as shown at the time of
   the check, where a window that has rolled over reads 0
   (`ah_account_limits::peak_used_percent`). The `rolling_5h` row of an
   account whose five-hour limit is `absent` is superseded and is not one of
   them ([Account Limits Dashboard § Accounts with no 5-hour limit](Account-Limits-Dashboard.md#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).
   Per-model and per-feature
   windows, per-minute API windows, balances, overage and load reports are
   not counted. A turn trips the cap when that reading is at or above
   `subscription_window_max_percent`.

   **No reading.** When the window cap applies but the account limits store
   holds no percentage for the account, the turn is admitted with a
   `subscription_window_unknown` notice. A percentage is never estimated
   (§"Non-Goals").

   Under `"quota_only"` a subscription-backed turn is not held to any USD cap,
   so the unpriced-model rule below does not apply to it either. Token caps
   apply in every mode.

   **Subscriptions count.** _Approved 2026-12-26 by operator (q-20261226T070351-1acd31) (§ "One ledger, upfront refusal, and
   no budget" item 1)._ A subscription's turns count at their imputed
   API-equivalent cost against every USD cap of the work's hierarchy, the
   workspace's and the team's included (whether the organization may still
   choose `"quota_only"` is open, § "Layered Precedence and Monotonic
   Tightening" item 2). _Pending the operator's review (M15 Spec Changes, 2026-12-26): a workspace setting that
   makes the workspace's own caps (its breaker ceiling and its `workspace`
   scope's caps) weigh metered cost only, as the answer to question M6-3-d
   was read, while the team's and the organization's USD caps keep counting
   subscription usage; this needs a mode per cap, which today's single
   `subscription_accounting` does not have. Until it is decided, no such
   setting applies._ _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26):_ which subscription window and which
   account serve a request are decided by account selection
   ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)), not by this
   specification.

   _The unit of a cap on subscription work is chosen by each level: [the unit of a cap on subscription work](#which-level-decides-and-the-unit-of-a-cap-on-subscription-work) (operator decision of 2026-12-27; the details there pending approval)._

4. **Unpriced model handling**:
   If `PriceTable::cost` returns `None` (unknown model ID or prompt exceeding
   `max_prompt_tokens`), and any active scope enforces a USD cap:
   - Under `unpriced_model_policy = "refuse"` (the default), the pre-turn check
     refuses the request before calling the upstream provider (using the request's
     `model` field) with error `unpriced_model_under_usd_budget`.
   - Under `unpriced_model_policy = "allow_if_token_capped"`, the turn is allowed
     only if every scope that carries a USD cap also carries a finite token cap
     (on any window).
5. **Order of the pre-turn checks** (`SpendEnforcer::check_turn_admission` in
   `crates/ah-llm-cost/src/spend.rs`, a pure function over the scopes' spend (Boundary 1, item 1) and
   the live reading the caller passes in): first every USD and token cap (the
   most used tripped cap is reported, `budget_exhausted`), then the
   subscription window cap (`budget_exhausted`, unit
   `subscription_window_percent`), then the unpriced-model rule
   (`unpriced_model_under_usd_budget`). An admitted turn carries a soft warning
   for each cap at or above its `soft_warn_percent`.

### Boundary 1: `llm-api-proxy` and `ah-active-proxy` Turn Gate

The proxy enforces spend at the **HTTP/SSE/WebSocket request boundary** (both the
explicit base-URL path in `crates/llm-api-proxy/src/proxy.rs` and the transparent
TLS MITM path in `crates/llm-api-proxy/src/mitm.rs`, plus `ah-active-proxy` item
transactions):

1. **Pre-turn admission check (`check_turn_admission`)** (_where it runs changes: [The proxy keeps a budget](#the-proxy-keeps-a-budget)_):
   Before opening or forwarding an upstream LLM request for `(session_id, task_id,
role, team_id, org_id)`:
   - Read the spend of every applicable scope of the session's hierarchy from
     the shared ledger's rollups, which hold the committed turns and the pending
     entries of the turns in flight (item 3, "Attempts with unknown usage").
     The task's own ceiling, the `budget` of
     [Task-Orchestration-SDK.md §"Spend budget"](Task-Orchestration-SDK.md#spend-budget),
     is one of the applicable scopes, with the task's spend in that
     ceiling's unit. It is a cap on the task's `campaign` row in its
     `per_campaign` window, the row that every settled turn of the task's
     sessions updates, so a refusal by it names `campaign` and
     `per_campaign`. It trips once that spend reaches `total`: its hard
     threshold is 100%, a token ceiling is the smallest whole number of
     tokens at or above `total`, and a USD ceiling is `total` in
     microdollars, rounded as an authored USD cap is (§ "Layered Precedence
     and Monotonic Tightening", "Normalisation"). It warns at the
     organization's `soft_warn_percent`. When the policy also caps the
     task's `per_campaign` window, both caps apply, and a refused turn's
     breaker signal carries the thresholds of the cap that refused it.
   - The check and the insert of the admitted turn's pending entry are one
     transaction, under the organization's admission lock of Boundary 2, so a
     turn admitted on one process or server is counted by every check that
     follows it. Concurrent turns therefore cannot all pass on one total: a
     scope's spend exceeds its hard limit by at most the cost of the last turn
     admitted below it.
   - If the session is already in `SessionStatus::PausedByBudget` or any applicable
     scope's `effective_spent >= effective_hard_limit`:
     - Do **not** forward the request upstream.
     - Transition the session (and owning campaign if a campaign/role/dept/org cap
       tripped) to `PausedByBudget` if not already paused.
     - Return a structured `429 Too Many Requests` response with body:
       ```json
       {
         "error": {
           "type": "budget_circuit_breaker_tripped",
           "code": "budget_exhausted",
           "message": "Session paused by hard spend circuit-breaker (role 'implementer' per_branch_usd: $10.04 / $10.00). Approve additional budget via `ah session resume <id> --approve-budget +$10` or the Smart Inbox.",
           "scope": "role:implementer",
           "window": "per_branch",
           "unit": "usd",
           "limit": 10.0,
           "spent": 10.0412,
           "sessionId": "01J...",
           "campaignId": "01J..."
         }
       }
       ```
     - Signal the local recorder / supervisor via the notification socket so the
       agent harness parks cleanly in `PausedByBudget` rather than entering a blind
       exponential backoff retry loop. The signal is the breaker-armed signal of
       the refused limit, with that limit's thresholds, and it is raised for a
       refused USD or token cap. It is forwarded on every proxy path: the base-URL
       Anthropic Messages, Chat Completions, Gemini, Cursor and Responses
       routes, and the TLS MITM HTTP/1.1, HTTP/2 and WebSocket paths.
2. **In-flight turn completion**:
   Once `check_turn_admission` admits a request, the upstream response stream (and
   any `ah-active-proxy` deterministic output correction transaction on that turn)
   runs to completion without interruption. Only a catastrophic runaway-stream byte
   fuse (`ah_active_proxy::limits`) can abort a single stream mid-flight.
3. **Post-turn settlement (`commit_turn_spend`)**:
   When the response completes and `ah_llm_cost::normalize_usage` extracts the final
   `TokenUsage`:
   - Compute `UsageBreakdown` and `CostBreakdown`.
   - Write the turn delta to `SpendLedgerStore` (and emit `SessionEvent::LlmRequest`).
   - Re-evaluate utilization across all scopes:
     - If utilization crosses `soft_warn_percent` (e.g., 80%) for the first time in
       the current window/override epoch, emit `SessionEvent::SpendWarning` and
       queue a soft-warning notification.
     - If utilization reaches or exceeds `hard_limit_percent` (100%), arm the
       circuit breaker immediately so the session transitions to `PausedByBudget`
       as soon as the current tool turn settles, before the next LLM request.

   **Attempts with unknown usage.** Before forwarding a turn, the proxy records a
   pending entry for its `request_id`. The entry carries an estimate made from the
   request: its input, counted locally and priced at the input rate, plus its
   `max_tokens` (the model's output limit when the request names none) priced at
   the output rate. Settlement with the final usage replaces the estimate. A turn
   that ends without one (the stream breaks or is abandoned, the upstream fails
   after generating, the proxy stops) keeps the estimate as its cost, marked
   `usage_unknown`, and that cost counts against every cap. A proxy that starts
   settles the pending entries it left as `usage_unknown`. The entry's states are
   `usage_state` in [§ Database Tables](#database-tables-cratesah-local-db).
   ☐ Not built: today a turn without usage writes nothing
   ([issue](../issues/2026-11-30-a-proxied-turn-that-ends-without-a-usage-report-is-never-written-to-the-spend-ledger.org)).

   **The scopes a turn is recorded under.** _Pending the operator's review
   (M12 Spec Changes, round N), except the `workspace` scope:_ _Approved
   2026-12-18 by ZK (M6-3, re-asked)._ A turn is recorded under the scopes of
   its session's gate, which the server resolves
   (§ "The session's gate in its proxy"): the organization (`org_id`); the
   department, the slug of the team that owns its task (`team_id`, as
   § "Boundary 2" keys it); the **workspace**, the catalog workspace its work runs for
   (`workspace_uid`, resolved as § "Workspace-Template Circuit Breaker"
   item 1 resolves it, and absent for work of no catalog workspace); the
   campaign, its task (`campaign_id`); the role the session runs as, its
   `sdk.role` label; and the branch, the session. A delegated agent's turn is recorded under the
   role `delegated_agent`, the campaign `delegated-agent:<agent_id>`
   (§ "Current State") and the workspace the agent belongs to
   (_routine Design under the operator's ruling of 2026-12-21;
   independently reviewed 2026-12-25_). A turn of
   the Manager's own model requests is recorded as § "The session's gate
   in its proxy" item 5 says.

   **The initiating task.** _Approved 2026-12-26 by operator (q-20261226T070351-1acd31) (§ "One ledger, upfront refusal, and
   no budget" item 2)._ The campaign a turn is recorded under is the task
   that initiated its work. A supervisor's or an engine task's requests, and
   every request of a message chain between agents, are recorded under the
   task whose work started them, so their spend rolls up through that task's
   workspace, team and organization. _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26): they are recorded with the
   role they run as, and their roll-up through the workspace waits for the
   ledger's workspace scope (milestone M11)._

#### The session's gate in its proxy

_The operator's decision of 2026-12-27 replaces the request to the server for
each turn and changes items 1 to 4 and 6: [The proxy keeps a budget](#the-proxy-keeps-a-budget)._

_Pending the operator's review (M12 Spec Changes, round N; M12 Outstanding
Tasks), except the sentences of items 5 and 7 that
carry the operator's answers to questions M12-b and M12-c (item 5 from "The
Manager's turns count" to its end; item 7 from "A launch that has no proxy
to hand its gate to" to its end), which are approved 2026-12-26 by operator
(q-20261226T070351-1acd31). Item 8 follows from Shared Principle 21
(adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval:
pending (M15 Spec Changes, 2026-12-26)._ Every model request of a
session is admitted and settled by that session's gate, whichever proxy
serves it: the per-session capture wrapper `ah agent start` runs beside
the agent, a long-running base-URL proxy prepared for the session
(`/prepare-session`), the proxy of a VM guest's local services, or the
remote proxy service
([LLM-Request-Capture.md § Remote proxy service](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote)).

1. **The server builds the gate.** The server that records the session
   resolves its gate (`spend_dispatch::session_turn_gate`): the scopes its
   turns are recorded under (§ "Boundary 1", item 3), the policy caps of
   its role and branch from the configuration layers in force, the task's
   own ceiling (item 1), and the policy modes (`subscription_accounting`,
   `unpriced_model_policy`), over the server's ledger. A proxy never
   resolves a policy, a scope or a ceiling itself.
2. **The proxy asks the server for each turn.** The proxy holds the
   session's gate client: on the base-URL path installed for the session
   and found by its API key (`LlmApiProxy::install_session_spend_gate`), on
   the TLS MITM path the session's `TlsMitmConfig.spend_gate`, and on a
   proxy that serves many sessions, the remote proxy, one per capture
   session. For each turn the client calls two routes of the server:
   - `POST /api/v1/sessions/{id}/spend/admit` with the request id, the
     provider, the model, the account and the request's input token count
     and `max_tokens`. The server answers `200` with the turn's soft-warning
     notices, or the refusal of item 1 (`429 budget_circuit_breaker_tripped`,
     or `403 unpriced_model_under_usd_budget`) with the breaker signal to
     forward. The check and the insert of the turn's pending entry are one
     transaction (items 1 and 3).
   - `POST /api/v1/sessions/{id}/spend/settle` with the request id, the
     provider, the account and the provider-reported usage, or
     `usageUnknown` for a turn that ended without one (item 3). The server
     prices the turn with its price table, records it, and answers whether
     it was recorded, its cost and the warnings and breakers it raised.
     A replayed settlement changes nothing (`(session_id, request_id)`).

   The proxy forwards the signals of both answers on its notification
   socket, as item 1 says. An `ah-active-proxy` item transaction runs in
   the proxy that serves the session and settles through the same client.
   The server's URL reaches each proxy the way the account-limits ingest
   URL does ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)).

3. **The spend credential.** The two routes accept only the session's
   spend credential: a random token the server mints for one session when
   it launches it, keeps only as a digest, and revokes when the session
   ends. It is handed to the proxy with the session: in the per-session
   wrapper's environment, in the `/prepare-session` binding of a proxy on
   this host (`/prepare-session` is plain HTTP, so a proxy on another
   machine is never sent it), in a VM guest's local-services
   configuration, and with the remote proxy's capture session. No process
   inside the agent's sandbox is given it, since every proxy runs outside
   the sandbox. A route called with any other credential (an agent's
   session token, an SDK token, a UI credential, another session's spend
   credential) is refused with `403`.
4. **The limits in force.** Each admission weighs the limits in force at
   the time: an edited policy layer (in the database, through the REST
   policy routes or in a workspace file), an approved top-up, and a change
   of the task's ceiling apply from the session's next turn. The server
   may keep a session's built gate; it builds it again after a write of
   one of the session's policy layers, an approval of one of its windows
   or a change of its task's ceiling, and at most 30 seconds after it built
   it, since a file layer can change with no event, as § "Release when no
   cap blocks" re-reads the caps.
5. **The Manager's model requests.** A Manager evaluation runs as a session
   the server spawns for it, and that session records the session it
   evaluates. Its gate is resolved from the evaluated session's work: the
   evaluated task's campaign, department and workspace, the role
   `manager`, and its own session as the branch. The Manager's turns count
   against the caps of the campaign it serves and against
   that task's own ceiling, as the dispatch gate admits a Manager turn into
   that campaign (§ "Boundary 2" item 1, "A Manager turn"). A review the
   Manager makes counts against the task that caused it, under the role
   `manager`.
6. **A server that does not answer.** Admission fails closed: a turn whose
   admission the server does not answer (unreachable, timed out, or a
   `5xx`) is not sent upstream, and the proxy answers it with
   `503 spend_gate_unavailable`. A settlement that cannot be delivered is
   kept by the proxy and sent again until the server answers it; the
   turn's pending entry counts its estimate meanwhile (item 3).
7. **A session no proxy can gate.** A session the server launches always
   has its gate handed to the proxy that serves it. A launch that has no
   proxy to hand its gate to
   (a launch with no capture proxy, such as `--no-monitoring`,
   or a long-running base-URL proxy on another machine) is refused before
   the agent starts while any cap applies to the session, with a reason
   that names the missing gate. A launch to which no cap applies is never
   refused for having no gate (item 8).
8. **No cap, no admission.** A session to which no cap applies (no cap in
   any layer of its organization, team, workspace, role or branch, no
   workspace breaker ceiling and no task ceiling) has no admission: the
   server's answer to its proxy is "no cap"
   ([The proxy keeps a budget](#the-proxy-keeps-a-budget), item 1), so the
   proxy checks nothing, and its turns never wait on the server, the ledger
   or the organization's admission lock. Their usage is still delivered into
   the ledger by the proxy that serves it (§ "One ledger, upfront refusal,
   and no budget" item 1), after the response has been forwarded
   ([The proxy keeps a budget](#the-proxy-keeps-a-budget), items 3 and 5). A
   launch that no proxy meters (item 7) runs uncharged, because nothing sees
   its calls. _Pending the operator's review (M15 Spec Changes, 2026-12-26): a
   turn of such a session that ends with no usage report is recorded at the
   proxy's own estimate of § "Boundary 1" item 3._

   _Pending the operator's review (M15 Spec Changes, 2026-12-26),
   proposed for the ledger without a budget:_ a slow or failing ledger write
   never fails the call, because the proxy delivers the usage after the
   answer and again until it is accepted (`(session_id, request_id)` makes a
   repeat harmless). Usage is recorded with no cap too, because a cap set
   later in the window counts what was spent before it. A cap set where there
   was none reaches a running session with the proxy's next answer, within
   30 seconds ([The proxy keeps a budget](#the-proxy-keeps-a-budget),
   item 3), not from its very next turn.

### Boundary 2: `ah-manager-agent` and Task Orchestration SDK Dispatch Gate

The Manager Agent (`crates/ah-manager-agent`) and the Task Orchestration SDK
(`crates/ah-rest-server/src/budget.rs`) enforce budgets at **work-dispatch time**:

1. **Pre-dispatch check on `spawnSession`, `ask`, and Manager tools**:
   - Before spawning a sub-session or executing a Manager LLM turn, the dispatcher
     evaluates `SpendEnforcer::check_dispatch_admission(scope, role_reservation)`.
   - Combines **committed spend** across all scopes with **active reservations** for
     in-flight sibling sub-sessions (`remaining - reserved >= required`).

   **The check, exactly** (`crates/ah-llm-cost/src/spend.rs`). The signature is
   `fn check_dispatch_admission(&self, scope, role_reservation)`, where `scope`
   is a `&DispatchScope`, `role_reservation` a `&RoleReservation`, and the result
   a `DispatchAdmission`. `DispatchScope` carries two slices of
   `ScopeSpend` rows: `committed` (the ledger's window rollups) and `reserved`
   (the in-flight reservations, in the same shape). `RoleReservation` is the work's
   `role`, `model`, `usd_microdollars` (`None` when the model is unpriced) and
   `tokens`. For every limit and unit, the work fits when
   `committed + reserved + required <= cap × hard_limit_percent / 100`, in exact
   integers. When several limits refuse, the most used one is reported
   (`Refused { refusal, reserved, required }`). An unpriced reservation under a usd
   cap is refused under `unpriced_model_policy`, as at the turn gate.

   **The scopes a dispatch is weighed against.** The organization's calendar
   windows, the campaign's `per_campaign` window, and the calendar and
   `per_campaign` windows of the campaign's department and of the work's role.
   The campaign's department is the owning team of its task, keyed by the team's
   slug in `[spend.departments.<slug>]` and in the ledger. A dispatch also starts
   a branch, so its reservation must fit the `per_branch` caps of its role, its
   department and the organization's `[spend]` default. Nothing is reserved or
   committed on a new branch, so those caps refuse work whose reservation alone
   exceeds them.

   **Which reservations count.** A reservation is held by a sub-session that a
   dispatch admitted (one carrying an `sdk.role`) and that has not finished,
   anywhere in the organization. It holds `estimate - spent`, floored at zero,
   against the organization's calendar windows and the calendar windows of its
   role and department. Its `per_campaign` reservation counts only against its
   own campaign's caps. A campaign's root session and interactive sessions
   reserve nothing; their spend counts once the ledger commits it. An `ask` and a
   Manager turn are weighed with their estimate when they are admitted, but hold
   no reservation while they run: an ask is recorded as a finished session once
   it is answered, and a Manager turn is not a sub-session. Their spend, too,
   counts once the ledger commits it. Hierarchical
   admission is serialized per organization the way task admission is serialized
   per task ([Task-Orchestration-SDK.md § Spend budget](Task-Orchestration-SDK.md#spend-budget)),
   under the organization's admission lock, taken after the task's when both
   apply and held until the admission is recorded, so no server process
   over-admits.

   **A Manager turn.** The server's evaluation scheduler admits every Manager turn
   before the Manager is asked. The turn is a dispatch of the `manager` role into
   the campaign of the session it evaluates. It needs the `manager` role's token
   estimate and no USD. The turn runs on the Manager agent's model, which the
   server does not price at dispatch, and the turn gate (Boundary 1) prices each of
   its requests. So a usd cap refuses a Manager turn only once committed spend and
   reservations have already filled it. A refused turn ends the evaluation as
   deferred, with `budget_exhausted`: the Manager is not asked and nothing is
   delivered. The gate is the `DispatchAdmitter` trait of `ah-manager-agent`. A
   `ManagerAgentToolRegistry` given one (`set_dispatch_admitter`) admits every tool
   call through it before the tool runs, so a refused call has no side effect. The
   Manager's own SDK calls (`spawnSession`, `ask`, graph nodes) are dispatches in
   their own right and pass the checks above.

2. **Soft warning injection into Manager context**:
   - When any scope serving the campaign is between `soft_warn_percent` (80%) and
     `hard_limit_percent` (100%), the Manager's context reconstruction and
     `sdk.budget()` response include `warning: { scope, window, usedPercent,
remainingUsd, remainingTokens }`.
   - The Manager receives a structured system notice instructing it to avoid
     speculative parallel forks, prefer targeted verification, or ask the human for
     a budget top-up early.

   The warning is the most used scope-window at or above its `soft_warn_percent`
   and below its hard threshold. In the Manager's decision prompt the notice comes
   **last**, under a `# Spend notice` heading. The prompt's start is the cache key
   of its prefix and the part a spawned Manager session's seed strips, so a notice
   placed first would change both whenever a warning came or went.

   `sdk.budget()` returns the task-level snapshot of
   [Task-Orchestration-SDK.md](Task-Orchestration-SDK.md) §"Spend budget" with
   three more fields:
   - `scopes`: one row per configured cap and unit of the organization, the
     campaign, the department and each role the campaign's sessions run as, and a
     `per_branch` row for each in-flight sub-session of the campaign. Each row has
     the fields `scope`, `window`, `sessionId?`, `unit`, `limit`, `spent`,
     `reserved`, `usedPercent` and `status` (`"ok"`, `"warning"` or `"tripped"`).
     `sessionId` appears on `per_branch` rows only. `spent` is committed spend and `reserved` counts the
     organization's in-flight reservations against that cap.
   - `warning`: the warning above, or `null`.
   - `cache`: the fields `cacheReadTokens`, `cacheWriteTokens`,
     `uncachedInputTokens` and `hitRatio`, over the campaign's captured requests. `hitRatio` is
     `cacheRead / (cacheRead + cacheWrite + uncachedInput)`, and `null` before
     any input.

3. **Campaign-wide coordination on hard trip**:
   - When a campaign, role, department, or org hard cap trips while multiple sibling
     sub-sessions are running:
     - Each running sub-session finishes its current turn cleanly and transitions to
       `PausedByBudget`.
     - Pending graph nodes in the Task Orchestration SDK transition to `deferred`
       with `error: "budget_exhausted"`.
     - One consolidated Smart Inbox approval item is created for the campaign (or
       higher scope) so the operator approves once to resume the campaign rather
       than playing whack-a-mole across ten sub-sessions.

   **What pauses the graph.** A campaign, role, department or org cap that refuses
   a graph node pauses the campaign's graph. The refused node and every node still
   `pending` become `deferred`, each with the graph contract's typed error beside
   its `reason`: an `error` object whose `error` is `"budget_exhausted"`, with its
   `detail` and `budget`.
   Running nodes are not stopped. A node refused only by the task-level ceiling, by
   a new branch's `per_branch` cap or by an unpriced model is deferred alone,
   because another node may still fit. The `PausedByBudget` transition of the
   running sub-sessions and the consolidated approval item are specified below
   (§"Graceful Pause, Smart Inbox Escalation, and Resumption Flow").

4. **An exhausted cap refuses upfront.** _Approved 2026-12-26 by operator (q-20261226T070351-1acd31) (§ "One ledger,
   upfront refusal, and no budget" item 4)._ While any cap in a work's
   hierarchy (its task's own ceiling, its campaign, workspace, team or
   organization, in any window) is exhausted, each of these is refused before
   it starts: a new branch (`spawnSession`, a graph node), a new session of
   the task, a continuation of one of its sessions (a follow-up message or a
   resume that would start a turn), and every billable turn (§ "Boundary 1"),
   with a refusal that names the cap. A used-up task ceiling refuses each of
   these for that task alone. _Decided 2026-12-27 by operator for the workspace's ceiling
   (q-20261224T140944-6fe33a); for the other caps approval pending:_
   creating a task is not refused, and the session its creation queues is
   the task's first work, which waits instead of being refused
   ([Work waits at a reached ceiling](#work-waits-at-a-reached-ceiling),
   items 1 and 2). _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26): a cap is
   exhausted once its spend reaches its hard threshold
   (`effective_spent >= effective_hard_limit`, § "Boundary 1" item 1); a
   role's caps refuse the same way; the refusal is the `429 budget_exhausted`
   of § "Boundary 2" item 1 for a dispatch, and for a turn the proxy's `429`
   of type `budget_circuit_breaker_tripped`
   ([The proxy keeps a budget](#the-proxy-keeps-a-budget), item 2), naming its scope, window, unit, limit and spend; a continuation of a
   session already paused by budget keeps the `409 session_paused_by_budget`
   of § "Release when no cap blocks"; a resume that carries an approval
   lifting the exhausted cap (`--approve-budget`, § "Resuming via CLI, REST,
   and WebUI") is not refused by it._

### Workspace-Template Circuit Breaker

_Added 2026-11-23 during milestone M6, where the sections above and
[Workspace Templates](Workspace-Templates.md#how-the-zero-human-keys-are-consumed)
are silent. Items 1-9 were aligned with the operator's answers of 2026-11-24
(M6-1, M6-3, M6-4, M6-6) and approved that day by the operator (relayed by
fm-mgr; M6 Spec Changes A-D). Item 10 was added on 2026-11-24 during
milestone M7 (M7 Spec Changes A and B). Approved 2026-11-29 by ZK (M7-A,
M7-B). Its escalation bullet carries out the operator's
answer M7-3 (b) of 2026-11-29; how it is built (what "acknowledged" means,
the timer, the key and the setting) is pending the operator's review (M7
Spec Changes, round H1). Item 11 was added on 2026-12-04 in M7 part 2
(round I): its first paragraph carries out the operator's answer M6-2 (a)
of 2026-11-24, and how it is built is pending the operator's review (M7
Spec Changes, round I)._

A workspace configured by a Workspace Template has a spend circuit breaker:
the `CircuitBreakerPolicy` its `daily_spend_cap_usd` and
`monthly_spend_cap_usd` options and its `[org.spend]` envelope resolve to
(Workspace Templates §"How the Zero-Human Keys Are Consumed"). That policy is a
pure function of a spent-so-far amount. This plan supplies the amount and
enforces the result at the dispatch gate above. It adds no ledger, rollup or
gate of its own.

1. **Which workspace.** Work runs for the catalog workspace its campaign was
   created for (`tasks.workspace_uid`; `POST /api/v1/tasks` `workspace.id`).
   Work of no task (a Manager turn evaluating a session of no task) runs for
   that session's workspace. Work that runs for no workspace has no workspace
   breaker.
2. **Which policy.** The workspace's database configuration layers
   (organization, the workspace's team, the workspace), resolved as
   `GET /api/v1/workspaces/{id}/org-chart` resolves them, through
   `OrgContext::from_workspace_config` (`OrgContext::from_config`, then
   `with_governance_from_config`). A workspace with no ceiling is `unlimited`.
   A workspace missing from the catalog, or a configuration that does not
   resolve, refuses the dispatch (fail-closed) with `500`, not
   `budget_exhausted`, and never reads as `unlimited`. A workspace deleted from
   the catalog is missing: its tasks and sessions keep its identity
   (`tasks.workspace_uid`), so every later dispatch into them is refused.
3. **Which spend.** The `daily` and `monthly` rollups of the **`workspace`**
   scope keyed by the workspace's uid in `spend_window_rollups`, for the
   current UTC windows: the turns of the work that runs for this workspace
   (item 1), whichever turn writer recorded them (§ "Database Tables", "The
   `workspace` scope"; § "Boundary 1", item 3, "The scopes a turn is
   recorded under"). Each workspace of an organization weighs its own spend
   against its own ceilings, in the workspace scope that the operator's
   decision of 2026-11-24 (M6-3) announced as coming. Spend
   is the ledger's priced spend (microdollars), as for every USD cap. An
   unpriced turn adds none. _Approved 2026-12-18 by ZK (M6-3, re-asked)._
   As built, until milestone M11, the breaker reads the `org` scope of the same
   windows, their top-ups included, and its refusal names `scope: "org"`: a
   workspace is held to its organization's whole spend.

4. **The ceiling in force** is the configured ceiling plus the USD top-ups
   approved for the same window of the workspace's `workspace` scope
   (`spend_budget_overrides`, M5; `CircuitBreakerPolicy::with_top_ups`). A
   top-up of the breaker raises this workspace's own window alone: not the
   organization's window and not another workspace's breaker, and an
   approval of the organization's `[spend]` window does not raise the
   breaker. A window with no configured ceiling stays uncapped.
   _Approved 2026-12-18 by ZK (M6-3, re-asked)._ _Approved 2026-12-17 by ZK
   (M6-3-b (a))._

5. **Two independent ceilings.** The breaker's ceilings are not merged into the
   `[spend]` caps of §"Layered Precedence and Monotonic Tightening", and those
   caps do not populate the breaker. Work must fit both. The tighter one binds.
6. **The gate.** Every dispatch of §"Boundary 2" (`spawnSession`, `ask`, a graph
   node, a Manager turn) into a workspace measures the breaker before the
   hierarchical caps are weighed (`crates/ah-rest-server/src/workspace_breaker.rs`,
   called by `spend_dispatch::admit_dispatch`), unless no cap applies to the
   work at all, when the dispatch's first check skips it (§ "One ledger, upfront refusal, and no budget" item 6; follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26)):
   - **`tripped`** (a window's spend has reached its ceiling in force) refuses
     every dispatch, one that reserves nothing included.
   - **`armed`** asks `CircuitBreakerPolicy::admit_spend_proposal` whether the
     committed spend plus the organization's in-flight USD reservations plus
     the dispatch's own reservation stays within every ceiling, and refuses it
     otherwise. Work whose reservation cannot be priced (an `ask`, or a session
     on a model the price table does not price) counts as zero (operator
     decision of 2026-11-24, M6-4 (b)): it is admitted while the committed
     spend plus the in-flight reservations stay within every ceiling, and
     refused otherwise. Round M6 refused it, as `unpriced_model_policy`
     `"refuse"` refuses it under a `[spend]` USD cap; the hierarchical
     `[spend]` caps are unchanged and still refuse it, so in a workspace that
     has both, the `[spend]` cap's refusal stands.
   - **`unlimited`** changes nothing.

   _A new task's first agent waits instead of being refused (operator decision
   of 2026-12-27): [Work waits at a reached ceiling](#work-waits-at-a-reached-ceiling)._

   Creating a task is not a dispatch, so the breaker never refuses it
   (operator decision of 2026-11-24, M6-6 (a)). `POST /api/v1/tasks` and a
   scheduled task's fire, which creates its task the same way
   (`create_task`), succeed in a tripped workspace: creating a task spends
   nothing, its first dispatch is refused with the `429 budget_exhausted`
   below, a scheduled fire is not lost, and the tasks created during a trip
   run once the breaker admits work again (item 8).

   _Once any cap in the hierarchy is exhausted, no new task starts billable
   work (§ "One ledger, upfront refusal, and no budget" item 4). Creating a
   task is not refused: it is created and its first agent waits (decided
   2026-12-27 by operator for the workspace's ceiling,
   q-20261224T140944-6fe33a; for the other caps approval pending,
   [Work waits at a reached ceiling](#work-waits-at-a-reached-ceiling),
   item 1)._

   The refusal is the `429` `budget_exhausted` of §"Boundary 2" with
   `unit: "usd"`, `scope: "workspace:<workspace uid>"`, `window` set to the refusing window (the most
   used of the tripped windows), `limit` set to the ceiling in force and `spent`
   set to the committed spend. `reserved` and `required` are as above. Its
   `detail` names the workspace and its template. Like any org cap, the refusal
   pauses the campaign's graph. As built, the proxies' turn gate
   (§"Boundary 1") does not apply the breaker, because it does not resolve
   workspace configuration: a session admitted before the trip finishes its
   turns. _Approved 2026-12-26 by operator (q-20261226T070351-1acd31):_ under § "One ledger, upfront refusal, and no budget"
   item 4 the turn gate refuses the turns of a tripped workspace too.
   _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26):_ until the session's gate carries the workspace's spend
   (milestones M11 and M12), a session admitted before the trip still
   finishes its turns.

   The refusal's `scope` is the scope its spend is read from (item 3), and
   the refusal pauses the campaign's graph as an org cap's refusal does,
   because every campaign of the workspace shares the ceiling. The `scope`:
   _Approved 2026-12-18 by ZK (M6-3, re-asked)._ The pause: _routine
   Design under the operator's ruling of 2026-12-21; independently
   reviewed 2026-12-25._

7. **The recorded state.** Each measurement (none is made for a dispatch to
   which no cap applies, item 6) is offered to
   `workspace_breaker_states` (§"Database Tables"), which keeps one row per
   workspace, window and window instance (**window epoch**, keyed by
   `window_start_ms`). Only a transition writes: the first measurement of an
   epoch, or a measurement in a state other than the recorded one. The trip of
   an epoch is therefore recorded once, however many dispatches observe it, and
   the next epoch gets a row of its own. Within an epoch spend only grows, so a
   `tripped` window returns to `armed` only when its ceiling is raised. A later
   trip of that epoch is a new transition. The breaker is measured when work is
   dispatched into the workspace and when its org chart is read (item 12), so a
   trip is recorded at the first dispatch or chart read after the ledger
   reaches the ceiling, not when the turn that reached it settles. The trip
   escalation (M7) reads this row; the Org-Chart view draws its own
   measurement, which records the same row (item 12).
8. **Resumption.** A tripped breaker admits work again when its window rolls
   over (the next epoch starts at zero spend), or when a top-up of its own
   `workspace` window raises the ceiling in force above the spend (item 4).
9. **Not yet frozen: branch promotion.** The freeze depends on Enabled
   Practices EP9 (operator decision of 2026-11-24, M6-1 (a)): it is built
   when EP9's promotion workflow lands, owned by another campaign. EP9's
   workflow, and any manual promotion route it adds, calls the dispatch
   gate's breaker check before it promotes:
   `workspace_breaker::measure` for the workspace, then
   `WorkspaceBreaker::admit` with a zero reservation (`admit(0, Some(0))`:
   nothing in flight and no amount of its own), and a refusal is the
   `429 budget_exhausted` of item 6.
   So a tripped breaker freezes promotion, and an armed or unlimited one
   lets it through. Until then no server path promotes a branch, so none
   can answer `budget_exhausted`. The automatic `agents` → `dev`
   promotion is the workflow of
   [Server-Initiated Workflows](Server-Initiated-Workflows.md#agents-to-dev-promotion)
   (Enabled Practices EP9, planned), and no manual promotion route exists in
   the server or the CLI. The `engineering-department` template's
   `continuous-branch-promotion` heartbeat is workspace configuration only:
   nothing materializes it into a scheduled task (the org-chart matches a
   scheduled task to it by name). A scheduled task's fire creates a task as
   `POST /api/v1/tasks` does, which the dispatch gate does not weigh, and the
   promotion that agent prepares is its own repository work, not a server
   request. The approval route for a trip that paused no session is the
   approval card of M7 (operator decision of 2026-11-24, M6-2 (a)).
10. **The trip's escalation page (M7).** A window found `tripped` pages the
    workspace's `spend.approve` escalation chain, once per recorded trip
    (`crates/ah-rest-server/src/workspace_breaker_escalation.rs`):
    - **To whom.** The chain is the workspace's own organization context, the
      one its policy resolves from (item 2):
      `OrgContext::circuit_breaker_escalation_chain` (`[org.escalation]`
      `spend.approve`, else `default`), its roles expanded in chain order to
      the people who hold them (`circuit_breaker_escalation_people`, each
      person once, at their first role). Its last role is the human of last
      resort the template names (`CircuitBreakerPolicy.escalation_target_role`).
      The page is **one** notification, the escalation item. It names the
      chain's people in chain order (`extras.recipients`), the roles
      (`extras.escalationChain`) and the human of last resort
      (`extras.humanOfLastResort`), and is delivered, as an escalation chain
      is read ("first reachable wins",
      [Organizational Context](Organizational-Context.md) §"[escalation]"), to
      the first of those people bound to an account (`ah-user-ids`), through
      the server's `NotificationRouter`. If nobody acknowledges it in time,
      it escalates to the next reachable person (**Escalation**, below).
      Unlike a budget pause (§"Smart Inbox Escalation & Notification Routing"
      item 2), no envelope filters the chain: a trip suggests no top-up for an
      envelope to cover.
    - **What it is.** The routing contract's `QuotaExceeded`, as for a budget
      pause, with `extras.type = "workspace_breaker_tripped"`, urgency `high`
      and `extras` naming the workspace, its template, the window, the
      epoch's start, the ceiling in force, the spend and the time the trip was
      recorded (microdollars and Unix milliseconds). Its text says which work
      the breaker refuses and when it admits work again (item 8), and quotes
      no dollar amount
      ([WebUI-PRD.md § WUI-AREQ1](WebUI-PRD.md#wui-areq1-no-dollar-costs-in-the-ui)).
      It carries the **approval of its window** (item 11): `extras.approval`
      names the route (`method`, `route`), the `window` and the CLI
      `command`, its amount left as `<delta>`, and its text says who raises
      the ceiling and how, with no dollar amount. A trip pauses no session,
      so no approval route of §"Resuming via CLI, REST, and WebUI" applies
      to it; item 11's route does. The page still expects no response: the
      approval is that route, and acknowledging the page only takes it
      (**Escalation**, below). Nor is it a Smart Inbox item
      (`GET /api/v1/inbox`), whose items are waiting sessions: the page is in
      the recipient's notification inbox (`GET /api/v1/notifications`, the
      WebUI inbox sink).
    - **Once per window epoch.** The page is keyed by the recorded transition
      (item 7), not by any in-memory state: its idempotency key is the
      workspace, the window, the epoch's start and the ceiling in force of the
      recorded `tripped` row, and the notification store keeps one
      notification per key and tenant. Every measurement that finds a window
      `tripped` reads that row and pages only when no notification of its key
      exists. The measurement that recorded the trip therefore pages; a retry,
      a further dispatch, a further settled turn (the breaker is measured at
      dispatch, so a turn pages nothing until the next dispatch measures it)
      and a restart page nothing; two concurrent attempts, in one server or
      two, store one page; the next epoch, and a re-trip of the same epoch at
      a ceiling an approval raised (item 7), are new rows with new keys and
      page again. Each window of the breaker is paged for its own trip. No
      migration is needed: the recorded row and the notification store hold
      all of it.
    - **A crash between the record and the page.** The page is published on a
      task of its own after the transition is recorded (a route's sinks must
      not hold the organization's spend lock the dispatch holds). A server
      that stops in between leaves a `tripped` row with no page; the next
      measurement of the workspace in that epoch (the next dispatch into it)
      finds no notification of the row's key and pages, once. The guarantee
      is therefore: at most one page per recorded trip, and at least one as
      soon as the workspace is measured again in the trip's epoch. A trip
      whose epoch ends with no further measurement after such a crash is
      never paged; its window has rolled over and the breaker admits work
      again (item 8). A page that could not be stored is logged and retried
      the same way. A page that was stored but reached no sink (no route
      selected one, or every selected sink failed) is logged and not retried,
      since its key exists; the publish that lost a race to a concurrent one
      is refused by the store before any sink runs. The dispatch's answer
      never depends on the page.
    - **Escalation (operator decision of 2026-11-29, M7-3 (b)).** A trip
      pages the first reachable person of the chain. If nobody acknowledges
      the page within a timeout (default 30 minutes, configurable), the
      next reachable person of the chain is paged, and so on down the chain
      to the human of last resort. How it is built (pending the operator's
      review, M7 Spec Changes, round H1):
      - _The setting._ `[spend] breaker_escalation_after_secs` (default
        `1800`; §"Schema in `.agents/config.toml`"), resolved like the
        numeric caps (a pin binds with `min`, an unpinned more local value
        overrides) from the organization's `[spend]` layers for the
        workspace's team (the file layers and the organization and team
        database layers, as `paused_process_retire_after_secs` is). Only
        `[spend]` takes it. It sits with this plan's other `[spend]`
        settings rather than among the template's breaker options
        (`daily_spend_cap_usd`, `monthly_spend_cap_usd`), because those are
        declared by each template's manifest and read by Workspace
        Templates. `0` escalates at the escalator's next pass.
      - _Acknowledged._ A page is acknowledged when one of its deliveries is
        `acknowledged` or `responded` in the notification store: the
        recipient acknowledged it (`POST /api/v1/notifications/{id}/acknowledge`,
        `ah notify ack <id>`) or answered it
        ([Notification Routing § Inbox State Machine](Public/Notification-Routing.md#inbox-state-machine)).
        The page's own `completed` state is not an acknowledgement: a page
        that expects no response completes as soon as its sinks deliver it.
        An acknowledgement of any page of the trip, the first or an
        escalation page, stops the escalation. An acknowledgement made
        before the page's delivery is stored is not recorded on any
        delivery today, so it does not stop it (a Notification Routing
        defect,
        `issues/2026-11-29-an-acknowledgement-before-or-during-a-notifications-delivery-is-lost.org`).
      - _The timer._ The stored creation time of the trip's latest page
        (the notification's `created_at`) plus the setting. Nothing is held
        in memory: a restart neither resets nor loses it, as the
        paused-process retirement's grace runs from the stored trip time.
        The server's trip escalator checks every 30 seconds.
      - _Which trips._ Every recorded `tripped` row of a current window
        epoch. A trip whose first page was never stored is left to the next
        measurement (above). A past epoch's trip is over: its window rolled
        over and the breaker admits work again (item 8). A row that a later
        measurement re-armed (an approval raised the ceiling, item 7) is no
        longer `tripped`. A raised ceiling that no measurement has seen yet
        does not stop the escalation, since the breaker is measured at
        dispatch.
      - _Who next._ The next person after the latest page's recipient, in
        chain order (`extras.recipientIndex`, the recipient's index in
        `extras.recipients`), who is bound to an account. The chain is
        resolved again at each pass from the workspace's configuration. Past
        the last reachable person the escalation stops, logged at debug
        level.
      - _Once per person._ Each escalation page is keyed by the trip's key
        and the recipient's index (`<trip key>|escalation|<index>`), so the
        notification store's unique index keeps one page per (trip,
        recipient index), whichever pass or server stores it first. The
        trip's first page keeps the trip's key, so a page stored before the
        escalation existed is escalated too. A stored escalation page that
        reached no sink is logged and not sent again; the timer then runs
        from it.
      - _The escalation page._ It is the trip's page (same kind,
        `extras.type`, urgency, correlation id and fields) delivered to the
        next person. Its title ends "(escalated)", `extras` adds
        `escalatedFrom` (the person whose page went unacknowledged) and
        `escalationAfterSecs`, and its text says whose page went
        unacknowledged and for how long. Like the first page, it quotes no
        dollar amount and carries the approval of the window (item 11).
    - **Nobody to page.** A workspace with a breaker ceiling and nobody
      reachable on its `spend.approve` (or `default`) chain is refused when
      its configuration is resolved, whatever its autonomy mode (the
      fail-closed rules of
      [Workspace Templates](Workspace-Templates.md#how-the-zero-human-keys-are-consumed)):
      its org-chart answers `422` and every dispatch into it `500` (item 2),
      so a breaker that can trip always has someone to page. A `zero-human`
      workspace with no chain is refused even without a ceiling. A server
      with no notification store or notification router pages nobody, and
      the measurement that recorded the trip logs it with the workspace and
      the window.

      _Decided 2026-11-29 by ZK (M7-2 (a)):_ any workspace with a breaker
      ceiling and no reachable `spend.approve` (or `default`) chain is
      refused, whatever its autonomy mode. Reachable means a person who
      holds a role of the chain and is bound to an account, the person the
      page is delivered to.

11. **The trip's approval (M7 part 2).** The trip's escalation item carries
    an approval of the breaker's window, and a `spend.approve` holder raises
    it through M5's override store and inbox card (operator decision of
    2026-11-24, M6-2 (a)). _Approved 2026-11-24 by ZK (M6-2 (a))._ How it is
    built (pending the operator's review, M7 Spec Changes, round I;
    `crates/ah-rest-server/src/workspace_breaker_approval.rs`), reusing
    §"Resuming via CLI, REST, and WebUI" wherever it applies:
    - _The surfaces._ `POST /api/v1/workspaces/{id}/breaker/approve` takes
      `window` (`"daily"` or `"monthly"`), `unit` (`"usd"`), `mode` (`"add"`
      or `"set"`), `amount`, and optional `reason` and `topUps` (amounts in
      microdollars, as M5's request), and answers the approval or M5's
      refusal body. The CLI is `ah workspace approve-breaker <ws>` with
      `--window <window>`, `--approve-budget <delta>`, optional
      `--top-up org=<delta>` and optional `--reason <note>`, in M5's delta
      grammar, presenting the local approver credential on this machine's
      daemon. The trip page names both (item 10).
    - _Which ceiling._ The route first measures the breaker at the time of
      the request, as a dispatch does (item 6: a transition is recorded and
      an unpaged trip paged), so the recorded state is current. The named
      window of the current epoch must have a ceiling and be `tripped`;
      otherwise the approval is `409 breaker_not_tripped` and nothing is
      written. A workspace the organization's catalog does not hold is
      `404`.
    - _The top-up_ is M5's top-up of a tripped ceiling, in USD only (any
      other unit is `422 spend_top_up_invalid`): an addition, or a new
      ceiling (`set`), which must be above the window's spend and above its
      ceiling in force and is recorded as the difference (M5-1 (b): never a
      lowering, never a ceiling the spend still reaches). The raised window
      must clear: M5's hard-threshold rule at 100%,
      `spent < new ceiling in force`, which is the breaker's own trip rule (item 7).
    - _The other window._ Raising one window alone would leave the breaker
      tripped when its other window has a ceiling and its spend has reached
      it. That window is the approval's one other ceiling, at the `org`
      level: the approval is refused with M5's
      `409 spend_ancestor_top_up_required` naming its minimum
      (`topUpGaps`), unless `topUps` (`--top-up org=<delta>`) raises it, by
      an addition of at least the minimum or to a new ceiling per M5-1 (b);
      a top-up of it when it would not stay tripped is
      `422 spend_top_up_not_required`. The hierarchical `[spend]` caps are
      not among the ceilings checked: they are a ceiling of their own
      (item 5), and the approval resumes no session on them except as
      below.
    - _Who approves._ M5's authority check (§"Authority Check and Audit
      Trail"), against the workspace's own organization context, the one its
      policy resolves from and whose chain the trip pages (item 2): a person
      of the organization signed in on one of their `ah-user-ids`, holding
      `spend.approve`, with an `[org.spend]` envelope
      (`403 spend_approval_forbidden` or `spend_envelope_exceeded`, naming
      the next role of the chain). Being paged confers no authority: any
      person who holds `spend.approve` approves, paged or not. A workspace
      with no `[org]` takes M5's solo-operator rule.
    - _The record._ One M5 transaction (`SpendLedgerStore::approve_budget`)
      writes one `spend_budget_overrides` row per raised window, keyed by the
      organization's window instance (scope `org`, the window, the epoch's
      start), which is what raises the breaker (item 4); a raised other
      window gets its own row of the same approval. The base of the raised
      ceiling is the window's configured breaker ceiling, to which the
      transaction adds every approved top-up of the window. The envelope is
      charged the approval's largest row. The concurrent-approval check
      refuses an approval when another top-up of the window was made after
      the latest top-up the route read before it measured the breaker
      (`409 spend_pause_already_approved`): a top-up that left the breaker
      tripped does not block the approval, and one that another approval
      commits at any point after that read, before or after the route's
      measurement, is refused rather than raising the window twice. Because
      the rows are the organization window's, they raise a `[spend]` USD cap
      of the same organization window too, as an approval of that window
      raises the breaker (item 4).
    - _Re-arming._ After the commit the breaker is measured again: the raised
      window is recorded `armed` (item 7), so the next dispatch is admitted,
      the trip escalation stops (it escalates `tripped` rows only), and a
      later spend that reaches the raised ceiling is a new trip of the epoch,
      recorded and paged under a new key (item 10). The response's `state` is
      the recorded state after the approval (`unmeasured` when that
      measurement failed; the next dispatch measures it). The pages still
      open (undelivered) of each raised window's trip are retracted, as M5's
      approval retracts the pause's page.
    - _Sessions paused on the same window._ A session paused by budget on
      the `[spend]` USD cap of a raised organization window instance stands
      on a ceiling the approval raised, and its own approval would now be
      refused as already approved. It is resumed, as M5 round D item 6
      resumes the sessions paused on a raised ceiling, its pause's page
      retracted; its other ceilings are not checked, as round G1 item 3 says
      of such sessions until the G1-5 rule is approved and built. This route
      adds no rule of its own for them: whatever G1-5 settles for the
      sessions an approval resumes through a raised ceiling applies here
      too.
    - _The response_ names the workspace, the window, the override, the
      top-up, the ceiling in force after it, the window's spend, the
      approver, the state after the approval, the other window raised
      (`ancestors`) and the resumed sessions.
    - _Not built: the WebUI card._ M5's card offers top-ups as money (the
      **Approve +$10** and **+$50** buttons and **Custom Top-Up…**), and the
      currency a top-up is shown and typed in is pending (§"Smart Inbox
      Escalation & Notification Routing", the G1-6 currency rule), as is the
      WebUI's approval path on the single-user daemon (M5-6). The trip's card
      in the WebUI is built once both are decided; until then the page names
      the CLI command and the route.

12. **The spend on the org chart (M8).** _Pending the operator's review (M8
    Spec Changes)._ `GET /api/v1/workspaces/{id}/org-chart` reads the spend
    from the ledger through the dispatch gate's own measurement
    (`workspace_breaker::measure`), so the chart, the gate and the recorded
    state (item 7) cannot disagree:
    - _The breaker._ The chart's `circuitBreaker` is the measured breaker:
      `armed` or `tripped`, the ceilings in force (configured plus the
      window's top-ups, item 4) and, per window, `spentUsd`, `remainingUsd`,
      `usedPercent` and `exhausted` from the `org` scope's rollups (item 3).
      A ledger that holds nothing is a zero-spend reading, so a configured
      breaker reads `armed`, not `unobserved`. Reading the chart is a
      measurement: it records a transition of `workspace_breaker_states` and
      pages a recorded trip that has no page, exactly as a dispatch does
      (items 7 and 10). Any team member who may read the chart causes the
      measurement, which records and pages only what the ledger shows. A
      chart read and a dispatch that find the same trip page it once (the
      page's idempotency key, item 10), and a page that cannot be sent is
      logged and never fails the chart. Each read costs one measurement and
      one rollup read per role; the WebUI reads the chart when the view
      opens, when the operator switches workspace and after a "Run Now",
      never on a timer.
    - _Each role._ `roles[].periodSpend` is the role's spend in the current
      period, the calendar month in UTC (the period of its `[org.spend]`
      envelope): the `role` scope's `monthly` rollup, `spentUsd`, with
      `envelopeUsedPercent` (`spent / envelope × 100`) and
      `envelopeRemainingPercent` (`100 − envelopeUsedPercent`, floored at
      zero) when the role has a finite `monthly_usd` envelope. Like the
      breaker's windows (item 3), the `role` scope is the organization's: a
      role's figure counts the spend of every session that runs as that role
      in the organization, in any of its workspaces. A role the ledger has no
      row for spent zero. The envelope here is a yardstick for the role's
      own spend; the authority check of §"Authority Check and Audit Trail"
      weighs approved top-ups against the envelope, not this figure.
    - _A person_ carries no spend: the ledger records the role a session
      runs as, not a person (M8 Outstanding Tasks).
    - _An unreadable ledger._ When the measurement fails (the ledger, or the
      configuration it resolves, cannot be read), the chart is still drawn:
      `liveSources.spendLedger` is `false`, a configured breaker is
      `unobserved` and no role carries `periodSpend`. Nothing is
      zero-filled.
    - _Money in the WebUI._ The ledger's figures are API-equivalent US
      dollars. The REST projection carries them; the WebUI shows the spend
      as percentages of the ceilings and envelopes and the breaker's state,
      not as a spent or remaining dollar amount, because WebUI-PRD
      [WUI-AREQ1](WebUI-PRD.md#wui-areq1) shows money as
      subscription-equivalent dollars and the currency rule (G1-6,
      §"Smart Inbox Escalation & Notification Routing") is pending (M8
      Outstanding Tasks).

---

## Graceful Pause, Smart Inbox Escalation, and Resumption Flow

### `SessionStatus::PausedByBudget`

`SessionStatus` gains a first-class variant `PausedByBudget` (serialized on the wire
as `"paused_by_budget"`):

- Like `AwaitingInput`, a `PausedByBudget` session holds no active LLM request and
  consumes no executor CPU, while preserving its full working tree, AgentHarborFS /
  ZFS / Btrfs snapshot lineage, and conversation history.
- Unlike an unrecoverable `Failed` state, `PausedByBudget` is a **resumable parked
  state** with structured pause metadata (`BudgetPauseState`):
  - `tripped_at_ms`: Unix timestamp (ms) when the cap tripped.
  - `scope`: `"branch"` | `"campaign"` | `"role:<id>"` | `"department:<id>"` | `"org"`.
  - `window`: `"per_branch"` | `"per_campaign"` | `"daily"` | `"weekly"` | `"monthly"`.
  - `unit`: `"usd"` | `"tokens"` | `"subscription_window_percent"`.
  - `limit_value`: configured cap (plus any prior approved top-ups in the window).
  - `spent_value`: observed cumulative spend that tripped the breaker.
  - `suggested_top_up`: default top-up amount (e.g., `+25%` of the cap or `+$50`).

**M5 status (round A).** `SessionStatus::PausedByBudget` is appended last to the
SSZ tag enum and spelled `paused_by_budget`. It is not terminal, its liveness is
`dormant`, and it projects onto `TaskState::Paused`. `BudgetPauseState` is
serialized in camelCase (`trippedAtMs`, `scope`, `window`, `unit`, `limitValue`,
`spentValue`, `suggestedTopUp`). Amounts are the unit's integer, as in the ledger
(microdollars for `usd`, tokens for `tokens`). `suggested_top_up` is the smallest
top-up the approval accepts, the minimum `m` with
`spent * 100 < (limit + m) * hard_limit_percent` that the round D approval
below defines, plus a quarter of the cap, rounded up. Approving it leaves the
window headroom instead of re-tripping on the next turn. A ceiling whose
`hard_limit_percent` is 0 has no suggestion (`suggestedTopUp` is absent): no
top-up lifts it, only a policy change.

The pause is persisted in the session's event log. The recorder writes
`SessionEvent::BudgetCircuitBreakerTripped` from the proxy's breaker signal
(kind 1 on the notification socket), and the event carries the scope, window,
unit, limit, spent, hard threshold, suggested top-up and trip time.
`SessionBudgetCircuitBreakerTrippedEvent::budget_pause()` gives the
`BudgetPauseState`. Two cases raise the signal. In the first, a settled turn takes
a cap to its hard threshold. In the second, the turn gate refuses a turn because
a cap already stands there. A campaign's running sibling is paused through the
second case: it finishes its current turn, and its next turn is refused. A
subscription-window refusal or an unpriced-model refusal raises no signal,
because no budget approval clears it. When the REST server stores the event, it
moves the session to `PausedByBudget`: it writes the row's status and appends a
status event. It does nothing when the session has ended, is already paused, or
when a later `BudgetOverrideApproved` or `SessionResumed` in its timeline already
released the trip. `SessionEvent::BudgetOverrideApproved` (the `override_id`, the
scope, window and unit, the `delta`, the `new_limit`, `approved_by` and `reason`)
is in the contract, and round B emits it. Round A does not stop the agent process
of a paused session.

**M5 status (round B).** The pause is one conditional write of the session's
status, from any status that has not ended. It never overwrites a status
another writer set between the coordinator's read and its write. A trip
decided against a ceiling that an approval raised since (a refused turn
racing the approval) pauses nothing. The coordinator finds an override of
the trip's window at or after the trip, and the Smart Inbox fold ignores a
trip of the same window below the ceiling a `BudgetOverrideApproved` raised.
The recorder writes one `BudgetCircuitBreakerTripped` per ceiling (scope,
window, unit and the limit in force) and window epoch. The agent's refused
retries while it is paused write no further trip events. Round B keeps the
round A behaviour (the process is kept) and wakes it as § "Authority Check
and Audit Trail" describes. Round G1 retires it after a grace period (the
paused-process retirement below).

**M5 status (round E).** The `timestamp` of `BudgetCircuitBreakerTripped`, of
`BudgetOverrideApproved` and of `SpendWarning` is in milliseconds since the
Unix epoch, like that of the other session events (`Status`,
`SessionResumed`). A trip's is its `tripped_at_ms`. An approval's is the time
it was decided, which is also the `created_at_ms` of its
`spend_budget_overrides` rows. A soft warning's is the time the proxy's
signal recorded the crossing. Round A gave the trip and the approval whole
seconds, and M3's recorder gave the warning whole seconds too. The server
sorted a session's history by the raw `timestamp`, so every trip and approval
went before every status and resume. A re-trip after an approval was then
read before the approval's `SessionResumed`, which released it, and the
session was never paused again. The order of a history
is the order of its events' times. Events of the same millisecond keep the
order the store wrote them in, so a trip stored after a resume of the same
millisecond follows it. Events recorded before round E keep their seconds in
the store and in AHR recordings, and nothing rewrites them. The history orders
them by a millisecond time derived from what they carry:

- A seconds-era trip, whose `timestamp` is its `tripped_at_ms / 1000`, is
  ordered at its `tripped_at_ms`.
- A seconds-era approval or soft warning, whose `timestamp` is below
  `10_000_000_000`, has no millisecond time of its own. (The server already
  reads an event time below that bound as seconds.) It is ordered at the time
  of the event stored next after it, when that event falls in its second. For
  an approval that event is normally its own `SessionResumed`. Otherwise it is
  ordered at the last millisecond of its second, because nothing stored after
  it shares that second. The start of the second would not work: it would
  order an approval before a trip of the same second that the approval
  released, and a warning before the events of its second that preceded it.
- "Stored next after it" means in the store the event came from (round E2).
  A session's history merges its `session_events` rows with the events of
  its AHR recording that no row already holds. Each source's times are
  derived on its own first: the rows by their row order, the recording-only
  events by their recording order (a recording event that a row already
  holds is not the next event of anything). Only then are the two
  interleaved by time. The timeline adds the lines of the agent's live
  native log to that history as a third source, its times derived the same
  way. An approval that is the last of the rows is ordered at the last
  millisecond of its second, even when a recording-only event or a live log
  line follows it in the merge. That event can be earlier in the second than
  the trip the approval released.

Every other event is ordered by its `timestamp`, as before. The REST history,
the task-scoped event stream and the timeline use this order. The paginated
history's `before` cursor and `oldest_timestamp` are the millisecond time
the history is ordered by, not the start of a seconds-era event's second,
which would skip the events ordered between the two. A page never ends inside
a run of events of the same time, because the next page's `before` would skip
the rest of the run. It stops short of the run, or takes all of it when the
run fills the page. Such runs are ordinary, since a seconds-era approval
shares its resume's millisecond.

**Paused-process retirement** (approved 2026-11-24 by the operator, relayed
by fm-mgr, with a 90-minute default; implemented in round G1). A
`paused_by_budget` session's agent process is kept idle for a grace period,
`[spend] paused_process_retire_after_secs` (default 5400, 90 minutes), and
then retired the way a parked rate-limit wait is: its process is retired
with its workspace, snapshots and history kept, the session stays
`paused_by_budget` with its pause intact, and an approval resumes it through
the dormant continuation (`--resume`), which launches a fresh process, as the
§ "Authority Check and Audit Trail" wake rule already does for a session with
no live process. `0` retires it at the first pass. An approval inside the
grace period resumes the live process with no restart, and that is the window
in which an approval is cheapest (the Smart Inbox countdown tracks the
prompt-cache TTLs, the longest of them one hour). After it the prefix is cold
anyway, so a restart costs little more, while an idle process would keep
holding an executor slot and memory for a pause that may last days. The
operator approved the rule and its default; the details below are round
G1's (M5 Spec Changes). _Approved 2026-11-29 by ZK (M5-G1-3)._

- _The grace period_ runs from the trip (`BudgetPauseState.tripped_at_ms` of
  the pause the session's timeline holds). It is read from the session's
  effective `[spend]` policy, the layers the dispatch gate resolves
  (§ "Layered Precedence and Monotonic Tightening"): a pinned value is a
  ceiling a less-trusted layer can only lower, an unpinned one is replaced by
  the more local layer's. Only `[spend]` itself takes the key; a department's
  or a role's budget does not.
- _The worker._ The server looks at every `paused_by_budget` session every 30
  seconds. A session whose grace period has run out and whose agent process
  this server runs (`AgentProcessOwnership::DaemonManaged`) has that process
  retired (`TaskController::retire_agent_process`); the status is not
  written. A session with no live process, or whose process this server did
  not launch and cannot retire (`External`, an `ah agent start` in the user's
  terminal), is left as it is. A session is retired once: afterwards it has no
  live process. A server that runs no agent processes retires nothing. The
  worker is the server's `paused-process retirer` dependency task
  (`budget_pause::start_paused_process_retirer`, started with the
  budget-pause coordinator by `server::start_budget_pause_workers`; one pass
  is `budget_pause::retire_paused_processes`). It keeps no timer of its own:
  each pass measures the grace from the trip's recorded time, so a server
  restart neither resets nor loses it.
- _An approval is never undone by a retirement._ A pass and an approval's
  resume of the same session are serialized by a per-session lock
  (`budget_pause::process_retirement_lock`). The resume holds it from reading
  who runs the session's process until it has moved the session out of
  `paused_by_budget`; the pass holds it while it re-reads the session's
  status and retires the process, and retires it only while the session is
  still `paused_by_budget`. So either the process is retired first and the
  approval resumes the session through the dormant continuation, or the
  approval resumes it first into its live process, which the pass keeps.
- _Resume._ The approval's wake rule sees no live process and moves the
  session to `paused`, and the dormant continuation launches a fresh process
  with the conversation restored (step 5 of round B).

### Smart Inbox Escalation & Notification Routing

When a session or campaign enters `PausedByBudget`:

1. **Smart Inbox Item (`InboxItemKind::BudgetApprovalRequired`)**:
   - Inserted into the Smart Inbox with base priority `high` (or `urgent` if the
     session itself was marked `urgent`), and eligible for the **cache-warmth boost**
     ([Inbox-Prioritization.md](Inbox-Prioritization.md)): while the paused
     session's Anthropic/OpenAI prompt cache prefix is still warm (e.g., within the
     5-minute or 1-hour TTL tracked by `ah_llm_cost::CacheClassifier`), approving
     and resuming immediately avoids paying a cold cache re-write on the next turn.
   - The inbox card displays: - Which scope and window tripped (e.g., `Role: implementer — Campaign #42 hit
$25.00 / $25.00 cap`). - Cost breakdown by category (`uncached_input`, `cache_read`, `cache_write`,
     `output`) and top sessions/models that consumed the budget. - Prompt-cache expiry countdown (`Cache warm for 3m 40s — $0.42 saved if
resumed before expiry`). - One-click action buttons: **Approve +$10**, **Approve +$50**, **Custom
     Top-Up…**, and **Cancel Session**.

   **M5 status (round A).** All the sessions paused on one cap are a single item.
   The cap's key is its scope and window, plus the branch for a `per_branch`
   window or the `branch` scope, plus the campaign for a `per_campaign` window or
   the `campaign` scope. A calendar window of a role, a department or the
   organization therefore spans campaigns. The item stands for the earliest paused
   session: its id (`<session>@<millis>`), its wait start and its cache warmth are
   the item's. The item's priority is `urgent` when any of its sessions is urgent,
   and `high` otherwise. The cache boost raises it as for any parked item, and,
   as for any item, never to `urgent`. `InboxItem.budget` carries the earliest
   session's `pause`, the `campaignId`, the `pausedSessions` (earliest first) and
   `cacheExpiresInSecs`: the seconds from `generatedAt` to the cache deadline,
   absent when the cache is not warm or expiring. Only an approval
   (`BudgetOverrideApproved`), a release when no cap blocks
   (`BudgetConstraintExpired`), a resume, or a final status other than `stopped`
   and `interrupted` releases a budget pause. The tool calls of the in-flight
   turn and the recorder's published states do not release it.

   **M5 status (round C).** `InboxBudgetApproval.spend` carries what consumed
   the tripped window, read from `spend_ledger_entries`: the turns that fall
   under the pause's scope (their `session_id`, `campaign_id`, `role` or
   `team_id`, or any turn of the organization) in the window instance (the
   branch for `per_branch`, the campaign for `per_campaign`, otherwise the
   calendar interval from the window's start to the next window's start).
   It holds the window's tokens in the card's four categories (`cacheWrite`
   sums the 5-minute, 1-hour and default-lifetime writes), the priced turns'
   cost in microdollars, the number of unpriced turns, and the top five
   sessions and top five models with their tokens and cost, ranked by the
   tripped unit (cost for `usd`, tokens otherwise). It is absent when the
   window has no turns or the ledger cannot be read, and the item is shown
   without it. The WebUI shows the card on the item's page, which is the
   session's task-details page, and a compact card (the banner line, the
   countdown and the one-click top-ups) beside the item in the bell's list.
   A sibling session's task-details page finds the campaign's item through
   `pausedSessions`.

   **Money on the card (operator decision, 2026-11-25).** Asked which money
   the card shows under the amended
   [WebUI-PRD.md § WUI-AREQ1](WebUI-PRD.md#wui-areq1), the operator chose,
   verbatim: "Subscription-equiv. $". The spend so far and the requested
   top-up are to be shown in subscription-equivalent dollars, with the
   labelled API-rate equivalent and the savings in the card's details.

   This later decision governs the card. The operator's answer M5-5 of
   2026-11-24 (relayed by fm-mgr) said the card shows money "in the
   account's currency" once WUI-AREQ1 allows it; WUI-AREQ1 is now amended,
   and the money form is the one above.

   **The card's currency (operator decision of 2026-11-29, G1-6; pending:
   M5 Spec Changes, round H1).** Asked to confirm that the card's money is
   subscription-equivalent US dollars, the operator answered, verbatim: "I
   think we need to show currencies according to the preference of the
   user (actually according to what's actually being billed preferrably)".
   The card's amounts (the spend so far, the ceiling, the top-ups and the
   saving) are therefore shown in the currency the organization is actually
   billed in, where that is known, and otherwise in the viewing user's
   preferred currency. They are not fixed subscription-equivalent US
   dollars. _Proposed by this campaign, beyond the operator's words, and
   pending with the rest:_ the budget itself is unchanged: the ledger, every
   USD ceiling and every top-up the server records stay in US dollars, and
   the card converts for display only. A top-up typed in the displayed
   currency is converted back to US dollars before it is sent. Unspecified,
   and to be decided before the card is built:
   - where the billed currency comes from: the provider's invoice or
     billing account for an API key, the plan's price for a subscription
     (Credentials-Management.md § Plan cost), and which wins when an
     organization is billed in several;
   - where the user's preferred currency is kept: a user preference beside
     `show_real_cost`, or a locale default;
   - the conversion: the source of the exchange rate, how often it is read,
     whether the card shows the rate and its date, and what the card shows
     when no rate is available (US dollars, labelled).

   WUI-AREQ1 states the money form as subscription-equivalent _dollars_, so
   this rule amends it too. WUI-AREQ1 is owned by the UX campaigns, which
   amended it in `a0a474592ba` (2026-11-25, on their `ux-home` line), and
   the change must be agreed with them before either spec says it as
   approved (M5 Outstanding Tasks).

   As implemented (2026-11-25): the full card's details list the window's
   spend as **Real cost** and **API-equivalent cost**, with the cost popup's
   names and tooltips. The budget's spend and ceilings are API-equivalent
   dollars (`subscription_accounting`, and `InboxBudgetApproval.spend`
   carries no real figure), so the real cost reads "not known: the budget
   counts its spend at API rates" and no saving is shown. The API-equivalent
   cost is the ceiling's spent amount against the ceiling for a USD ceiling
   (`$5.02 of the $5.00 ceiling`), and otherwise the priced turns' cost when
   the item carries the spend, with the unpriced turns counted. The
   subscription-equivalent spend, the top-up in subscription-equivalent
   dollars and the saving wait for the server to price the window's turns
   at plan cost ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost))
   and to convert a top-up into the ceiling's unit. ☐ **Pending (server,
   owner: the Rust/gaps agent):** price the budget window at plan cost (the
   spend so far in subscription-equivalent dollars and the saving against API
   rates) and convert a top-up between the two units; budgets stay measured
   in API-equivalent dollars internally unless a spec says otherwise. The headline stays a
   share of the ceiling, and a token ceiling shows its token figures. The
   breakdown is in tokens, and the top sessions and models are shares of the
   window in the tripped unit. The cache line is time left ("Cache warm for
   3m 40s"). The top-ups the operator authorizes are budget amounts in the
   ceiling's unit. A USD ceiling offers **Approve +$10 &
   Resume** and **Approve +$50 & Resume**. A dollar top-up cannot raise a
   token ceiling, so a token ceiling offers its suggested top-up instead
   (for example **Approve +600k tokens & Resume**). A subscription-window
   ceiling offers none, because no approval clears it. **Custom Top-Up…**
   takes the CLI's `--approve-budget` grammar and a reason. **Cancel
   Session** is the WebUI's confirmed session cancellation.

   An item with several sessions of one campaign is approved through
   `POST /api/v1/tasks/{taskId}/approve-budget`. On
   `spend_approval_ambiguous` the WebUI approves the session's own pause
   instead. Any other item is approved through the session's route. A
   refusal is shown with its meaning. `spend_approval_forbidden` without a
   next approver (a solo workspace) shows the
   `ah session resume <id> --approve-budget <delta>` command for the
   operator's terminal. A refusal that names a next approver names its role
   and people. A `spend_top_up_invalid` refusal shows the server's `detail`:
   for a USD top-up it quotes the window's spend at API rates, so it is shown
   labelled ("API-equivalent dollars: $10.04 spent leaves …"); a token
   ceiling's detail is in tokens. `spend_pause_already_approved` and `not_paused_by_budget`
   re-read the inbox.

   **M5 status (round D).** An approval from the card carries per-level
   amounts. When the server refuses it with `spend_ancestor_top_up_required`,
   the card shows one field per level and unit of `topUpGaps`, labelled with
   the level and its minimum (`Organization (at least +$0.05)`) and starting
   at that minimum (a USD minimum rounded up to the cent), and an **Approve
   with these top-ups & Resume** button. It sends the refused approval again
   with `topUps`, one per field. An amount that does not parse, is in another
   unit or is an addition below its level's minimum is refused on the card,
   and nothing is sent. The minimum is a top-up the operator
   authorizes, like the tripped ceiling's suggested top-up, not a spend
   figure. `spend_top_up_not_required` says that a level was topped up that
   needs none. The command the card shows for a solo operator adds the
   `--top-up` flags of the request. After an approval the card names each
   raised ancestor too.

   **M5 status (round D2).** A field takes the Custom Top-Up grammar: an
   addition, held to the level's minimum on the card, or a new USD ceiling
   (`$30`), sent as `{ "mode": "set" }` and checked by the server, because
   the card shows no ceiling in force or spend to check it against
   (above). The fields include `This session` (the `branch` level) and
   the tripped level when its other windows would re-trip, and the refusal's
   line says other budgets of the session are at their limit, not higher
   ones. The command shown to a solo operator writes a new ceiling without
   the `+`.

   **The approval's confirmation on the card (M5-6).** _Pending the
   operator's review (M5 Spec Changes, round N, M5-6)._ The card approves
   as the signed-in person on both deployments, and each approval is
   confirmed (§ "Authority Check and Audit Trail", "The approver in the
   WebUI"):
   - On the single-user daemon the card sends the approval and, while the
     server waits for the operating system's prompt, shows "Confirm on this
     computer to approve" beside the action it started. The prompt appears
     on the daemon's host.
   - On a hosted server the card first asks the server for a
     `budget_approval` challenge bound to the request it is about to send,
     has the browser make the passkey assertion
     (`navigator.credentials.get`), sends the assertion, then sends the
     approval. A person with no registered passkey is told to register one
     (APR-AREQ6's person-passkey registration), and nothing is sent.
   - `spend_approval_unconfirmed` is shown with its reason. When the person
     declined, the card says the approval was not made and changes nothing
     else. When the host cannot confirm the person, the card shows the
     `ah session resume <id> --approve-budget <delta>` command (with the
     request's `--top-up` flags) for the operator's terminal, as it does for
     `spend_approval_forbidden` without a next approver.
   - A preview the card reads before the approver decides (the G1-5 rule)
     asks for no confirmation.

2. **Escalation Chain Routing (`[org.escalation]."spend.approve"`)**:
   - `NotificationRouter` resolves `[org.escalation]."spend.approve"` through
     `ah_org_context::OrgContext::escalation_people(RequestCategory::SpendApprove)`.
   - Filters candidates to people whose `[org.spend]` monthly envelope has sufficient
     remaining authority for the suggested top-up.
   - Delivers an actionable notification to the primary approver's preferred channel
     (WebUI, TUI, Slack/Telegram via AMPA, or CLI notification channel).

   **M5 status (round A).** The REST server resolves the organization context
   the same way for every session-scoped decision: the org and team database
   layers, merged with the `[org]` sections of the session's workspace.
   "Remaining" authority is the envelope minus the USD top-ups the person
   approved since the start of the calendar month (UTC), summed from
   `spend_budget_overrides.approved_by_person_id`. An `"unlimited"` envelope
   always covers. An amount covers a USD top-up no larger than what is left of
   it. A token or subscription-window top-up has no USD figure. The envelope
   check already defers a spend of unspecified amount to a human: a fixed-amount
   envelope authorizes only a specified amount up to its cap
   ([Organizational-Context.md](Organizational-Context.md) § "Escalation and
   spend-envelope consumption",
   implemented by `MonthlyUsd::covers(None)`). So only an unlimited envelope is
   known to cover such a top-up. The primary approver is the first person, in
   chain order, who covers the top-up and is bound to an account
   (`ah_user_ids`). The page goes to that account (`NotificationRecipient::User`)
   through the server's `NotificationRouter`. Its kind is `QuotaExceeded`, with
   `extras.type = "budget_approval_required"`, the session, the campaign, the
   person and the pause. Its urgency is `high`, or `critical` for an urgent
   session. Its correlation id is the cap's key. Its idempotency key adds the
   calendar window the trip fell in and the cap it tripped at, so every
   sibling's trip of one pause pages once, and a later window or a re-trip after
   an approval pages again. Three cases page nobody, and each is logged: a solo
   workspace (no `[org]`), whose operator holds every grant and is prompted by the
   inbox item; a chain in which nobody covers the top-up; and a server with no
   notification store. The approve-budget surfaces of round B decide; the page
   expects no response. Round B: the page goes out once per pause, whoever it
   went to. The coordinator looks the episode's idempotency key up across
   every recipient, so a second sibling's trip does not page the next person
   in the chain when the first approver's envelope filled in between. An
   approval retracts the open page.

### Resuming via CLI, REST, and WebUI

#### CLI: `ah session resume <id> --approve-budget <delta>`

```bash
# Increase the tripped budget ceiling by $50.00 USD and resume the session:
ah session resume 01J9XYZ... --approve-budget +$50

# Increase a token budget ceiling by 2,000,000 tokens and resume:
ah session resume 01J9XYZ... --approve-budget +2M-tokens

# Set an explicit new ceiling of $150.00 and include an audit note:
ah session resume 01J9XYZ... --approve-budget $150 --reason "Extra verification round on Windows VM"

# Raise the tripped ceiling by $50.00, and the campaign and organization
# ceilings that would otherwise trip again by $50.00 and $20.00:
ah session resume 01J9XYZ... --approve-budget +$50 --top-up campaign=+$50 --top-up org=+$20

# The organization's daily ceiling tripped, and its monthly ceiling and the
# session's own ceiling would trip again: raise the day by $30.00, the month
# by $30.00, and set the session's ceiling to $25.00:
ah session resume 01J9XYZ... --approve-budget +$30 --top-up org=+$30 --top-up branch=$25
```

Grammar for `<delta>`:

- `+$<amount>` or `+<amount>usd` (e.g., `+$50`, `+$12.50`, `+50usd`): additive USD
  top-up on the tripped ceiling.
- `$<amount>` or `<amount>usd`: absolute new USD ceiling (must be strictly greater
  than current `spent`).
- `+<count>t`, `+<count>k-tokens`, `+<count>M-tokens`: additive token top-up.

Grammar for `--top-up <level>=<delta>` (repeatable, only with
`--approve-budget`):

- `<level>` is `branch`, `campaign`, `role`, `department` or `org`, the
  levels of the hierarchy as the tripped ceiling's scope names them. The
  levels, broadest first, are the organization, the department, the role,
  the campaign and the branch (the session). A level names every ceiling of
  the session at that level, in every window: `org` is the organization's
  daily, weekly and monthly ceilings alike, and `department` is the
  department's calendar, `per_campaign` and `per_branch` ceilings. The
  organization's own `per_branch` default is held by the session, so it is
  the `branch` level. The tripped
  ceiling is never one of them, because `--approve-budget` raises it; a
  `--top-up` of the tripped level raises that level's other windows.
- `<delta>` is in the `<delta>` grammar above: an addition (`+$50`,
  `+50usd`, `+2M-tokens`) or an absolute new USD ceiling (`$150`,
  `150usd`). The grammar has no absolute token ceiling, so `org=2M-tokens`
  is refused as `--approve-budget 2M-tokens` is. Its unit is the unit of
  the level's ceilings it raises.
- A level is given at most once per unit. One amount raises every ceiling
  of the level in that unit that would re-trip, each by that amount
  (`--top-up org=+$30` raises the organization's week and month by $30.00
  each when both would re-trip), and must cover the largest of their gaps.
- An absolute value is the new ceiling of **each** ceiling of its level in
  the unit that would re-trip (operator decision of 2026-11-24, M5-1 (b)):
  `--top-up org=$150` makes $150.00 the organization's week ceiling and its
  month ceiling when both would re-trip. Each is recorded as its own
  difference from its ceiling in force, so the two windows may be raised by
  different amounts. It is refused (`422 spend_top_up_invalid`, naming the
  window and the reason; nothing is written) when it would lower any of
  those ceilings or leave any of them as it is (it is not above that
  window's ceiling in force), or would leave any of those windows
  re-tripping (it is not above that window's spend, or that window's spend
  would still stand at its hard threshold). A ceiling of the level that
  would not re-trip is left as it is.

**No ceiling is ever topped up automatically.** An approval raises the
tripped ceiling by `<delta>`. When that would leave any other ceiling of
the session immediately re-tripping, the CLI, the REST API and the WebUI
refuse the approval unless each such ceiling's level has an explicit
top-up. The same holds for the own ceilings of every sibling session the
approval resumes (the other sessions paused on the same ceiling; operator
decision of 2026-11-24, M5-2 (a)): the refusal names each such sibling and
its gap. An approval never resumes a session that would be paused again at
once. A ceiling is immediately re-tripping when, after the approval, the
spend of its window still fails the enforcer's hard-threshold rule, the
same rule the transaction's verification uses:
`spent * 100 < ceiling * hard_limit_percent` does not hold, where `ceiling`
is the ceiling in force (the policy's cap plus the window's approved
top-ups) and the window is the one the resumed session's next turn falls in.
The other ceilings are every policy cap that a turn of the session is
weighed against, at any level, in each unit it caps, except the tripped
ceiling: an ancestor level's (campaign, role, department, org), a narrower
level's (the session's own ceiling when its campaign tripped), and another
window or unit of the tripped level (the organization's monthly ceiling
when its daily one tripped). The refusal
(`409 spend_ancestor_top_up_required`, § "Authority Check and Audit Trail")
names each such level once per unit with its minimum: the smallest amount
in the level's unit that passes the rule for every re-tripping ceiling of
that level in that unit, which is the largest of their gaps, for example
"campaign needs at least +$12.00". A top-up given for a level that would
not re-trip, or for one that does not exist (no ceiling of the session at
that level in that unit other than the tripped one), is refused too
(`422 spend_top_up_not_required`). A refused approval writes nothing.

**M5 status (round B).** The CLI parses the delta into the REST body
`{ "unit": "usd" | "tokens", "mode": "add" | "set", "amount", "reason"? }`
(`ApproveBudgetRequest::from_delta`), with amounts in the ledger's integers.
Dollar amounts take at most six decimals and are read as exact decimals;
`k` and `M` counts may carry decimals that resolve to whole tokens; `usd` is
case-insensitive. A zero amount, an absolute token ceiling, or anything else
is refused before a request is sent. The top-up must be in the tripped
ceiling's unit. An absolute ceiling must be above both the spend and the
ceiling in force, and is recorded as the difference. Without
`--approve-budget`, `ah session resume <id>` on a `paused_by_budget` session
refuses and names the flag, and the server refuses the plain resume the same
way (`409 session_paused_by_budget`). Round B left ancestor ceilings
unsettled; round D (operator decision of 2026-11-17) replaced the automatic
top-up the grammar once sketched with the explicit per-level top-ups above.
Round B and round D did not check a ceiling that is not an ancestor of the
tripped one (a narrower level, or another window of the tripped level);
round D2 (the operator's answers of 2026-11-18) checks it like an
ancestor's.

**M5 status (round D).** `--top-up <level>=<delta>` is parsed by
`BudgetAncestorTopUp::from_flags` into the request's `topUps`
(`[{ "level", "unit", "amount" }]`), refusing an unknown level, a delta
outside the grammar or an absolute one, and a level given twice in a unit
before a request is sent. When the refusal names the gaps, the CLI shows the
server's detail, which lists each level's minimum and the `--top-up` flags
that pass it (a USD minimum rounded up to the cent). A level with several
ceilings in the unit (for example the organization's daily and monthly USD
caps) takes one amount, at least the largest of their minimums, and each of
its ceilings that would re-trip is raised by it with its own audit row.

**M5 status (round D2).** The operator's answers of 2026-11-18 (relayed by
fm-mgr) to round D's three questions are implemented as the grammar and the
rule above state. `branch` is a level, so the session's own ceiling takes a
top-up when its campaign (or any broader level) tripped, and a level is
named by its scope's kind whichever of its windows tripped: `--top-up org`
raises the organization's other windows when its daily ceiling tripped.
`BudgetAncestorTopUp::from_flag` reads `<delta>` with
`ApproveBudgetRequest::from_delta`, so an absolute USD value parses (the
request's top-up carries `"mode": "set"`) and an absolute token value is
refused before a request is sent. The flag's refusal lists the five
levels. The type, the `spend_ancestor_top_up_required` code and the
response's `ancestors` field keep their round D names.

#### Authority Check and Audit Trail

_Approved 2026-12-26 by operator (q-20261226T070351-1acd31) (§ "One ledger, upfront refusal, and no budget" item 3):_ raising
a top-level organization or fleet dollar budget needs a human owner acting
first-hand. _Follows from Shared Principle 21 (adopted 2026-12-26 by operator, q-20261226T070351-1acd31); approval: pending (M15 Spec Changes, 2026-12-26) (§ "Layered Precedence and Monotonic
Tightening" item 2, "Caps only narrow below the organization"):_ a grant and
an envelope suffice for every approval below a top-level dollar budget;
raising an organization-wide or System (fleet) USD cap, by an override or by
`PUT /api/v1/spend/policies`, needs a human principal holding the owner role,
acting first-hand. A workspace breaker's window, a department's, a role's, a
campaign's, a branch's or a task's, even where its refusal reports
`scope: "org"`, is not a top-level dollar budget.

Every budget approval — whether from `ah session resume --approve-budget`, the
Smart Inbox WebUI, or `POST /api/v1/sessions/{id}/approve-budget` — writes its
ledger part (steps 1 and 2, and the ceiling check of step 3) in a single
database transaction. The resume of step 3 follows the commit. An approval
whose commit is not followed by its resume, because the server stopped in
between, is completed by the next start of the server: no cap blocks the
session any more, so § "Release when no cap blocks" releases it.

1. **Authenticate principal and resolve `OrgContext`**:
   - In solo-developer mode (no `[org]` configuration), the local operator holds
     implicit `WorkspaceRole::Owner` with unlimited `spend.approve` authority.
   - When `[org]` configuration is active, verify that the authenticated principal
     holds the `spend.approve` grant for every level the approval raises (the
     tripped one and each explicitly topped-up ancestor) and that their cumulative
     approvals in the current calendar month plus this approval's charge do not
     exceed their `[org.spend]` `monthly_usd` envelope. An approval's charge is
     the largest single top-up among all the levels it raises, the tripped one
     included, not their sum. If the principal lacks authority or
     exceeds their envelope, reject with `403 Forbidden` (`spend_approval_forbidden`
     or `spend_envelope_exceeded`) and name the next role in `[org.escalation]`.
   - When raising the tripped ceiling alone would leave any other ceiling
     of the session, or any own ceiling of a sibling session the approval
     resumes, immediately re-tripping (an ancestor's, a narrower level's,
     or another window of the tripped level; see the CLI section above,
     under `ah session resume <id> --approve-budget <delta>`), reject
     with `409 Conflict` (`spend_ancestor_top_up_required`)
     unless the approval tops up each such level explicitly by at least its
     minimum; the refusal lists `{ level, unit, minimum }` once for each
     level and unit, with the largest gap among the level's re-tripping
     ceilings. A top-up of a level that would not re-trip, or that does not
     exist, is rejected with `422` (`spend_top_up_not_required`).
2. **Persist `spend_budget_overrides` audit rows**:
   - One row per raised ceiling: the tripped ceiling's and each topped-up
     ceiling's (one per re-tripping window of a topped-up level), all written
     in the one transaction. An absolute top-up's row records its difference
     from the ceiling in force. If any check refuses, no row is written.
   - Records `override_id`, `org_id`, `team_id`, `scope_kind`, `scope_id`, `window`,
     `unit`, `delta_microdollars` / `delta_tokens`, `new_ceiling`, `approved_by_user_id`,
     `approved_by_person_id`, `reason`, and `created_at_ms`.
3. **Clear `PausedByBudget` and resume**:
   - Recomputes the effective ceiling (`base_policy_ceiling + sum(active_overrides)`).
   - Verifies `spent < new_effective_ceiling`.
   - Transitions the session (and any sibling campaign sessions paused on the same
     scope) from `PausedByBudget` to `Running`, emits
     `SessionEvent::BudgetOverrideApproved` and `SessionEvent::SessionResumed`, and
     wakes the waiting agent / loop driver.

**M5 status (round B).** `POST /api/v1/sessions/{id}/approve-budget` approves
the ceiling the session is paused on, which is the pause in its timeline
(`BudgetCircuitBreakerTripped`). `POST /api/v1/tasks/{taskId}/approve-budget`
approves the one ceiling the task's paused sessions stand on, and refuses
with `409 spend_approval_ambiguous` when they stand on more than one. A
session that is not paused is `409 not_paused_by_budget`. A refusal has its
own body, `{ "error": <code>, "detail", "nextApprover"?: { "role", "people" } }`.

1. _Principal._ The approver is the authenticated account: a signed token's
   subject, the hosted principal, or the user a per-user API key maps to.
   The cooperative `X-User-Id` header and SDK tokens authenticate nobody
   here. In a solo workspace (no `[org]`) on the single-user daemon, the
   operator is a caller that authenticated with an API key or a signed
   token, or an unauthenticated caller of the default tenant that presents
   the local approver credential (`X-AH-Proposal-Approver`, the credential
   of [Department-SaaS-Connectors.md](Department-SaaS-Connectors.md)
   § "Approval Proposals"). On a hosted server with no `[org]`, only a
   member whose live organization role is owner or operator approves: no
   other member holds `spend.approve` there, as a role-less principal holds
   no grant in the grantee resolver. The requesting agent reaches the same API
   unauthenticated and cannot read that credential, so it cannot approve
   its own budget. `ah session resume --approve-budget` presents the
   credential when it targets this machine's daemon, as
   `ah proposals approve` does. With `[org]`, the account must be a person of the
   organization (`ah-user-ids`) who holds `spend.approve` and has an
   `[org.spend]` envelope (`403 spend_approval_forbidden` otherwise). A fixed
   envelope covers a USD top-up only. A token top-up has no USD amount, so
   only an unlimited envelope covers it (`MonthlyUsd::covers(None)`), and
   any other envelope answers `403 spend_envelope_exceeded`. The next role
   named is the one after the caller's level in the `spend.approve` chain,
   or the chain's first role for a caller outside it.
2. _The transaction._ The ledger part of the approval is one database
   transaction (`SpendLedgerStore::approve_budget`). It writes the
   `spend_budget_overrides` row first, then checks three things. First, no
   other top-up of the same window was approved since the trip
   (`409 spend_pause_already_approved`), so two approvers racing each other
   do not raise the ceiling twice. Second, the approver's USD approvals
   since the start of the calendar month (UTC), this one included, are
   within the envelope (`403 spend_envelope_exceeded`). Third, the window's
   committed spend is below the raised ceiling's hard threshold,
   `spent * 100 < new_ceiling * hard_limit_percent`
   (`422 spend_top_up_invalid`). That is the trip rule of
   `ah_llm_cost::SpendEnforcer`, which is `spent < new_effective_ceiling` at
   the default `hard_limit_percent` of 100. A failed check rolls the row
   back. On success the window's `breaker_tripped_at_ms` is cleared, so a
   later turn that reaches the raised ceiling arms the breaker and signals
   again. Approvals of one organization are serialized: by a
   transaction-scoped advisory lock on PostgreSQL, and by the insert being
   the first statement on SQLite. The table has no `new_ceiling` column.
   The new ceiling is derived and carried in
   `BudgetOverrideApproved.new_limit` and the response. Round B derived it
   as the trip's limit plus the delta. Round C recomputes it inside the
   transaction, after the row is written, as step 3 of the specification
   above says (`base_policy_ceiling + sum(active_overrides)`): the policy's
   cap of the window as the layers resolve it at the approval, plus every
   approved top-up of the window, this one included. Its hard threshold is
   the policy's too. A policy edited since the trip is honoured, so the
   ceiling an approval checks and reports is the one the gates weigh. When
   the policy no longer caps the window in the tripped unit, there is
   nothing to approve: the session is released automatically
   (§ "Release when no cap blocks"). _Pending the operator's review (M5
   Spec Changes, the approval of a window no current cap caps): on the
   task's `campaign` `per_campaign` window, which the policy does not cap,
   the cap is the task's own ceiling, as the turn gate weighs it
   (§ "Boundary 1", item 1); an approval of a window no current cap caps
   is answered `409 not_paused_by_budget`, or, when another of the
   session's caps still blocks it, `409 session_paused_by_budget` naming
   that cap._ An absolute (`set`) ceiling is measured against the ceiling
   in force at the approval (the policy's cap plus the window's approved
   top-ups), not the trip's.
3. _The effective ceiling._ No ceiling is stored as a number. Every
   `SpendGate`, which is the proxies' turn gate, the dispatch gate and the
   Manager's turn gate, adds the approved top-ups of each limit's window
   (`spend_budget_overrides`, keyed like the rollup row) to the policy's cap
   before it decides (`SpendGate::effective_limits`).
   `GET /api/v1/tasks/{taskId}/budget` reports the raised ceilings too. A top-up
   applies to one window instance. A top-up of today's `daily` window is
   not one of tomorrow's.
4. _Resume._ The session transitions follow the commit. They are not in
   the ledger transaction, because the session row belongs to the session
   store. Every session of the organization paused on the same ceiling (the
   same `pause_key` as the Smart Inbox item) leaves `paused_by_budget` in one
   conditional write. It then gets `BudgetOverrideApproved`, which releases
   its inbox item, and `SessionResumed` (deliverer `human`). The open page
   of the pause is retracted. A session that is no longer paused when its
   turn comes (it was stopped meanwhile) is left as it is and reported.
5. _Wake._ A session whose agent process is live goes `running`, and its
   agent is handed a system continuation through the same delivery route a
   follow-up prompt takes. A session with no live process, for example after
   a daemon restart while it was paused, goes `paused` and is resumed
   through the dormant continuation, as a parked rate-limit wait is. It is
   `running` once that process starts, and that path records its own
   `SessionResumed`. A server that runs no agent processes sets `running`
   and wakes nothing, because the session's next turn is admitted. The
   response lists each resumed session with its status and whether it was
   woken.

**M5 status (round D).** Explicit ancestor top-ups (operator decision of
2026-11-17, relayed by fm-mgr) extend the approval as follows.

1. _The request._ `ApproveBudgetRequest.topUps` is a list of
   `{ "level", "unit", "amount" }`, where `level` is `campaign`, `role`,
   `department` or `org` and `unit` is `usd` or `tokens`, with an addition
   in the unit's ledger integer, on both
   `POST /api/v1/sessions/{id}/approve-budget` and
   `POST /api/v1/tasks/{taskId}/approve-budget`. It is optional, at most one
   per level and unit, and each amount is positive and at most
   `9223372036854775807`, the ledger's signed 64-bit integer
   (`422 spend_top_up_invalid` otherwise). Round D refused a level not above
   the tripped one here, as `422 spend_top_up_not_required`; round D2
   removed that refusal (see the round D2 paragraph below).
2. _The ancestor ceilings._ For the session the pause stands for, the server
   resolves every policy cap a turn of the session is weighed against (the
   organization's, the campaign's, the department's and its role's calendar
   and campaign caps, and the `per_branch` caps keyed by the session), keeps
   those of a level above the tripped one, and keys each capped unit to the
   window instance of now, which the resumed session's next turn falls in.
3. _The transaction_ (`SpendLedgerStore::approve_budget`) runs its checks
   in this order: no other approval of the window since the trip, the
   tripped ceiling's hard-threshold verification, the two ancestor checks
   below, then the envelope. The verification now comes before the envelope
   (round B checked the envelope second), because the envelope's charge
   depends on the ancestor rows the ancestor checks decide; an approval that
   fails both is therefore `422 spend_top_up_invalid`, not
   `403 spend_envelope_exceeded`. Every
   explicit top-up must name a level and unit with a ceiling that would
   re-trip (`422 spend_top_up_not_required` otherwise, its detail saying
   whether the level has no such ceiling or none would re-trip). Every
   ancestor ceiling that would re-trip, by the ceiling in force (the policy's
   cap plus the window's approved top-ups), must have its level's top-up of
   at least the level's minimum (`409 spend_ancestor_top_up_required`
   otherwise). The minimum of one ceiling is the smallest `m` with
   `spent * 100 < (ceiling + m) * hard_limit_percent`. A level's minimum is
   the largest over its ceilings in the unit. A ceiling whose
   `hard_limit_percent` is 0 has no minimum, and the approval is
   `422 spend_top_up_invalid`. The refusal body adds
   `topUpGaps: [{ "level", "unit", "minimum" }]`, listing every level that
   would re-trip, in the order the policy resolves its caps, and its detail
   names each one (`campaign needs at least +$12.00`, a USD minimum rounded
   up to the cent) and the `--top-up` flags that pass. Each re-tripping
   ancestor ceiling then gets its own `spend_budget_overrides` row with its
   level's amount, and its window's breaker is disarmed like the tripped
   one's. Every row of one approval carries the tripped row's `override_id`
   in a new nullable column, `approval_id` (migration
   `20261120000500_spend_budget_override_approvals`). Round D2 extends
   items 2 and 3 from the ancestor ceilings to every other ceiling of the
   session (the round D2 paragraph below).
4. _The envelope._ What a person used of their envelope this month is summed
   per approval: the largest USD top-up of the rows sharing an `approval_id`
   (a row without one is its own approval). The routing's "remaining"
   authority (§ "Smart Inbox Escalation & Notification Routing" item 2)
   reads the same sum. A token top-up of any raised level needs an unlimited
   envelope, as a token top-up of the tripped ceiling does.
5. _Authority._ The `spend.approve` grant is not scoped by level or project
   today: the approver holds it or not, and the solo operator holds it
   unlimited. Holding it therefore covers every level the approval raises,
   and the one check covers them all. A grant scoped by level would be
   checked once per raised level.
6. _Resume._ A raised ancestor's window has a top-up made after any trip of
   that ceiling, so an approval of a session paused on it would be refused as
   `spend_pause_already_approved`. The approval therefore also resumes every
   session of the organization paused on a raised ancestor ceiling (its
   `pause_key`), each with a `BudgetOverrideApproved` of the ceiling it was
   paused on, and retracts those pauses' pages. The response adds
   `ancestors`, a list of `{ "overrideId", "level", "scope", "window" }`
   objects that also carry `unit`, `delta`, `newLimit` and `spent`.

**M5 status (round D2).** The operator's answers of 2026-11-18 (relayed by
fm-mgr) extend round D as follows.

1. _Every other ceiling._ The ceilings the transaction checks are every
   policy cap a turn of the session is weighed against, at any level (the
   organization's, the department's, the role's and the campaign's calendar
   and campaign caps, and the `per_branch` caps keyed by the session), in
   the window instance of now, except the tripped ceiling (its window and
   unit). That adds a narrower level's ceilings and the tripped level's
   other windows and units to round D's ancestors. `topUps[].level` takes
   `branch` too. A level not above the tripped one is no longer refused
   before the transaction: whether any level needs a top-up is decided in
   the transaction, by round D's rules, against these ceilings. A top-up of
   the tripped level and unit whose only ceiling is the tripped one is
   `422 spend_top_up_not_required`, its detail saying that the approval's
   own amount raises the tripped ceiling.
2. _One amount per level._ A level with several re-tripping ceilings in one
   unit is one `topUpGaps` entry, whose minimum is the largest of their
   minimums, and its one amount raises each of them, each with its own
   `spend_budget_overrides` row of the approval. An amount below that
   minimum is refused naming it. The envelope is still charged the
   approval's largest single row, an absolute top-up counting as its
   recorded difference.
3. _Absolute top-ups._ `topUps[]` takes an optional
   `"mode": "add" | "set"`, `add` when absent (round D's requests are
   unchanged). A `set` amount is a new USD ceiling (`set` in `tokens` is
   `422 spend_top_up_invalid`, as the grammar has no absolute token
   ceiling). The server resolves it before the transaction, as it resolves
   the tripped ceiling's `set`: among the level's ceilings in the unit, the
   one that would re-trip (spend and ceiling in force read from the ledger
   now) is the one it sets. It must be above that window's spend and above
   its ceiling in force, and becomes the difference from the ceiling in
   force (`422 spend_top_up_invalid` otherwise). When none of the level's
   ceilings would re-trip it is `422 spend_top_up_not_required`; when
   several would, it is `422 spend_top_up_invalid`, because one new ceiling
   cannot be each of theirs while one amount raises them all. The resolved
   difference then meets the transaction's minimum check like any
   addition. _Superseded by round G1 (below): an absolute value is the new
   ceiling of each re-tripping window of its level, decided in the
   transaction._
4. _The tripped amount's range._ The tripped ceiling's own `amount` beyond
   `9223372036854775807` is `422 spend_top_up_invalid`, as a `topUps`
   amount is (round D left it a `500` from the ledger's insert).
5. _Who is checked._ The other ceilings are those of the session the pause
   stands for. An approval through
   `POST /api/v1/tasks/{taskId}/approve-budget` also resumes the campaign's
   other sessions paused on the same ceiling, and their own narrower
   ceilings (each sibling's `per_branch`) are not checked. _Superseded by
   round G1 (below): every resumed sibling's own ceilings are checked._

**M5 status (round G1).** The operator's answers of 2026-11-24 (relayed by
fm-mgr) change round D2's items 3 and 5 as follows. What round G1 built
beyond the answers (items 1 and 2's details) is approved. _Approved
2026-11-29 by ZK (M5-G1-1, M5-G1-2)._

1. _An absolute top-up sets each re-tripping window_ (M5-1 (b)). A `set`
   amount in `topUps[]` is passed to the ledger transaction as it is
   (`BudgetTopUpAmount::Set`), not resolved before it. Inside the
   transaction, for each ceiling of the level in the unit that would
   re-trip, by the ceiling in force and the spend read under the
   organization's serialization: the amount must be above the window's
   ceiling in force (else it would lower the ceiling or leave it as it is),
   above the window's spend, and leave the spend below its hard threshold
   (`spent * 100 < amount * hard_limit_percent`). The first window that
   fails, in the order the policy resolves its caps, refuses the approval
   with `422 spend_top_up_invalid`, whose detail names the level, the
   window (`org weekly`) and the reason; nothing is written. Otherwise each
   such window gets its own `spend_budget_overrides` row whose delta is
   its own difference from its ceiling in force, and the response's
   `ancestors` lists each with its `delta` and `newLimit` (the amount). A
   level none of whose ceilings would re-trip is still
   `422 spend_top_up_not_required`. The minimum check of round D's item 3
   applies to additions only: an absolute top-up was checked per window.
   The envelope is charged the approval's largest single row, so an
   absolute top-up of two windows charges the larger of its two
   differences.
2. _Every resumed sibling's ceilings_ (M5-2 (a)). The siblings are the
   other sessions of the organization paused on the same ceiling (the same
   `pause_key`), which item 4 of round B resumes on both routes: the task
   route, and the session route of any one of them. For each sibling the
   server resolves its other ceilings as for the session the pause stands
   for (round D2 item 1, with the sibling's own role, campaign, department
   and branch) and adds those that are not already among the session's (a
   ceiling is one window and unit) to the ceilings the transaction checks.
   A sibling's own ceiling therefore takes the same rules: when it would
   re-trip it needs its level's explicit top-up (`--top-up branch=+$0.05`
   raises the `per_branch` ceiling of every resumed session that would
   re-trip, each by that amount, or, absolute, to that amount), and a top-up
   of a level that would not re-trip anywhere is
   `422 spend_top_up_not_required`. The `409 spend_ancestor_top_up_required`
   refusal keeps one `topUpGaps` entry per level and unit, with the largest
   gap over every checked session, and its detail names each sibling whose
   own ceiling would re-trip with its gap ("session `<id>`'s own branch
   ceiling needs at least +$0.05"). The wire body is unchanged.
3. _Not checked._ A session that an approval resumes because it was paused
   on another ceiling the approval raised (round D item 6) is not a sibling
   of the pause, and its other ceilings are not checked. This is today's
   behaviour, and it stays until the rule below is approved and built.

**Sessions resumed through another raised ceiling (operator decision of
2026-11-29, G1-5; pending: M5 Spec Changes, round H1).** The operator
answered, verbatim: "Maybe visualize these in some appropriate way, but I
prefer if we don't put a hard blockchage here. We can offer the user to make
a choice to proceed perhaps". The rule:

1. _No hard refusal._ An approval is never refused because a session it
   would resume through another raised ceiling (round D item 6) would trip
   again. Unlike a sibling's (round G1 item 2), such a session's own
   ceilings get no `409` and need no top-up.
2. _Shown before it is decided._ The approval flow shows which of those
   sessions would trip again on resuming: each session, the ceiling it was
   paused on, and its own ceiling that would re-trip with its gap,
   resolved as round G1 item 2 resolves a sibling's ceilings.
3. _The approver chooses._ The approver resumes them or leaves them
   paused. Left paused, they stay `paused_by_budget` on their own ceilings,
   their pages are not retracted, and a later approval of their own resumes
   them.

The proposed wire shape (pending, not built):

- `ApproveBudgetRequest.preview: bool` (default `false`). A preview runs the
  transaction's checks and writes nothing. It answers `200` with the
  response the approval would give, plus `wouldTripAgain`, or with the refusal
  the approval would get. The WebUI card reads it before the approver
  confirms, and the CLI's proposed `--preview` flag prints it.
- `ApproveBudgetResponse.wouldTripAgain`: a list of
  `{ "sessionId", "pauseKey", "level", "scope", "window", "unit", "gap" }`,
  one per session resumed through another raised ceiling whose own ceiling
  would re-trip. It is present on a preview and on a real approval alike;
  an approval that resumed them reports what it resumed.
- `ApproveBudgetRequest.resumeTrippingAgain: bool` (default `true`, today's
  behaviour). With `false`, the sessions listed in `wouldTripAgain` are not
  resumed and keep their pause and page, and the response's list of
  resumed sessions omits them. The raised ceilings are raised either way. The CLI flag is
  `--leave-tripping-again-paused`.

None of this is a `409`: the approval's own checks are unchanged.

**The approver in the WebUI (operator decision of 2026-11-24, M5-6).**
_Pending the operator's review (M5 Spec Changes, round N, M5-6)._ The
WebUI approves with per-user approval rights, and each approval is
confirmed per request, as
[APR-AREQ6](Interactive-Login-Requests.md#apr-areq6-only-the-person-can-decide-a-request-or-drive-its-surface-even-on-the-agents-own-host-statusapproved)
requires. A budget approval moves money, so it is the person's decision, as
deciding an approval request is: an agent that reaches the server as the
same user must not be able to approve its own budget from a browser the
person left signed in. These rules hold for the three approval routes
(`POST /api/v1/sessions/{id}/approve-budget`,
`POST /api/v1/tasks/{taskId}/approve-budget` and
`POST /api/v1/workspaces/{id}/breaker/approve`).

1. _Who the WebUI approves as._ The WebUI approves as the person signed in
   to it, with that person's own `spend.approve` grant and `[org.spend]`
   envelope, checked as item 1 of round B checks any approver.
   - On a hosted server the person is the account of the browser session,
     as for any hosted caller.
   - On the single-user daemon the browser carries the person's UI
     credential: the desktop app's `AhUiToken`, or the signed-in WebUI's
     `ah_ui_session` cookie under the SDS5 rule for a state-changing cookie
     request (`Sec-Fetch-Site: same-origin` and
     `X-AH-Requested-With: webui`), the credentials that prove the local
     owner on a connector proposal decision
     ([Department-SaaS-Connectors.md § Approval Proposals](Department-SaaS-Connectors.md#approval-proposals),
     "The WebUI decides as the local owner"). An agent can neither read nor
     mint either one. In a workspace with no `[org]` the local owner is the
     solo operator and holds unlimited `spend.approve`. With `[org]` the
     local owner is the person of the organization whose `ah_user_ids`
     lists the local owner's subject, `owner`, and that person's grant and
     envelope are checked; when no person lists it, the approval is
     `403 spend_approval_forbidden`, naming the first role of the
     `spend.approve` chain (open question M5-6-a, M5 Outstanding Tasks).
2. _Each approval is confirmed._ An approval whose caller is proved by a
   UI credential (single-user daemon) or a browser session (hosted server)
   carries the person's confirmation of that one approval:
   - On the single-user daemon the server asks the operating system to
     confirm the person, as for an approval request: Touch ID or the login
     password on macOS, Windows Hello on Windows, the user's own password
     through polkit on Linux. The prompt names the session (or the task, or
     the workspace), each ceiling the approval raises (its scope and
     window) and its amount. The confirmation covers this one request and
     is not kept: a retried or a second approval asks again.
   - On a hosted server the confirmation is a WebAuthn passkey assertion
     with user verification, made for this approval: its challenge is
     issued for the purpose `budget_approval`, the route's target (the
     session, the task or the workspace) and the SHA-256 of the approval's
     request body, to the browser session that sends the approval. The
     approval uses it up.
   - The server asks for the confirmation after it has validated the
     request and checked the approver's authority, and before the ledger
     transaction, so a caller the checks refuse is never prompted. A
     preview (`ApproveBudgetRequest.preview`, the G1-5 rule) writes nothing
     and needs no confirmation.
   - A missing, declined or unavailable confirmation refuses the approval
     with `403 spend_approval_unconfirmed`, whose `detail` names APR-AREQ6
     and the reason: the request carried no UI credential, the person
     declined, the host cannot confirm the person (no polkit agent, no
     Windows Hello), the person has no registered passkey, or no assertion
     was made for this approval. Nothing is written, and the refusal is
     audited as the other APR-AREQ6 refusals are.
3. _Other callers._ A caller authenticated by an API key or a signed
   bearer token, and the local owner presenting the local approver
   credential (`ah session resume --approve-budget` on this machine), are
   not asked for a confirmation (open question M5-6-b, M5 Outstanding
   Tasks). Their credentials are out of an agent sandbox's reach, as round
   B item 1 says.
4. _The record._ The approval records the proof its approver presented,
   as a connector decision does: `credential` on `BudgetOverrideApproved`
   and on the response is `gui_token` or `webui_session` for a confirmed
   approval on the single-user daemon, `browser_session` for a confirmed
   hosted one, `approver_token` for the local approver credential, and
   absent for an API key or a signed bearer token.

The passkey purpose `budget_approval` is a purpose of the person-passkey
routes of APR-AREQ6 (`POST /api/v1/person-passkeys/assertion/options` and
`POST /api/v1/person-passkeys/assertion`), beside `approval_request` and
`payment_capability`.

#### Release when no cap blocks

A `paused_by_budget` session resumes by itself once no cap blocks it. The
server re-evaluates every current cap of each paused session, in the window
instances of now, when a window the session was paused by rolls over (a
`daily`, `weekly` or `monthly` window reaching its next UTC calendar
instance), when the session's effective policy changes, when an approval of a
ceiling it is paused on commits, and when the server starts. A session that no
cap blocks (its tripped window has rolled over, or the policy no longer caps
that window in the tripped unit) has its budget hold cleared: it leaves
`paused_by_budget` in one conditional write and gets
`SessionEvent::BudgetConstraintExpired`, naming the scope, window and unit
that tripped, then `SessionResumed` (deliverer `system`). No
`spend_budget_overrides` row is written and no approval authority is spent.
The event releases its Smart Inbox item, the open page of the pause is
retracted, and the session is woken as step 5 of the approval's resume
describes (§ "Authority Check and Audit Trail"). Sessions paused on the same
ceiling (the same `pause_key`) are released together. A session that one of
its caps still blocks stays paused on that cap. _Whether its pause, Smart
Inbox item, page and approval target stay those of the first cap or move to
the cap that blocks is pending the operator's decision (M5 Spec Changes, the
session still blocked by another cap)._

_The caps weighed and the cadence of the pass (this paragraph) and the
release on arrival (the end of the next paragraph, marked there) are pending the
operator's review (M5 Spec Changes, the release's caps and triggers)._ The
caps weighed are those of the session's turn gate: every policy cap a turn
of the session is weighed against and its task's own ceiling, each raised by
its window's approved top-ups, read from the same ledger rollups.
Only a spent USD or token cap blocks. The next turn's account is not known,
so a USD cap is weighed as for a turn billed per token. The server weighs
every paused session when it starts and then every 30 seconds (the
budget-pause worker's pass, which releases before it retires idle
processes), so a window that rolls over or a policy change is acted on
within that interval.

While a cap still blocks, a message delivered to a `paused_by_budget`
session, a Manager decision for one, and a plain `POST /sessions/{id}/resume`
are refused with `409 session_paused_by_budget`. The reply names the cap that
blocks and how to approve; only an approval resumes the session then, because
a turn started another way would be refused by the gate again. _Pending
the operator's review (M5 Spec Changes, the release's caps and triggers):_ a
plain resume, a message through `POST /sessions/{id}/prompt` and a Manager
decision weigh the session's caps when they arrive: when none blocks, the session is
released with the sessions paused on the same ceiling, and the message or
decision is then delivered (a plain resume has nothing more to do). The other
delivery routes refuse naming the cap the session's pause stands on.

---

## Data Model & REST API

### Database Tables (`crates/ah-local-db`)

**M2 status.** Migration `20261107000500_spend_ledger` creates the three
tables on SQLite and PostgreSQL, and `ah_local_db::SpendLedgerStore` records a
turn (`record_turn`) and reads the rollups (`rollup`, `turn_rollups`). The
store takes the turn's cost as an argument, computed by the caller with
`PriceTable::cost_microdollars`, and its tokens as
`ah_domain_types::spend::SpendTurnUsage`, the six categories of
`ah_llm_cost::UsageBreakdown` (`impl From<UsageBreakdown>`). `ah-local-db`
has no normal dependency on `ah-llm-cost` (its tests alone use it as a
dev-dependency), because the platform workspace resolves `ah-local-db` by path
and a normal dependency would change that workspace's lock file. The scope, window, unit and mode names are defined once, in
`ah_domain_types::spend`, and re-exported by `ah-config-types` and
`ah-llm-cost`.

**Hosted posture.** Every table is keyed by `org_id`. No hosted serving path
reads or writes them yet, so `ah-migrate` converges them to the forced tenant
floor (`ah_tenant_isolation` on `org_id`) with no serving authority
(class U, `UNSERVED_TENANT_TABLES`; [Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md)).
The milestone that first serves them on the hosted plane designs their grants.

1. **`spend_ledger_entries`** (per-turn fact table, with rollups in
   `spend_window_rollups`; a row changes only while it is `pending`):
   - `entry_id TEXT PRIMARY KEY` (a time-ordered UUIDv7)
   - `org_id TEXT NOT NULL`
   - `team_id TEXT NULL`
   - `campaign_id TEXT NULL` (task ID)
   - `session_id TEXT NOT NULL`
   - `role TEXT NOT NULL`
   - `request_id TEXT NOT NULL`
   - `provider TEXT NOT NULL`, `model TEXT NOT NULL`, `credential_account TEXT NULL`
   - `uncached_input_tokens BIGINT NOT NULL`, `cache_read_tokens BIGINT NOT NULL`,
     `cache_write_5m_tokens BIGINT NOT NULL`, `cache_write_1h_tokens BIGINT NOT NULL`,
     `cache_write_default_tokens BIGINT NOT NULL`, `output_tokens BIGINT NOT NULL`
   - `cost_microdollars BIGINT NULL` (`NULL` when unpriced)
   - `funding TEXT NOT NULL` (`metered` | `subscription`; §"Precision and
     Accounting Rules", item 3, "Funding")
   - `recorded_at_ms BIGINT NOT NULL`
   - `usage_state TEXT NOT NULL` (`settled` | `pending` | `usage_unknown`)
   - `UNIQUE (session_id, request_id)` for idempotent replay. The insert is
     `ON CONFLICT (session_id, request_id) DO NOTHING`, and the rollups are
     updated only when it wrote a row, so a replayed turn changes nothing,
     whatever its other values.
   - **Pending entries.** The proxy's pre-send entry (§"Boundary 1", item 3,
     "Attempts with unknown usage") is inserted as `pending` with the
     estimate's tokens and cost, and adds them to the rollups like any turn.
     Settlement turns that row `settled`: it replaces the tokens and cost with
     the final usage and moves every rollup row by the difference, in one
     transaction. A turn that ends without usage turns it `usage_unknown` and
     changes nothing else. Only a `pending` row is settled or marked, so a
     replayed settlement changes nothing.
     Settlement also replaces the entry's `provider` and `credential_account`
     with the ones that served the turn, which can differ from the admitted
     ones when a proxy switches accounts. The model, the scopes and
     `recorded_at_ms` stay as admitted, so the difference goes to the windows
     the entry was first counted in. The server records another account
     only when its own record allows the session that account: an account
     of the turn's provider that the session's policy permits
     ([Remote-LLM-Proxy-Account-Selection.md § Which account a session gets](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets)),
     and for a session whose account was named, that account alone. The
     entry's `funding` is the one the server's own record holds for the
     recorded account; no caller of the settle route states it. A
     settlement that names an account the session may not use, or one the
     server has no record of, settles the tokens and the cost, keeps the
     admitted `provider`, `credential_account` and `funding`, and is logged
     with the ids of the session, the entry, the admitted account and the
     named one.
   - `team_id` holds the team's key, the department scope's id (the key that
     `[spend.departments.<key>]` names).
   - `workspace_uid TEXT NULL`: the catalog workspace the turn's work runs
     for (`ws_<ULID>`), resolved as § "Workspace-Template Circuit Breaker"
     item 1 resolves it; `NULL` for work that runs for no catalog workspace.
     _Routine Design under the operator's ruling of 2026-12-21;
     independently reviewed 2026-12-25._
2. **`spend_window_rollups`** (materialized fast-lookup counters updated in the same
   transaction as `spend_ledger_entries`):
   - `org_id TEXT NOT NULL`, `scope_kind TEXT NOT NULL` (`org`, `department`, `role`,
     `campaign`, `branch`), `scope_id TEXT NOT NULL`, `window_kind TEXT NOT NULL`
     (`daily`, `weekly`, `monthly`, `per_campaign`, `per_branch`),
     `window_id TEXT NOT NULL DEFAULT ''`, `window_start_ms BIGINT NOT NULL`
   - `scope_kind` also takes `workspace` (below, "The `workspace` scope").
     _Approved 2026-12-18 by ZK (M6-3, re-asked)._ There is no group scope: a team is
     the group, and its spend is the `department` scope. _Approved
     2026-12-17 by ZK (M6-3-c (a))._
   - `spent_microdollars BIGINT NOT NULL DEFAULT 0`
   - `subscription_microdollars BIGINT NOT NULL DEFAULT 0` (the part of
     `spent_microdollars` from `subscription` entries)
   - `spent_tokens BIGINT NOT NULL DEFAULT 0`
   - `unpriced_requests BIGINT NOT NULL DEFAULT 0`
   - `last_warned_percent INT NOT NULL DEFAULT 0`
   - `breaker_tripped_at_ms BIGINT NULL`
   - `PRIMARY KEY (org_id, scope_kind, scope_id, window_kind, window_id, window_start_ms)`

   **Windows.** Calendar windows are UTC: `daily` starts at 00:00 UTC,
   `weekly` on Monday 00:00 UTC (ISO 8601 weeks), `monthly` on the first of
   the month at 00:00 UTC. Their `window_start_ms` is that start and their
   `window_id` is `''`. A lifecycle window has `window_start_ms = 0` and is
   identified by `window_id`: the branch (session id) for `per_branch`, the
   campaign (task id) for `per_campaign`. A role's `per_branch` row is
   therefore the role's spend within that branch, and its `per_campaign` row
   the role's spend within that campaign, which is what a role's
   `per_branch_usd` and `per_campaign_usd` caps mean.

   **Rows per turn.** A turn updates, in the transaction that inserts its
   entry, every scope it falls under (`branch`, `campaign` when the session
   has a task, `role`, `department` when it runs for a team, `org`) on every
   window: the three calendar windows containing its `recorded_at_ms`, the
   `per_branch` window of its session and the `per_campaign` window of its
   task. That is 25 rows for a turn with a task and a team. The rows are
   written in key order, so concurrent turns on PostgreSQL lock shared rows
   in the same order. `spent_tokens` counts all six token categories; an
   unpriced turn adds its tokens, no microdollars and one
   `unpriced_requests`.

   **The `workspace` scope.** A turn whose entry carries a `workspace_uid`
   also updates the `workspace` scope, keyed by that uid, on every window,
   as it updates the `org` scope: 30 rows for a turn with a task, a team and
   a workspace. Every workspace of an organization therefore has rollups of
   its own, and the organization's rollups are the sum of its workspaces'
   and of the turns that run for no workspace. The scope belongs to the
   organization, as every scope does: its rows carry the organization's
   `org_id`, and a workspace's spend is never read across organizations.
   The scope is measured by the workspace's circuit breaker
   (§ "Workspace-Template Circuit Breaker", item 3). No `[spend]` cap names
   it, so the turn gate and the dispatch gate weigh no limit on it.
   That each workspace has a spend of its own: _Approved 2026-12-18 by ZK
   (M6-3, re-asked)._ The windows and rows, the workspaces' part in the
   organization's sum, and that no `[spend]` cap names the scope: _routine
   Design under the operator's ruling of 2026-12-21; independently
   reviewed 2026-12-25._

3. **`spend_budget_overrides`** (immutable audit log of human top-ups):
   - `override_id TEXT PRIMARY KEY`, `org_id TEXT NOT NULL`, `team_id TEXT NULL`,
     `scope_kind TEXT NOT NULL`, `scope_id TEXT NOT NULL`, `window_kind TEXT NOT NULL`,
     `window_id TEXT NOT NULL DEFAULT ''` (as in `spend_window_rollups`),
     `window_start_ms BIGINT NOT NULL`, `unit TEXT NOT NULL`,
     `delta_microdollars BIGINT NULL`, `delta_tokens BIGINT NULL`,
     `approved_by_user_id TEXT NULL`, `approved_by_person_id TEXT NULL`,
     `reason TEXT NULL`, `created_at_ms BIGINT NOT NULL`
4. **`workspace_breaker_states`** (the recorded state of each workspace's
   circuit breaker, §"Workspace-Template Circuit Breaker"; migration
   `20261123000100_workspace_breaker_states`, milestone M6):
   - `org_id TEXT NOT NULL`, `workspace_uid TEXT NOT NULL` (the catalog
     identity, `ws_<ULID>`), `window_kind TEXT NOT NULL` (`daily`, `monthly`),
     `window_start_ms BIGINT NOT NULL` (the window epoch, as in
     `spend_window_rollups`)
   - `state TEXT NOT NULL` (`unlimited`, `armed`, `tripped`)
   - `ceiling_microdollars BIGINT NULL` (the ceiling in force; `NULL` when
     unlimited), `spent_microdollars BIGINT NOT NULL` and
     `transitioned_at_ms BIGINT NOT NULL`: the reading of the last transition
   - `PRIMARY KEY (org_id, workspace_uid, window_kind, window_start_ms)`
   - Written only on a transition (`WorkspaceBreakerStore::record`, one guarded
     statement per write, so of two concurrent measurements only one reports
     it). Hosted posture as for the ledger: class U, `UNSERVED_TENANT_TABLES`.

### REST Endpoints (`crates/ah-rest-server`)

**M1 status of the policy routes.** `GET /api/v1/spend/policies` is implemented
over the file layers (system, user, repo, `--config`) and the org and team
database layers (the team layer when `?team=<slug>` is given), and projects each
effective ceiling with its `set_by` and `pinned_by` layers and any pin
diagnostics. `PUT /api/v1/spend/policies` is admin-only (raising an
organization-wide USD cap will also need the owner, first-hand, § "Layered
Precedence and Monotonic Tightening" item 2; that check is not built yet) and
writes the `spend`
named fragment of the org or team database layer through the existing fragment
store. The body is `{ "scope": "org" | "team", "team_key"?, "enforced"?, "policy": {...} }`,
with unknown keys refused as `422`. `enforced` is the layer's pin list. Each PUT
replaces the fragment's pins, so a PUT that omits `enforced` clears them. A team write that the org layer's pin
tightens is refused with `409` and stores nothing. The policy is stored in the
database fragment, and it is not written to any file. Each task creation checks
the spend sections of every layer it can read, and refuses with `400` naming a
misspelled key. `ah config --explain spend` reads the file layers only; database
layers and the repo-user layer are named as not read.

| Method & Path                                  | Description                                                                                                                                                                        |
| ---------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/spend/policies`                   | Returns the resolved hierarchical spend policy (org, departments, roles, campaign/branch defaults) and which layer pinned each ceiling.                                            |
| `PUT /api/v1/spend/policies`                   | Updates org or team database-layer policies (`org.change` / admin; raising an org-wide USD cap also needs the owner, first-hand).                                                  |
| `GET /api/v1/spend/status`                     | Returns live utilization (`spent`, `reserved`, `limit`, `usedPercent`, `status: "ok" \| "warning" \| "tripped"`) filterable by `department`, `role`, `campaignId`, or `sessionId`. |
| `POST /api/v1/sessions/{id}/approve-budget`    | Verifies `spend.approve` authority and `[org.spend]` envelope, records a `spend_budget_overrides` row, and resumes the session from `PausedByBudget`.                              |
| `POST /api/v1/tasks/{taskId}/approve-budget`   | Approves a campaign-level or role/department top-up and resumes all `PausedByBudget` sub-sessions of the campaign.                                                                 |
| `POST /api/v1/workspaces/{id}/breaker/approve` | Approves a top-up of a tripped window of the workspace's Workspace-Template circuit breaker and re-arms it (§"Workspace-Template Circuit Breaker", item 11).                       |
