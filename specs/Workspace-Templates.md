---
title: Workspace Templates and Async Artifact-Driven Collaboration
status: Draft
last_updated: 2026-11-04
---

# Workspace Templates and Async Artifact-Driven Collaboration

<!-- cspell:words redline redlines battlecards docusign pandadoc quickbooks xero hubspot brex msas depts -->

> **Status:** ☐ Proposed. Composes [Workspaces](Workspaces.md),
> [Organizational Context](Organizational-Context.md),
> [Enabled Practices](Enabled-Practices.md),
> [Department SaaS Connectors](Department-SaaS-Connectors.md),
> [Persistent Agents](Persistent-Agents.md),
> [Scheduled Tasks](Scheduled-Tasks.md), and
> [Trigger Bindings](Trigger-Bindings.md).
> Tracked in [2026-10-22-Workspace-Templates-and-Org-Chart.milestones.org](../milestones/2026-10-22-Workspace-Templates-and-Org-Chart.milestones.org).

## Summary

Agent Harbor is designed around two organizational principles:

1. **One Human Owns Entire Departments (Primary Mode):** A solo developer or a
   very small team uses Agent Harbor so that a single human owns what previously
   required an entire department — Engineering, Marketing, Finance, or Legal.
   Compressing department ownership to one human eliminates $O(N^2)$
   human-to-human coordination overhead (status meetings, handoffs, calendar
   delays) so the company executes near the maximum speed its agents can sustain.
2. **Asynchronous, Text-Driven, Agent-Mediated Collaboration:** Every action,
   decision, requirement, defect, and deliverable produced by any human or agent
   is recorded in durable textual artifacts (`specs/*.md`, `milestones/*.org`,
   `issues/*.md`, commits, review verdicts, and session transcripts). When
   multiple humans collaborate across departments, they do not synchronize
   through verbal meetings. Instead, persistent oracle agents
   ([`@coordinator`](Coordinator-Agent.md) and [`@spec-index`](Spec-Index-Agent.md))
   and the [Manager Agent](Manager-Agent.md) continuously ingest those artifacts
   and synthesize high-signal briefings on demand for each human stakeholder.

A **Workspace Template** packages a complete organizational operating model — its
enabled practices, organizational roles and escalation chains, persistent agents,
artifact directory skeleton, recurring schedules, trigger bindings, recommended
department SaaS connectors, and autonomy/approval policies — into a single
Extension (`categories = ["workspace-template"]`) that can be applied when
initializing or enrolling a workspace (`ah workspace init --template <id>`).
Beyond the default **Department-Owner** templates, Workspace Templates also
provide **Zero-Human Autonomous** configurations where closed-loop schedules,
webhook triggers, and multi-vendor consensus gates operate a workspace with zero
routine human intervention, escalating only when a hard budget or policy
circuit-breaker trips.

Finally, the **WebUI Org-Chart & Heartbeat View** renders the live organizational
topology — human department owners, bound `[org.roles]`, deterministic
`[org.escalation]` chains, `[org.spend]` envelopes and circuit-breakers,
persistent oracle agents (`@coordinator`, `@spec-index`), and recurring scheduled
task heartbeats — on a single visual canvas.

## Goals [status:proposed]

- Codify the **Async Text-Driven Collaboration Contract** so every built-in
  practice, persistent oracle, and workspace template reads and writes a shared
  set of durable textual artifacts rather than relying on ephemeral chat or
  verbal synchronization.
- Deliver **Workspace Templates** as standard [Extensions](Extensions.md)
  (`categories = ["workspace-template"]`) in `ah-lib/extensions/` so they reuse
  Extension signing, versioning, configuration scoping, and `--explain`
  provenance without a parallel templating subsystem.
- Ship 4 built-in **Department-Owner Templates** (`solo-full-company`,
  `engineering-department`, `marketing-and-docs`, `finance-and-legal`) tailored
  for one human owning an entire functional department at maximum agent velocity.
- Ship 2 built-in **Zero-Human Autonomous Templates** (`zero-human-company`,
  `zero-human-maintainer`) that replace interactive human prompts with
  automated question answering
  ([Agent Question Automation](Agent-Question-Automation.md)), adversarial
  multi-vendor review gates, and hard budget/policy circuit-breakers.
- Expose template selection, listing, parameter overrides (`--set <key=value>`),
  connector presets (`--with <connector>`), and dry-run previews in
  `ah workspace init --template <name>`, `ah workspace templates list|show`, the
  WebUI **New Workspace** dialog, and the TUI workspace initializer.
- Provide a live **WebUI Org-Chart & Heartbeat View** (`/org-chart`) synthesized
  directly from `[org.roles]`, `[org.escalation]`, `[org.spend]`, persistent
  agents, and scheduled tasks so operators can inspect department authority,
  spend utilization, and recurring heartbeat health at a glance.

## Non-Goals

- Inventing a second configuration store. Applying a Workspace Template writes
  standard workspace-scoped configuration keys (`extensions.<name>.enabled`,
  practice options, `[org]` role/escalation/spend blocks, and `[schedules]` /
  `[triggers]` definitions) into the workspace's configuration source
  ([Workspace Repositories](Workspace-Repositories.md)).
- Replacing human authority on irreversible external boundaries unless explicitly
  configured by a Zero-Human template within bounded credentials and spend quotas.

## The Agent Harbor Collaboration Philosophy

### Why One Human Per Department Beats Human-Heavy Teams

In a traditional company, scaling output requires adding headcount across
specialized departments, which multiplies synchronous communication channels by
$N(N - 1) / 2$. Most calendar time is spent translating context between people
rather than executing.

When one human directs a fleet of 20–200 concurrent agents through an executive
[Manager Agent](Manager-Agent.md), internal coordination within that department
collapses to zero human-to-human handoffs:

- **Single-Minded Direction:** One domain owner holds the strategic intent for
  the department and briefs the Manager Agent.
- **Execution at Agent Speed:** Sub-agents execute in parallel inside isolated
  copy-on-write sandboxes ([FS Snapshots](FS-Snapshots/FS-Snapshots-Overview.md)),
  supervised by the [anti-halting harness](Agent-Anti-Halting.md) and verified
  by cross-vendor [Review Agents](Code-Review-Agents/Code-Review-Agents-Overview.md).
- **Exception-Only Human Attention:** The human owner only intervenes on
  high-leverage architectural decisions, credential unlocks, or approval gates
  surfaced in the prioritized [Inbox](Inbox-Prioritization.md).

### Async, Text-Driven, Agent-Mediated Cross-Human Collaboration

When a company has multiple humans — for example, three co-founders or
department heads where one owns Product & Engineering, one owns Growth &
Marketing, and one owns Finance & Legal — collaboration between those humans is
**asynchronous and text-driven**:

```text
Human A (Engineering Owner)
  │  briefs Manager & approves specs/milestones
  ▼
Durable Textual Artifacts in VCS & Workspace Store
  ├── specs/*.md               (canonical contracts & decisions)
  ├── milestones/*.org         (execution state & evidence)
  ├── issues/*.md              (active defects & investigations)
  ├── departments/**           (financial ledgers, legal redlines, battlecards)
  └── session transcripts      (immutable tool-call & review history)
  │
  │  continuously indexed & summarized by
  ▼
Persistent Oracle Agents (@coordinator, @spec-index)
  │  queried via zero-mutation fork (`ah session prompt @coordinator`, `ah spec ask`)
  ▼
Human B (Marketing / Finance / Legal Owner) & Their Manager Agent
```

1. **No Verbal Status Syncs:** Humans never need to schedule status meetings to
   ask _"Did the OAuth2 PKCE change land?"_ or _"Which enterprise MSA clauses
   changed this week?"_
2. **Everything Is a Textual Artifact:** Every meaningful change produces or
   updates a versioned text file in the workspace (`specs/`, `milestones/`,
   `issues/`, or `departments/<dept>/`) alongside the immutable session
   transcript.
3. **Agents Summarize Across Humans:** Any human (or their Manager Agent) asks
   [`@coordinator`](Coordinator-Agent.md) or [`@spec-index`](Spec-Index-Agent.md)
   directly — or receives an automated daily/weekly executive digest — and gets
   an immediate, citation-backed synthesis of what other department owners and
   their agent fleets accomplished, decided, or blocked on.

## Workspace Template Architecture

### Extension Manifest (`[workspace_template]`)

A Workspace Template is declared in an Extension's `extension.toml` under
`ah-lib/extensions/<template-name>/extension.toml` with
`categories = ["workspace-template"]` and a `[workspace_template]` table.
`crates/ah-extensions/src/schema.rs` extends `REGISTERED_CATEGORIES` to include
`"workspace-template"` and validates the `[workspace_template]` schema with
`#[serde(deny_unknown_fields)]`:

```toml
name = "solo-full-company"
version = "1.0.0"
title = "Solo Full-Company Operating System"
description = "One human owning Engineering, Marketing, Finance, and Legal through async textual artifacts."
readme = "README.md"
categories = ["workspace-template"]

[[options]]
key = "promote_target"
type = "string"
label = "Target branch for automatic promotion"
default = "dev"

[[options]]
key = "min_review_vendors"
type = "int"
label = "Minimum independent LLM vendors required for review sign-off"
default = 2

[[options]]
key = "daily_briefing_cron"
type = "string"
label = "Cron schedule for the cross-department executive briefing"
default = "0 8 * * *"

[[options]]
key = "monthly_spend_cap_usd"
type = "int"
label = "Monthly autonomous spend envelope in USD for each role that may approve spending"
default = 2500

[workspace_template]
autonomy_mode = "department-owner" # "department-owner" | "zero-human"
enabled_practices = [
  "spec-driven-development",
  "agents-branch-workflow",
  "workspace-coordinator",
  "spec-index-agent",
  "cross-vendor-review",
]
recommended_connectors = [
  "stripe-finance",
  "mercury-brex-treasury",
  "google-analytics-search-console",
  "cms-social-publisher",
  "docusign-pandadoc-legal",
]

[workspace_template.practice_options]
"agents-branch-workflow.promote_target" = "${options.promote_target}"
"cross-vendor-review.min_vendors" = "${options.min_review_vendors}"

[[workspace_template.directories]]
path = "specs"
readme = "Canonical technical, product, and departmental specifications."

[[workspace_template.directories]]
path = "milestones"
readme = "Org-mode milestone plans and verification evidence."

[[workspace_template.directories]]
path = "issues"
readme = "Active issue files (deleting an issue file records its resolution)."

[[workspace_template.directories]]
path = "departments/marketing"
readme = "Positioning battlecards, campaign briefs, and publication schedules."

[[workspace_template.directories]]
path = "departments/finance"
readme = "Cloud compute ledgers, token unit economics, and budget forecasts."

[[workspace_template.directories]]
path = "departments/legal"
readme = "MSA/DPA playbooks, redline reviews, and compliance evidence packs."

[[workspace_template.roles]]
id = "founder_owner"
title = "Founder & Full-Company Owner"
department = "executive"
grants = ["*"]
monthly_spend_usd = "${options.monthly_spend_cap_usd}"

[workspace_template.escalation]
default = ["founder_owner"]
"requirements.change" = ["founder_owner"]
"publication.approve" = ["founder_owner"]
"spend.approve" = ["founder_owner"]
"legal.approve" = ["founder_owner"]

[[workspace_template.schedules]]
id = "daily-cross-department-briefing"
title = "Daily Cross-Department Executive Briefing"
department = "executive"
cron = "${options.daily_briefing_cron}"
target = "@coordinator"
owner_role = "founder_owner"
prompt = "Synthesize all commits, spec updates, milestone transitions, financial reconciliations, and open blockers across Engineering, Marketing, Finance, and Legal from the last 24 hours into a concise executive digest."
```

#### Manifest Schema and Validation Rules

_Amended 2026-11-03 during milestone M1 (the schema is implemented in
`crates/ah-extensions/src/schema.rs`); the example above stays illustrative.
Amended 2026-11-04 during interim milestone M1.5: category validation is
against the closed vocabulary rather than shape-only._

`[workspace_template]` is a closed schema (`deny_unknown_fields` at every
level). `autonomy_mode` is required; everything else defaults to empty.

| Table                  | Fields                                                                                                                                                            |
| ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `[workspace_template]` | `autonomy_mode`, `enabled_practices`, `recommended_connectors`, `practice_options`, `directories`, `roles`, `escalation`, `schedules`, `triggers`                 |
| `[[...directories]]`   | `path` (required), `readme`                                                                                                                                       |
| `[[...roles]]`         | `id` (required), `title`, `department`, `grants`, `monthly_spend_usd` (integer, `"unlimited"`, or an option reference)                                            |
| `[...escalation]`      | `default` or a request category, each mapped to a non-empty ordered list of role IDs                                                                              |
| `[[...schedules]]`     | `id`, `cron`, `target`, `prompt` (required); `title`, `department`, `owner_role`                                                                                  |
| `[[...triggers]]`      | `id`, `source` (required); `title`, `mode`, `workflow`, `target`, `owner_role`, `prompt` (binding semantics are those of [Trigger Bindings](Trigger-Bindings.md)) |

Validation is fail-closed and runs when the manifest is parsed, so a built-in
or installed template that violates it is reported and never listed as usable:

- The `workspace-template` category and the `[workspace_template]` table go
  together: either without the other is rejected.
- A directory `path` is a relative, portable, `/`-separated path. Absolute
  paths, `..` and `.` components, backslashes, empty components (a trailing
  slash), any component named `.git`, and repeated paths are rejected.
- Role, schedule and trigger IDs are unique within their kind. `owner_role` and
  every role named in `escalation` must be a declared role.
- Escalation keys and role `grants` must be members of the closed
  `RequestCategory` vocabulary of [Organizational Context](Organizational-Context.md#request-categories)
  (a grant may also be `"*"` and an escalation key may also be `default`).
  An unknown category such as `requirements.approve` or `release.approve` is
  rejected at manifest validation, so a template that `ah-org-context` would
  refuse when its `[org]` blocks are applied never loads.
- A `cron` is a five-field cron expression or an `@alias`.
- `${options.<key>}` may appear in `practice_options` values, role
  `monthly_spend_usd` and schedule `cron`, and must name a declared
  `[[options]]` key. `ExtraManifest::resolve_workspace_template(overrides)`
  validates the overrides against the option schema, interpolates those three
  fields, and re-checks the results: a spend cap must resolve to a
  non-negative integer or `unlimited`, a `cron` to a cron shape. Resolved
  `practice_options` values stay strings; the consumer coerces them to the
  practice option's type.

Templates are listed with
`LayeredExtensionStore::list_by_category("workspace-template")` (and
`BuiltinCatalog::workspace_templates()` for built-ins alone). An installed
Extension of the same name shadows a built-in, even when the installed copy is
not itself a template; an unreadable manifest is returned as a problem line,
never dropped.

> **Vocabulary (resolved 2026-11-04, human-approved):** the categories a
> template may route are exactly the closed `RequestCategory` set of
> [Organizational Context](Organizational-Context.md#request-categories),
> which includes `legal.approve` (legal sign-off: contracts, MSAs/DPAs,
> compliance filings). Earlier drafts of this document used
> `requirements.approve` and `release.approve`; those are **not** categories.
> Requirements authority is `requirements.change`, and approving a release is
> `publication.approve` (Organizational Context defines it as covering
> releases).

### The Six Built-In Workspace Templates

Agent Harbor ships six built-in Workspace Templates under
`ah-lib/extensions/<template-id>/`, resolved through `BuiltinCatalog`
(`crates/ah-extensions/src/builtin.rs`):

| Template ID              | Autonomy Mode      | Target Operator                                                          | Directories Scaffolded                                                                                                        | Roles & Escalation Chains                                                                                                          | Persistent Oracles & Recurring Heartbeats                                                                                                                                              |
| ------------------------ | ------------------ | ------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `solo-full-company`      | `department-owner` | Solo founder or 2–5 person company running all departments               | `specs/`, `milestones/`, `issues/`, `departments/marketing/`, `departments/finance/`, `departments/legal/`                    | `founder_owner` (`*`), optional `engineering_owner`, `marketing_owner`, `finance_legal_owner`; category-routed escalation          | `@coordinator`, `@spec-index`; `daily-cross-department-briefing` (`0 8 * * *`), `weekly-unit-economics-audit` (`0 9 * * 1`), `weekly-marketing-ops-cycle` (`0 10 * * 1`)               |
| `engineering-department` | `department-owner` | Solo engineering lead owning architecture, implementation, QA & DevOps   | `specs/`, `milestones/`, `issues/`, `specs/evidence/`                                                                         | `engineering_owner` (`requirements.change`, `task.create`, `task.steer`, `publication.approve`, `spend.approve`)                   | `@coordinator`, `@spec-index`; `continuous-branch-promotion` (`*/15 * * * *`), `daily-engineering-digest` (`0 8 * * 1-5`), `nightly-test-debt-sweep` (`0 2 * * *`)                     |
| `marketing-and-docs`     | `department-owner` | Single owner driving docs, website, competitive intelligence & SEO/GEO   | `specs/Marketing/`, `departments/marketing/battlecards/`, `departments/marketing/campaigns/`, `departments/marketing/outbox/` | `marketing_owner` (`publication.approve`, `task.create`, `task.steer`, `requirements.change`)                                      | `@coordinator`, `@spec-index`; `daily-channel-monitor-and-draft` (`0 7 * * *`), `weekly-seo-geo-llms-audit` (`0 9 * * 2`), `competitor-matrix-refresh` (`0 6 * * 4`)                   |
| `finance-and-legal`      | `department-owner` | Single owner governing unit economics, vendor ledgers, MSAs & compliance | `departments/finance/inbox/`, `departments/finance/ledgers/`, `departments/legal/msas/`, `departments/legal/compliance/`      | `finance_legal_owner` (`spend.approve`, `legal.approve`, `task.create`, `task.steer`)                                              | `@coordinator`, `@spec-index`; `daily-ledger-and-token-reconciliation` (`0 6 * * *`), `weekly-msa-dpa-redline-triage` (`0 8 * * 1`), `monthly-close-and-compliance-pack` (`0 7 1 * *`) |
| `zero-human-company`     | `zero-human`       | Unattended autonomous company or business unit                           | Same full-company skeleton as `solo-full-company` plus `departments/governance/circuit-breakers/`                             | `autonomous_governor` (3-vendor oracle consensus for routine work) escalating to `human_trustee` only on circuit-breaker trips     | `@coordinator`, `@spec-index`; `autonomous-goal-dispatch` (`*/30 * * * *`), `hourly-spend-and-policy-watchdog` (`0 * * * *`), `daily-trustee-audit-digest` (`0 8 * * *`)               |
| `zero-human-maintainer`  | `zero-human`       | Autonomous open-source or internal repository maintenance                | `specs/`, `milestones/`, `issues/`, `departments/governance/triage/`                                                          | `autonomous_maintainer` (3-vendor review gate + CoW sandbox verification) escalating to `human_maintainer` on security/budget trip | `@coordinator`, `@spec-index`; `issue-and-pr-webhook-triage` (trigger binding + `*/20 * * * *` fallback sweep), `daily-dependency-and-security-audit` (`0 4 * * *`)                    |

#### Detailed Per-Template Specifications

1. **`solo-full-company` (`department-owner`):**
   - **Operating Model:** A single founder (or 2–4 co-founders each assigned one
     department role in `[[org.people]]`) runs Engineering, Marketing, Finance,
     and Legal in one workspace.
   - **Bundled Practices:** `spec-driven-development`, `agents-branch-workflow`,
     `workspace-coordinator`, `spec-index-agent`, `cross-vendor-review`,
     `marketing-operations`, `accounting-operations`.
   - **Recommended SaaS Connectors (`--with`):** `stripe-finance`,
     `mercury-brex-treasury`, `google-analytics-search-console`,
     `cms-social-publisher`, `docusign-pandadoc-legal`.
2. **`engineering-department` (`department-owner`):**
   - **Operating Model:** One Principal/VP of Engineering directs specification
     authoring, milestone planning, multi-OS sandbox implementation, 18-lens
     adversarial code review, and automatic `agents` → `dev` branch promotion.
   - **Bundled Practices:** `spec-driven-development`, `agents-branch-workflow`,
     `workspace-coordinator`, `spec-index-agent`, `cross-vendor-review`,
     `reprobuild`.
3. **`marketing-and-docs` (`department-owner`):**
   - **Operating Model:** One Growth/Docs lead governs product positioning,
     competitor matrices, public documentation (`live-docs`), marketing website
     (`live-marketing-website`), `llms.txt` / `llms-full.txt` validation, and
     social/community draft generation under the strict `publication.approve`
     consent gate from [Marketing-Operations](../ah-lib/skills/Marketing-Operations.md).
   - **Recommended SaaS Connectors (`--with`):** `hubspot-crm`,
     `google-analytics-search-console`, `cms-social-publisher`.
4. **`finance-and-legal` (`department-owner`):**
   - **Operating Model:** One CFO/GC lead governs continuous double-entry ledger
     reconciliation, cloud/LLM token unit-economics tracking, vendor invoice
     verification, and MSA/DPA clause redlining against versioned playbooks under
     `spend.approve` and `legal.approve` gates from
     [Accounting-Operations](../ah-lib/skills/Accounting-Operations.md).
   - **Recommended SaaS Connectors (`--with`):** `stripe-finance`,
     `quickbooks-accounting`, `xero-accounting`, `mercury-brex-treasury`,
     `docusign-pandadoc-legal`, `google-workspace-docs`.
5. **`zero-human-company` (`zero-human`):**
   - **Operating Model:** Full-company template configured with
     `autonomy_mode = "zero-human"`. Sets
     `question_automation.mode = "oracle-consensus"`, requires 3 independent
     model families (`min_review_vendors = 3`) to approve code promotions and
     outward artifacts, enforces hard `[org.spend]` daily/monthly ceilings, and
     pages `human_trustee` over Telegram/Slack/email only when a circuit-breaker
     trips.
6. **`zero-human-maintainer` (`zero-human`):**
   - **Operating Model:** Unattended repository maintenance watching GitHub/forge
     issue and PR webhooks ([Trigger Bindings](Trigger-Bindings.md)),
     reproducing reported bugs in CoW sandboxes, authoring regression tests and
     fixes, passing 3-vendor adversarial review, and merging green changes under
     a bounded daily token quota (`daily_spend_cap_usd = 50`).

#### Shipped Manifests and Their Option Contract

_Added 2026-11-04 during milestone M2, which ships the six manifests under
`ah-lib/extensions/<template-id>/extension.toml` (each with a `README.md`
payload). The closed `[workspace_template]` schema is unchanged; this section
records what the manifests decide where the sections above are silent._

- **Practices for the three templates without a "Bundled Practices" list.**
  `marketing-and-docs` enables `spec-driven-development`,
  `workspace-coordinator`, `spec-index-agent` and `marketing-operations`.
  `finance-and-legal` enables `spec-driven-development`,
  `workspace-coordinator`, `spec-index-agent` and `accounting-operations`.
  `zero-human-company` enables the `solo-full-company` practices.
  `zero-human-maintainer` enables `spec-driven-development`,
  `agents-branch-workflow`, `workspace-coordinator`, `spec-index-agent` and
  `cross-vendor-review`. `zero-human-company` also recommends the
  `solo-full-company` connectors; `zero-human-maintainer` recommends none.
- **Roles beyond the table.** `solo-full-company` declares the three optional
  department-owner roles with the grants of the matching single-department
  template; its category chains name the department owner first and
  `founder_owner` last, so leaving the owners unbound resolves every category to
  the founder. A role that holds `spend.approve` carries the
  `monthly_spend_cap_usd` envelope. `autonomous_governor` holds `task.create`,
  `task.steer`, `feedback.answer`, `product.decision`, `publication.approve` and
  `spend.approve`; `autonomous_maintainer` holds `task.create`, `task.steer`,
  `feedback.answer`, `publication.approve` and `spend.approve`. Neither holds
  `requirements.change`, `legal.approve` or `org.change`, which route to
  `human_trustee` / `human_maintainer` (as does `product.decision` for the
  maintainer). Both human roles hold `*` with an `unlimited` envelope. Default
  chains are `[<autonomous role>, <human role>]`.
- **Schedule targets.** Digest, briefing, audit and watchdog heartbeats target
  `@coordinator`; heartbeats that act (dispatch, promotion, drafting,
  reconciliation, sweeps) target `@fleet-manager`
  ([Manager Agent](Manager-Agent.md)).
- **`zero-human-maintainer` heartbeat.** The `issue-and-pr-webhook-triage`
  heartbeat is the trigger of that id (`source = "http-webhook"`,
  `mode = "per-event"`, no pinned `workflow`) plus the schedule
  `issue-and-pr-webhook-triage-sweep` (`*/20 * * * *`).
- **Zero-human option contract.** The schema has no field for the mechanisms
  of [How `zero-human` Mode Adapts the Workspace Lifecycle](#how-zero-human-mode-adapts-the-workspace-lifecycle),
  so each zero-human template declares them as `[[options]]`, which the
  materializer maps: `question_automation_mode` (an enum whose only value is
  `oracle-consensus`; it becomes `question_automation.mode`),
  `min_review_vendors` (default `3`; also feeds
  `cross-vendor-review.min_vendors`), and `daily_spend_cap_usd` /
  `monthly_spend_cap_usd` (the circuit-breaker ceilings; defaults `100` / `2500`
  for the company and `50` / `1000` for the maintainer). `[org.spend]` has only
  a monthly key today, so the daily ceiling is carried by its option until
  `[org.spend]` gains one.
- **Spend cap value.** `monthly_spend_cap_usd` is a non-negative integer that is
  the cap itself; `0` means a zero envelope, not unlimited (the example above
  said otherwise).

### How `zero-human` Mode Adapts the Workspace Lifecycle

When a Workspace Template sets `autonomy_mode = "zero-human"`, it configures four
closed-loop mechanisms so tasks never block waiting for a human keystroke:

1. **Automated Question Resolution:** Sets `question_automation.mode = "oracle-consensus"`
   ([Agent Question Automation](Agent-Question-Automation.md)). When a worker or
   Manager session emits a clarifying question, the server forks `@spec-index`
   and `@coordinator` to answer from existing textual artifacts instead of
   pausing the session in the human Inbox.
2. **Scheduled Goal Generation & Triage:** Configures recurring cron tasks
   ([Scheduled Tasks](Scheduled-Tasks.md)) and webhook triggers
   ([Trigger Bindings](Trigger-Bindings.md)) so the Manager Agent continuously
   pulls the next highest-priority item from `milestones/*.org` and `issues/*.md`.
3. **Adversarial Multi-Vendor Gatekeeper:** Requires independent Reviewer agents
   from distinct model families (e.g., Claude Opus + Codex + Gemini Pro) to
   return `APPROVE` with zero high-severity findings before promoting commits or
   publishing artifacts.
4. **Hard Circuit-Breakers:** Enforces strict per-task and per-day token/cost
   ceilings ([Task Resource Management](Task-Resource-Management.md)) and
   [Outbound Secret Shielding](Outbound-Secret-Shielding.md). Any policy
   violation or budget exhaustion immediately freezes the offending branch,
   marks the department circuit-breaker as `tripped`, and sends an escalation
   digest to the operator's external notification channel.

#### How the Zero-Human Keys Are Consumed

The keys the materializer writes (see [Materialization
Details](#cli-surface-and-materialization-semantics)) are read back by
`OrgContext::with_governance_from_config` (`crates/ah-org-context`), which
attaches the resolved governance to the organization context:

| Key read                                                         | Resolves to                                                                                                                                |
| ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `workspace_template.autonomy_mode`                               | `AutonomyMode` (`department-owner` when absent)                                                                                            |
| `question_automation.mode`                                       | the question-automation mode (`oracle-consensus` when absent in a `zero-human` workspace, otherwise `manager`)                             |
| `extensions.<template>.options.min_review_vendors`               | `CircuitBreakerPolicy.min_consensus_vendors` (`3` when a `zero-human` workspace omits it, otherwise `1`)                                   |
| `extensions.<template>.options.daily_spend_cap_usd`              | `CircuitBreakerPolicy.daily_ceiling_usd` (absent: no daily ceiling)                                                                        |
| `extensions.<template>.options.monthly_spend_cap_usd`            | `CircuitBreakerPolicy.monthly_ceiling_usd`; when absent, the monthly `[org.spend]` envelope of the first role of the `spend.approve` chain |
| the last role of `org.escalation."spend.approve"` (or `default`) | `CircuitBreakerPolicy.escalation_target_role`: the human of last resort paged on a trip                                                    |

`CircuitBreakerPolicy` is a pure, consumer-facing projection of those two
ceilings, not a spend engine: it holds no ledger, and
`CircuitBreakerPolicy::evaluate` is a deterministic function of a spent-so-far
amount the caller supplies. The cumulative ledger, rolling windows, hierarchical
policy schema and the proxy and dispatch gates belong to
[Spend Circuit-Breakers](Spend-Circuit-Breakers.md); when its effective org
ceilings land they populate this policy rather than introduce a second ceiling
type.

_Amended 2026-11-23 by Spend Circuit-Breakers M6, pending the operator's
review:_ the two stay apart. The template's ceilings remain this policy, and
that plan's `[spend]` caps remain its own, so work must fit both. That plan
measures this policy over its ledger's organization windows at the dispatch
gate and records the breaker's state per window
([Spend Circuit-Breakers § Workspace-Template Circuit Breaker](Spend-Circuit-Breakers.md#workspace-template-circuit-breaker)).

The breaker reports one of three states: `unlimited` (no ceiling configured),
`armed` (a ceiling is configured and no window has reached it) and `tripped`.
A window trips when its spend **reaches** its ceiling (`spent >= ceiling`; a
ceiling of `0` is exhausted from the start, not unlimited). Amounts that are
negative or not finite trip the breaker rather than reading as armed. While
tripped, no autonomous spend proposal is admitted; while armed, a proposal is
admitted only if it keeps every window at or below its ceiling. The alert goes to
`OrgContext::escalation_chain("spend.approve")`, in chain order.

_Amended 2026-11-24 by Spend Circuit-Breakers M7. Approved 2026-11-29 by ZK
(M7-A):_ the alert is one notification per recorded trip of a window epoch. It
names the chain's people in chain order and is delivered to the first of them
bound to an account ("first reachable wins"). It carries no approval yet,
because a trip pauses no session; the operator decided on 2026-11-24 that it
will carry an approval of the breaker's window, built in a later round
([Spend Circuit-Breakers § Workspace-Template Circuit Breaker](Spend-Circuit-Breakers.md#workspace-template-circuit-breaker),
item 10).

_Amended 2026-11-29 by Spend Circuit-Breakers M7 (round H1):_ on the
operator's answer of 2026-11-29 (M7-3 (b)), a page nobody acknowledges
within `[spend] breaker_escalation_after_secs` (default 30 minutes) is
escalated to the next person of the chain bound to an account, and so on
down to the human of last resort (same section, item 10, "Escalation"; its
implementation details are pending the operator's review). The operator
also decided (M7-2 (a)) that a workspace with a breaker ceiling and no
reachable `spend.approve` (or `default`) chain is refused, whatever its
autonomy mode, which widens the zero-human rule below.

_Amended 2026-12-04 by Spend Circuit-Breakers M7 (round I):_ carrying out
the operator's answer of 2026-11-24 (M6-2 (a)), the alert now carries the
approval of the breaker's window, which a `spend.approve` holder raises
through Spend Circuit-Breakers' override store
([same section](Spend-Circuit-Breakers.md#workspace-template-circuit-breaker),
item 11; how it is built is pending the operator's review). This section's
rules are unchanged.

Loading is fail-closed: an unknown autonomy or question-automation mode, a
negative or non-numeric ceiling, a `min_review_vendors` below `1`, a `zero-human`
workspace whose `question_automation.mode` is not `oracle-consensus`, a
`zero-human` workspace with no `spend.approve` (or `default`) escalation chain,
and a workspace of either autonomy mode with a ceiling (a
`daily_spend_cap_usd` or `monthly_spend_cap_usd` option, or the `[org.spend]`
envelope that stands in for the monthly one) and nobody reachable on its
`spend.approve` (or `default`) chain are errors, because a tripped breaker
would otherwise have nobody to page. A person is reachable when they hold a
role of the chain and are bound to an account (`ah-user-ids`): that is the
person the trip page is delivered to ("first reachable wins",
`OrgContext::circuit_breaker_first_reachable`). A template declares roles,
not people, so a workspace whose template sets a ceiling resolves only once
a person bound to an account holds a role of its `spend.approve` (or
`default`) chain; until then its org-chart answers `422` and every dispatch
into it `500`.

_Pending the operator's review (Workspace Templates M4 Spec Changes):_ the
ceiling rule's error is at `org.escalation.spend.approve` and names which of
its three cases applies: there is no chain, no person in `[[org.people]]`
holds a role of the chain, or nobody holding one is bound to an account.
Whether `ah workspace init --template` and the template apply seat or ask for
such a person, and how an existing workspace that this rule refuses is told
or migrated, are not decided.

`question_automation.mode = "oracle-consensus"` is consumed by the task
submission path: the mode travels on the task request
(`manager.questionAutomation`), and the server widens the task's auto-answer
set to cover `questions` (an explicit `none` is replaced), so a clarifying
question never waits in the human Inbox. See [Agent Question
Automation](Agent-Question-Automation.md#question-automation-mode-who-answers).

## CLI Surface and Materialization Semantics

### CLI Commands (`crates/ah-cli/src/workspace_cmd.rs`)

```text
ah workspace init [--template <NAME>] [--list-templates] [--dry-run]
                  [--set <KEY=VALUE>...] [--with <CONNECTOR>...]
                  [--name <WORKSPACE_NAME>] [PATH]
ah workspace templates list [--json]
ah workspace templates show <NAME> [--json]
```

- **`ah workspace init --list-templates`** (and **`ah workspace templates list [--json]`**):
  Discovers all installed and built-in Extensions carrying
  `categories = ["workspace-template"]` via `LayeredExtensionStore` and prints a
  structured table (or JSON array) with `name`, `title`, `autonomy_mode`,
  `enabled_practices`, `recommended_connectors`, and `description`.
- **`ah workspace templates show <NAME> [--json]`**:
  Renders the full manifest breakdown for `<NAME>`: declared `[[options]]` (with
  types and defaults), enabled practices, directory skeleton, `[org.roles]` and
  `[org.escalation]` chains, recurring `[schedules]`, `[triggers]`, and
  recommended `--with` connectors.
- **`ah workspace init --template <NAME> [options] [PATH]`**:
  1. **Template & Option Resolution:** Resolves `<NAME>` from
     `LayeredExtensionStore` (`BuiltinCatalog` fallback). Parses each
     `--set <KEY=VALUE>` override, validating `<KEY>` against the template's
     declared `[[options]]` schema (`ExtraManifest::resolve_options`) or nested
     `<practice>.<option>` keys, failing closed with a clear diagnostic on
     unknown keys or type mismatches (`int`, `bool`, `enum`, `duration`,
     `string`).
  2. **Connector Preset Resolution (`--with <CONNECTOR>`):** Validates each
     requested SaaS connector Extension (see
     [Department SaaS Connectors](Department-SaaS-Connectors.md)), records
     `extensions.<connector>.enabled = true` in the workspace configuration, and
     reports any missing vault service credentials (`ah credentials add
--service <svc> --credential <cred> --kind <kind>`, where `<svc>` is the
     credential's declared `service`) as actionable next-step setup hints
     without failing workspace initialization.
  3. **Dry-Run Preview (`--dry-run`):** Computes the exact `WorkspaceTemplatePlan`
     (target `.ah-workspace` identity, `.agents/workspace.toml` configuration
     diff, directories and starter `README.md` files to create vs. skip as
     already existing, `[org]` roles/escalation/spend blocks, persistent agents,
     and schedules) and prints it in human-readable or `--json` format without
     writing a single byte to disk or mutating server state.
  4. **Idempotent Disk & Config Materialization:**
     - Creates `.ah-workspace` at the workspace root if absent (preserving any
       existing `ws_<ULID>` identity when re-running on an initialized
       workspace).
     - Merges the template's configuration fragment into `.agents/workspace.toml`
       (`Scope::WorkspaceFile`): `extensions.<template>.enabled = true`,
       `extensions.<practice>.enabled = true`, interpolated option values,
       `[org.roles]`, `[org.escalation]`, `[org.spend]`, and `[schedules]`.
     - Creates each declared `[[workspace_template.directories]]` path and writes
       its starter `README.md` **only if the file does not already exist**,
       guaranteeing zero destructive overwrites on existing repositories.
     - When connected to an enrolled server, reconciles the template's persistent
       agents (`@coordinator`, `@spec-index`) and recurring scheduled tasks.
- **`ah repo init --template <NAME>`** is an alias for `ah workspace init
--template <NAME> <PATH>` with the repository as a single-repo workspace
  (`--path`, `--dry-run`, `--set`, `--with` and `--json` are forwarded; no agent
  runs). See [CLI → Repo](CLI/repo.md#ah-repo-init).

### Materialization Details

_Added 2026-11-04 during milestone M3 (`crates/ah-cli/src/workspace_template.rs`, since moved to `crates/ah-workspace-template` so the server shares it (M7),
`workspace_cmd.rs`), where the sections above are silent. The reference for the
commands is [CLI → Workspace](CLI/workspace.md#ah-workspace-init)._

- **Planning is separate from writing.** The command computes a
  `WorkspaceTemplatePlan` (the `.ah-workspace` action, every managed
  configuration key marked add / update / unchanged against the current
  workspace file, or remove in a replacement, the roles, escalation, schedules
  and triggers, the directories and READMEs to create or keep, and the setup
  hints) and validates all of it before the first write. `--dry-run` stops there; `--json` prints the
  plan as `{ "dry_run", "plan", "applied" }`. A refused `--set`, an unknown
  template, a pinned key, a directory or a managed path (`.agents`,
  `.agents/workspace.toml`, `.ah-workspace`) that is a symlink leaving the
  workspace or a merged organization that does not validate (`OrgContext::from_config`)
  changes nothing.
- **Keys written** at the workspace-file scope, as a format-preserving
  compare-and-swap patch:

  | Key                                                  | Source                                                                                                                                                       |
  | ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
  | `extensions.<template>.enabled`, `.options.<key>`    | the template and its resolved `[[options]]`, typed by the option schema (the zero-human contract's values live here)                                         |
  | `workspace_template.name`, `.autonomy_mode`          | the applied template                                                                                                                                         |
  | `workspace_template.enabled_practices`               | `enabled_practices`, all of them, resolvable or not                                                                                                          |
  | `workspace_template.connectors`                      | the union of every `--with` connector requested so far                                                                                                       |
  | `extensions.<practice>.enabled`, `.options.<option>` | only for a practice whose Extension resolves and carries `categories = ["practice"]`; the option must be declared by the practice and is typed by its schema |
  | `extensions.<connector>.enabled`                     | `--with`, only for a connector whose Extension resolves                                                                                                      |
  | `[[org.roles]]`                                      | `roles`: `id`, `description` (the role `title`) and `grants`; merged by `id`                                                                                 |
  | `org.spend.<role>.monthly-usd`                       | the role's resolved `monthly_spend_usd`                                                                                                                      |
  | `org.escalation.<category>`                          | `escalation`                                                                                                                                                 |
  | `schedules.<id>`, `triggers.<id>`                    | `schedules` / `triggers`, one table per id with kebab-case keys (`owner-role`) and `enabled = true`                                                          |
  | `question_automation.mode`                           | the `question_automation_mode` option of a `zero-human` template (default `oracle-consensus`)                                                                |

  `[[org.roles]]` has no `title` or `department` field, so the role title is its
  description and the department tag is not carried into the workspace file. A
  consumer that needs it (the Org-Chart view) reads it from the template
  manifest named by `workspace_template.name`.

- **Merge semantics.** Template-managed keys are set to their resolved values on
  every run (a re-run converges, and `--dry-run` shows each `update` before it
  happens); every other key, comment and `[[org.roles]]` entry in the file is
  untouched. A role with the template's `id` is updated field by field. A
  `[org.roles]` written as an inline array instead of `[[org.roles]]` tables is
  refused rather than rewritten.
- **Replacing a template.** The workspace's template is the one
  `workspace_template.name` records. Applying another one replaces it, and only
  when the caller asks for that (`--replace`); otherwise the plan is refused and
  names both templates. A replacement plans the recorded template too, from its
  manifest and the options the workspace file stores for it
  (`extensions.<old>.options.*`), and marks `remove` every
  key, `[[org.roles]]` entry, spend envelope, escalation category, schedule and
  trigger that template manages and the new one does not:
  `extensions.<old>.*` and `question_automation.mode` included, and
  `extensions.<practice>.*` of a practice only the old template enables. So no
  autonomy, grant or automation of the old operating model survives under the
  new template's name. Connectors requested with `--with` are the user's and
  stay. A recorded template whose manifest no longer resolves cannot be planned,
  so replacing it is refused.
- **Unresolved practices are setup hints, not failures.** The template's
  practices are named by the template specification and some are not defined by
  [Enabled Practices](Enabled-Practices.md#the-standard-practice-set) yet. Writing
  `extensions.<name>.enabled = true` for an Extension that does not exist would
  make every launch in the workspace refuse, so such a practice (and its
  `practice_options`) is not enabled; it is recorded in
  `workspace_template.enabled_practices`, reported as a setup hint, and enabled
  when the command is re-run after the Extension exists. A practice whose Extension
  resolves but declares a required option with no default is treated the same
  way while neither the template's `practice_options` (a `--set
<practice>.<option>` included) nor the workspace file gives that option a
  value: enabled without it, the practice would fail the prompt assembly of
  every launch it contributes to (for example `agents-branch-workflow` without
  `repository-class`). The hint names the `--set` that enables it. The template's own
  options are stored regardless, so `min_review_vendors` and the spend ceilings
  are readable from `extensions.<template>.options.*` whether or not
  `cross-vendor-review` exists.
- **`--set` keys.** A key is a declared `[[options]]` key (validated by
  `ExtraManifest::resolve_workspace_template`: type, enum membership,
  interpolation, and the re-checks of spend cap and cron), or
  `<practice>.<option>` for a practice in `enabled_practices`: validated by the
  practice's own schema when its Extension resolves, otherwise accepted only
  when the template's `practice_options` sets that key. Anything else, a pair
  without `=`, and a key given twice fail closed. Values are never echoed in
  malformed-pair diagnostics.
- **`--with <connector>`.** An Extension that resolves (and is not a workspace
  template) is enabled, and each `[[credentials]]` entry it declares is looked up
  in the local vault without unlocking it, as the entry `(name, service)` when
  it declares `service` (every connector credential does, operator decision H)
  and by name under any service otherwise: a missing or unverifiable
  credential becomes a setup hint with the `ah credentials add --service
<service> --credential <name> --kind <kind>` command that seals it, naming
  the declared service (never the connector's Extension name, which no vault
  entry is keyed by; a credential that declares no service is hinted with the
  literal `<service>`), plus `--client-id <ID>` for an `oauth_subscription`
  credential, which the sign-in of an OAuth connector service of `ah
credentials add` requires. A name that does not
  resolve is accepted only if the template lists it in `recommended_connectors`
  (those Extensions are not all shipped yet): it is recorded and hinted, not
  enabled. Any other name is a typo and fails closed.
- **`.ah-workspace`.** Written (with `--name`, without an identity: identity
  comes from `ah workspace enroll`) only when the workspace has none. An
  existing one is left byte for byte as it is, `--name` included; one that does
  not parse is refused.
- **Directories and READMEs.** A directory is created if missing; its `README.md`
  is written with `create_new` only if absent, so a file that appears between
  planning and writing is kept. A template directory that is, or passes through,
  a symlink leaving the workspace or a non-directory is refused. So is `.agents`,
  `.agents/workspace.toml` or `.ah-workspace` when it is a symlink leaving the
  workspace, dangling, or of the wrong kind (a directory where a file is needed);
  a symlink that stays inside the workspace is accepted for all of them. The
  check runs before anything is read through or written to those paths, in the
  dry run, and again immediately before writing; the writes themselves are
  descriptor-relative and confined to the workspace root (see "Write
  confinement"), so the check is not what stops a symlink swapped in after it.
- **Pins.** A key an admin pinned below the workspace-file scope is refused by
  the dry run and the real run alike, as `ah config set` refuses it.

### Server-Side Template Apply

_Added 2026-11-12 during milestone M7 (operator decision 2026-11-08, relayed by
fm-mgr) so the WebUI template picker can apply a template. The rules below are
new. Approved 2026-11-15 by operator (relayed by fm-mgr), as written, including
"Write confinement" below. Code:
`crates/ah-workspace-template` (the shared planner and materializer),
`crates/ah-rest-server/src/handlers/workspace_template_apply.rs` and
`workspaces::apply_workspace_template`._

`POST /api/v1/workspaces/{id}/template` is `ah workspace init --template
[--dry-run]` run by the server, on a checkout the server hosts. It exists
because the picker cannot run a command on the operator's machine; it does not
replace the CLI, and the CLI keeps working on any checkout.

**Request** (`ApplyWorkspaceTemplateRequest`, camelCase, unknown fields refused):

| Field        | Meaning                                                                                               |
| ------------ | ----------------------------------------------------------------------------------------------------- |
| `template`   | The template Extension name (`--template`). Required, non-blank.                                      |
| `overrides`  | Map of option key to value (`--set key=value`). A key must not be empty or contain `=`. Default `{}`. |
| `connectors` | Connector Extension names (`--with`), in order. Default `[]`.                                         |
| `dryRun`     | Compute and return the plan and write nothing (`--dry-run`). Default `false`.                         |

There is no `path` or `name` field: the workspace is the `{id}` in the URL, and
`.ah-workspace` is never created by this endpoint (see "Path trust").

**Response** `200` (`ApplyWorkspaceTemplateResponse`): `{ "dryRun", "plan",
"applied" }`, where `plan` is the `WorkspaceTemplatePlan` and `applied` the
`ApplyReport` that `ah workspace init --template … --json` prints under the same
names (snake_case keys, exactly as the CLI prints them), and `applied` is `null`
for a dry run. Two differences from the CLI document, both to keep host layout
private: `plan.root` is `.` and `plan.configuration.path` is
`.agents/workspace.toml`.

**Path trust.** The request never names a path, and the server never derives one
from a caller-supplied string. A catalog workspace has no host path of its own
(the catalog stores identity, name, team and the enrollment source), so the only
checkout the server may write for a workspace is one it **hosts**. A deployment
hosts at most one: a single-user server's configured `workspace_root`
(`ServerConfig::workspace_root`), and only when the `ws_<ULID>` in that
checkout's `.ah-workspace` equals `{id}`. The endpoint answers `409` ("not
hosted") when any of these holds, and writes nothing:

- the deployment is multi-tenant (it hosts no checkouts: the identity of a row
  is not enough to choose a directory on a shared host);
- no `workspace_root` is configured (the server does not fall back to its
  working directory);
- the root does not exist or is not a directory;
- the root's `.ah-workspace` is absent, carries no identity, carries another
  identity, does not parse, or is a symlink that leaves the workspace or
  dangles (so a link cannot make a checkout claim another workspace's identity).

The root is canonicalized before use. The planner then applies the CLI's rules,
unchanged, to the paths it writes: `.agents`, `.agents/workspace.toml`,
`.ah-workspace` and every template directory are refused when they are (or pass
through) a symlink leaving the workspace, dangle, or are of the wrong kind; a
template directory path with `..` or a leading `/` is refused by manifest
validation; the checks run at plan time and again immediately before writing, and
the writes are descriptor-relative and confined to the root ("Write confinement"),
so a swap after the last check cannot redirect them. A
refusal is `422` and nothing is written. Error text never names a host path (the
root is replaced by `<workspace>`; the full error is logged).

**Authorization.** The caller must be an authenticated principal holding
`AdministerWorkspaces` on the workspace's team (a team administrator). Applying
a template writes governance (`[org]` roles, escalation, spend envelopes,
schedules), which is the kind of change enrolling or deleting a workspace is,
not a `ManageTeamResources` change. A dry run needs the same permission, because
the plan reveals the current values of the managed keys. For an
organization-level workspace (no active team) the caller must be an organization
owner or operator; a local, single-user server's requests are that owner, as for
every other workspace handler. A caller without the permission gets `403`.

**Tenancy.** The workspace is looked up in the caller's organization and scoped
to the caller's team exactly like `GET /api/v1/workspaces/{id}`: a workspace
that does not exist, or that belongs to another team or organization, is `404`,
never `403` or `409`, so the endpoint reveals nothing about identities
elsewhere. The tenant check precedes every look at the host, so a foreign
identity cannot be used to probe the hosted checkout.

**Merge semantics, preview parity and idempotency.** The endpoint calls the same
function as the CLI (`ah_workspace_template::plan_and_apply`), so it merges into
`.agents/workspace.toml` through `config_core::workspace_file` /
`config_core::writer::commit_patch_cas` with the "Merge semantics" of
"Materialization Details": template-managed keys are set, every other key,
comment and `[[org.roles]]` entry is kept, pins refuse, the merged file and its
`[org]` sections must validate. `dryRun: true` returns the plan the real run
would act on and writes nothing, so a preview followed by the same request
without `dryRun` applies exactly what was shown, unless the file changed in
between (the compare-and-swap write then merges onto the new content). Applying
the same request twice converges: the second answer has every managed key
`unchanged` and an `applied` report with `configuration_changed = false` and
nothing created. Pins are those of the workspace's resolved database
configuration (organization, team and workspace layers), so a key an
administrator enforced above the workspace file is refused as `ah config set`
refuses it.

**What it does not do.** It does not create `.ah-workspace` or mint an identity
(that is `ah workspace enroll`), does not enroll or re-enroll the workspace
(the enrollment record is untouched, so the changed file is not a newly
accepted revision), does not write the database configuration layer, and does
not read a vault (connector credential hints report `unknown`, not `missing`).
A record created with `POST /api/v1/workspaces` is not hosted until a checkout
enrolled under its identity is the server's `workspace_root`, so applying to it
is `409` and the picker shows the CLI command instead.

| Status | When                                                                                                                                                   |
| ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `200`  | Planned (dry run) or planned and applied.                                                                                                              |
| `400`  | Malformed identity, blank `template`, or an override key that is empty or contains `=`.                                                                |
| `403`  | The caller lacks `AdministerWorkspaces` (or, for a workspace in a personal profile, is neither its owner nor an organization operator).                |
| `404`  | No such workspace in the caller's team or organization.                                                                                                |
| `409`  | The server does not host this workspace's checkout.                                                                                                    |
| `422`  | The planner refused: unknown template, refused `--set`/`--with`, pinned key, symlinked managed path, invalid merged organization. Nothing was written. |

Open (needs a human decision, not decided here): a registry that maps catalog
workspaces to hosted checkouts on a multi-tenant host (for example a per-team
workspaces directory and its quota and isolation rules). Until one is specified,
a multi-tenant server answers `409`.

#### Write confinement

The symlink refusals above are a _validation_, not what keeps a write inside the
workspace: a check followed by a path-based access is a time-of-check to
time-of-use race, because a process that can modify the hosted checkout (an agent
session running in it) could replace `.agents`, a template directory or
`.ah-workspace` with a symlink between the last check and the use. The shared
`ah-workspace-template` crate therefore performs **all access under the
workspace root handle-relative**, reads and probes as well as writes, for
`ah workspace init` (with or without `--template`, dry run included) and the
endpoint alike:

- **The anchor.** The workspace root is the one path the caller names (the CLI
  argument, or the server's canonicalized hosted root), so it is the single
  ambient lookup. The path is resolved once (canonicalized, which is where a
  symlink in the operator-chosen path is followed), then opened once as a
  directory handle with `O_DIRECTORY | O_NOFOLLOW` (the equivalent
  handle-based open on other platforms); a root that is not a directory, or that
  became a symlink after it was resolved, is refused. A root that does not exist
  is "absent": a plan sees an empty workspace. Nothing below the root is ever
  looked up by path string again: every access goes through the held handle. Only
  the parents of the root itself, which are outside the checkout and not
  controlled by what runs in it, are trusted.
- **Creating the anchor.** The anchor is the only thing created by path, and only
  by `ah workspace init` on the CLI (`ah workspace init <new-dir>`), before the
  handle is opened. The hosted-checkout apply never creates it: the endpoint
  requires an existing hosted checkout and passes "must exist" to the apply (a
  root that has vanished is refused, nothing is created).
- **Confined resolution.** Resolution below the handle is confined to the root
  (`cap-std`: `openat2` with `RESOLVE_BENEATH` where available, else `openat`
  with `O_NOFOLLOW` per component; the handle-relative equivalents on other
  platforms). A symlink that stays inside the workspace is followed; one that
  would leave it, an absolute one included, is refused by the operating-system
  call itself at the moment of use, so a swap after any earlier check has no
  effect. The refusal is the same `422` / non-zero exit with the same text (it
  names the workspace-relative path only). The plan-time path checks, the
  directory and README probes, the read of `.agents/workspace.toml` and the read
  and parse of `.ah-workspace` (`read_marker_identity`, `plan_marker`) use this
  same resolution, so a plan and a dry run cannot be steered to a file outside
  the workspace either, and the identity the endpoint trusts is the identity of
  the file inside the checkout.
- Directories are created and opened through the held handles. The starter
  `README.md` and the `.ah-workspace` marker are created with `O_CREAT | O_EXCL`
  relative to their directory handle, which never follows a symlink at the final
  component, so a link planted there reads as "already exists" and is kept.
- `.agents/workspace.toml` is merged by compare-and-swap in its directory: the
  merged text is written to a temporary file created `O_EXCL` in the same
  directory and published with `renameat` inside the held handle, so a reader
  sees the old or the new file, never a partial one. If the file changed since it
  was read, the staged text is discarded and the merge is re-applied on top of the
  new content (at most five times, then the apply fails with nothing published).
  A workspace file that is itself a symlink staying inside the workspace has its
  final target replaced, not the link. The existing mode is kept.
- Once a directory handle is held, renaming it away or swapping its name for a
  symlink cannot redirect later access made through it; it lands in the directory
  that was opened.

The earlier path-based writer closed the last gap of the compare-and-swap with a
kernel atomic exchange, which has no handle-relative form in `cap-std`. The
re-read and the `renameat` are two steps, so an edit landing between exactly those
two is lost. That is a lost update of the file's own content, not an access
outside the workspace, and it is the only guarantee the confinement trades.

The plan-time checks remain, for the reviewed error text and so a plan is
refused as a whole before its first write; they are no longer what protects
anything. An absolute symlink that points back inside the workspace was accepted
by the old plan-time check and is refused now, as it always was at write time.

## WebUI Org-Chart and Heartbeat View

### Purpose and Design

Competitor platforms often force users to build manual org charts by assigning
one narrow persona per node (`CEO -> CTO -> Frontend Dev -> QA`). Agent Harbor's
architecture is fundamentally stronger — one human owns an entire department while
persistent oracles (`@coordinator`, `@spec-index`) and the Manager Agent
coordinate parallel worker fleets — yet operators still benefit from a **live,
visual control plane** that shows:

1. **Who owns which department and approval boundary** (`[org.roles]`,
   `[[org.people]]`, `[org.escalation]`).
2. **Which persistent oracles and recurring heartbeats are running**
   (`@coordinator`, `@spec-index`, `[schedules]`, `[triggers]`).
3. **Where autonomous spend and circuit-breakers stand right now**
   (`[org.spend]`, `autonomy_mode`).

### REST API Contract (`GET /api/v1/workspaces/{id}/org-chart`)

`crates/ah-rest-server/` exposes a workspace-scoped projection endpoint
(`GET /api/v1/workspaces/{id}/org-chart`, response type `WorkspaceOrgChartResponse`
in `crates/ah-rest-api-contract/src/org.rs`) that deterministically joins:

- The workspace's active template metadata (`template_name`, `template_title`,
  `autonomy_mode`: `"department-owner"` | `"zero-human"`).
- The resolved `OrgContext` (`crates/ah-org-context/src/lib.rs`):
  - `roles`: role ID, title, department tag, granted `RequestCategory` set, and
    resolved `SpendEnvelope` (`unlimited` or monthly/daily USD cap).
  - `people`: person ID, display name, bound roles, communication channel badges,
    and effective spend envelope (`OrgContext::spend_envelope(person_id)`).
  - `escalation_chains`: ordered role and person chains per `RequestCategory`
    (`requirements.change`, `publication.approve`, `spend.approve`,
    `legal.approve`, `default`) via `OrgContext::escalation_chain` and
    `OrgContext::escalation_people`.
- Persistent oracle sessions (`@coordinator`, `@spec-index`) and the workspace
  Manager Agent: live session status (`active`, `idle`, `compacting`,
  `hibernated`), last event cursor, and fork cache hit rate.
- Department Heartbeats (from `ScheduledTaskStore` and `TriggerBindingStore`):
  each schedule's ID, title, department, cron expression, `owner_role`,
  `last_run_at`, `last_run_status` (`succeeded`, `running`, `failed`,
  `misfired`), `next_run_at`, and latest artifact/session link.
- Spend & Circuit-Breaker status: current period's accumulated spend USD per
  role/workspace, remaining envelope percentage, and circuit-breaker state
  (`armed`, `tripped`, `unlimited`).

#### Projection Details

_Added 2026-11-05 during milestone M5 (`crates/ah-rest-api-contract/src/org.rs`,
`crates/ah-org-context/src/org_chart.rs`, `crates/ah-rest-server/src/handlers/workspaces.rs`),
where the list above is silent or names state that does not exist yet. The
reference for the CLI is [CLI → Workspace](CLI/workspace.md#ah-workspace-org-chart);
the endpoint is listed in [REST API](REST-Service/API.md)._

- **One projection function.** `ah_org_context::org_chart::project_org_chart` is a
  pure function of the merged workspace configuration (JSON), the applied
  template's manifest data and the live state the caller read. The REST
  handler and the offline `ah workspace org-chart` both call it, so they cannot
  disagree. It resolves `OrgContext` exactly as every other consumer does
  (`from_config` then `with_governance_from_config`) and **fails closed**: a
  configuration those would refuse, or a `schedules.<id>` without a `cron` or a
  `triggers.<id>` without a `source`, is an error (`422` on the endpoint), never
  a partial chart.
- **Wire shape.** Field names are camelCase and enum values kebab-case, like the
  other workspace endpoints (the field names above are the concept names).
  `WorkspaceOrgChartResponse` carries `workspaceId`, `orgName`, `templateName`,
  `templateTitle`, `autonomyMode`, `questionAutomation`, `roles`
  (`OrgRoleNode`), `people` (`OrgPersonNode`), `escalationChains`
  (`EscalationChainProjection`), `oracles` (`OracleHeartbeatNode`), `heartbeats`
  (`DepartmentScheduleHeartbeat`), `circuitBreaker` (`CircuitBreakerStatus`) and
  `liveSources`. Request categories are the dotted spelling; a `"*"` grant lists
  every category and sets `grantsAll`. People carry channel _names_ only, never
  chat handles.
- **Department and title come from the template manifest.** `[[org.roles]]` has
  no `department` field (see "Materialization Details"), and adding one to the
  organization schema would widen `Organizational-Context.md` for a
  presentation-only tag, so the projection reads the role's `title` and
  `department` from the manifest named by `workspace_template.name`
  (`ExtraManifest::org_chart_template_info`). A role the template does not
  declare, a workspace with no template, and a template that is not installed
  where the projection runs all yield roles without a department (the CLI
  reports the last as a note). A schedule's department is its own
  `department` key, else its owner role's; a trigger has none of its own, so it
  takes its owner role's.
- **Escalation chains.** One chain per request category in vocabulary order, then
  `default`, each with the role chain, the people holding those roles
  (`OrgContext::escalation_people`) and a `source` (`category` for an own
  entry, `default` for the fallback). A workspace with no `[org.escalation]`
  has none.
- **Persistent agents come from configuration.** The `workspace-coordinator`
  practice declares `@coordinator`, `spec-index-agent` declares `@spec-index`;
  under `question_automation.mode = "oracle-consensus"` both are on the chart as
  consensus voters; any `@agent` a heartbeat targets (`@fleet-manager` is the
  Manager Agent) is added. `declaredBy` says why each is there.
- **Live state is optional, and its absence is explicit.** Everything structural
  is rendered offline. `oracles[].live`, `heartbeats[].live` and the
  circuit-breaker's spend fields are omitted, never zero-filled, when their
  source was not read, and `liveSources` (`scheduledTasks`, `oracleSessions`,
  `spendLedger`) says which were. The endpoint reads the scheduler, the
  spend ledger, the persistent sessions (Enabled Practices EP11) and the
  trigger bindings (Graph Workflows and Triggers GW8); a store it does not
  read reports its source `false` and leaves its `live` absent, with no
  change to the shape. Joining the persistent sessions and the trigger
  bindings is Workspace Templates M8.
- **Spend comes from the ledger.** The spend ledger is
  [Spend Circuit-Breakers](Spend-Circuit-Breakers.md) M2. The endpoint reads
  it through the workspace breaker's measurement of that plan's M6, so the
  breaker on the chart is the one the dispatch gate weighs
  ([Spend Circuit-Breakers § "Workspace-Template Circuit Breaker"](Spend-Circuit-Breakers.md),
  item 12; _pending the operator's review, Spend Circuit-Breakers M8 Spec
  Changes_). Each role carries `periodSpend`: its spend in the current
  calendar month (UTC), with the share of its finite `[org.spend]` envelope
  used and left (the "per role/workspace" item above). A person carries no
  spend of their own: the ledger records spend by role. When the ledger
  cannot be read, `spendLedger` is `false`, a configured breaker is
  `unobserved` and no role carries `periodSpend`; the chart is still drawn.
- **Circuit-breaker states.** Beyond `unlimited`, `armed` and `tripped`, a fourth
  state `unobserved` means a ceiling is configured but no spend reading was
  available: whether it is armed or tripped cannot be told, so it must not be
  drawn as safe. `armed`, `tripped` and the per-window `spentUsd`,
  `remainingUsd`, `usedPercent` and `exhausted` appear only with a reading
  (`spentKnown`), from `CircuitBreakerPolicy::evaluate` over the ceilings in
  force (the configured ceilings plus the window's approved top-ups); an
  invalid reading trips the breaker fail-closed (`invalidObservation`). The
  ceilings, the `min_review_vendors` count and the page target (the last role
  of the `spend.approve` chain, with its people) come from the configuration.
- **Heartbeat run state.** `last_run_status` is `succeeded`, `running`
  (pending, provisioning or running), `failed`, `misfired` (a skipped run whose
  reason is `Misfire`), plus `skipped` (any other skip) and `cancelled`
  (cancelled or replaced), which the scheduler's run states need. A
  scheduled task is matched to a `schedules.<id>` by **name**, because
  scheduled tasks carry no workspace or owner column yet
  ([Scheduled Tasks → Extension-Owned Schedules](Scheduled-Tasks.md#planned-changes-extension-owned-schedules));
  a soft-deleted task, or a `task` target whose payload names another
  workspace, is not matched. The owner key those changes add replaces this join.
- **What the server resolves.** The endpoint resolves the workspace's _database_
  configuration layers (organization, team, workspace; `GET
/api/v1/workspaces/{id}/configuration`), because the server does not read the
  workspace file in a client's checkout. `ah workspace org-chart` projects the
  configuration the invoking machine resolves, which adds that file. Neither
  reads live state in the CLI: the CLI chart is the offline projection.

### WebUI Surface (`webui/app/src/routes/(app)/org-chart.tsx`)

The WebUI navigation bar and workspace switcher include an **Org & Heartbeat**
view (`/org-chart`) alongside the **New Workspace** template picker dialog:

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ Workspace: acme-corp   Template: Solo Full-Company (department-owner)        │
│ Autonomy: 1 Human / Dept   Circuit Breaker: ARMED ($412 / $2,500 monthly)    │
├──────────────────────────────────────────────────────────────────────────────┤
│ [1] ORGANIZATIONAL TOPOLOGY & ESCALATION GRAPH                               │
│                                                                              │
│        ┌──────────────────────────────────────────────────────┐              │
│        │  Human Owner: Alice (@alice) — Role: founder_owner   │              │
│        │  Grants: * (requirements, publication, spend, legal) │              │
│        │  Spend Envelope: $2,500/mo ($412 used • 16.5%)       │              │
│        └──────────┬───────────────────────────┬───────────────┘              │
│                   │ directs & approves        │ queries zero-mutation fork   │
│                   ▼                           ▼                              │
│        ┌─────────────────────┐     ┌──────────────────────────────────┐      │
│        │   Manager Agent     │◀───▶│ Persistent Oracles               │      │
│        │   Status: Active    │     │ • @coordinator (cursor #1,482)   │      │
│        │   Active Tasks: 4   │     │ • @spec-index  (142 specs index) │      │
│        └──────────┬──────────┘     └──────────────────────────────────┘      │
│                   │ dispatches CoW sandboxed sessions                        │
│     ┌─────────────┼──────────────┬──────────────────────┐                    │
│     ▼             ▼              ▼                      ▼                    │
│ ┌────────┐   ┌──────────┐   ┌──────────┐          ┌──────────┐               │
│ │  Eng   │   │Marketing │   │ Finance  │          │  Legal   │               │
│ │specs/  │   │depts/mktg│   │depts/fin │          │depts/lgl │               │
│ └────────┘   └──────────┘   └──────────┘          └──────────┘               │
├──────────────────────────────────────────────────────────────────────────────┤
│ [2] RECURRING HEARTBEATS & TRIGGER CADENCE                                   │
│ • [● Healthy] daily-cross-department-briefing (0 8 * * *) → @coordinator     │
│   Last: 2h ago (Succeeded) • Next: in 22h • Artifact: reports/2026-10-22.md  │
│ • [● Healthy] daily-ledger-reconciliation (0 6 * * *) → Finance              │
│   Last: 4h ago (Succeeded) • Next: in 20h • Connectors: stripe, mercury      │
│ • [▲ Pending Approval] weekly-marketing-ops-cycle (0 10 * * 1) → Marketing   │
│   1 outbound draft held at escalation gate: publication.approve (Alice)      │
└──────────────────────────────────────────────────────────────────────────────┘
```

Key interactive capabilities of the WebUI Org-Chart & Heartbeat View:

1. **Department & Role Node Inspection:** Clicking any role or person node opens
   a side drawer showing their granted `RequestCategory` permissions, bound
   communication channels (Slack/Telegram/Email), active spend envelope, and
   pending approval proposals waiting on that role.
2. **Escalation Path Highlighter:** Selecting a request category filter
   (`publication.approve`, `spend.approve`, `legal.approve`,
   `requirements.change`) highlights the exact deterministic fallback chain
   across role nodes (`OrgContext::escalation_chain(category)`).
3. **Heartbeat Timeline & Run Drill-Down:** Each recurring schedule or webhook
   trigger displays a live health badge (`Healthy`, `Running`, `Misfired`,
   `Blocked on Approval`), a "Run Now" manual trigger button, and a direct link
   to the session transcript and textual artifacts produced by the latest tick.
4. **Template Picker in New/Enroll Workspace Modal:** Grouping templates into
   **Department-Owner (1 Human Per Department)** and **Zero-Human Autonomous**
   cards with live previews of directories, roles, schedules, and selectable
   `--with <connector>` chips.

#### WebUI Implementation Details

_Added 2026-11-05 during milestone M6 (`webui/app/src/routes/(app)/org-chart.tsx`,
`webui/app/src/components/org-chart/`,
`webui/app/src/components/layout/WorkspaceTemplatePicker.tsx`,
`crates/ah-rest-server/src/handlers/workspace_templates.rs`), where the list
above is silent or names state that does not exist yet._

- **Data sources.** The view-model (`webui/app/src/viewmodel/org-chart-vm.ts`)
  reads the team's workspace catalog (`GET /api/v1/workspaces`), then
  `GET /api/v1/workspaces/{id}/org-chart` for one workspace. The workspace opens
  from `?workspace=<ws_id>` (else the first of the catalog) and a selector
  appears when the team has more than one; the WebUI has no ambient "current
  workspace" for the route to read. The scheduler list (`GET
/api/v1/scheduled-tasks`) is read only to enable "Run Now"; its failure
  degrades that button and never hides the chart.
- **Absent live state is drawn as absent.** A heartbeat without `live` is
  `Not observed` (never `Healthy`); a persistent agent without `live` says "No
  live session" (or "Live session state not read" when `liveSources.oracleSessions`
  is `false`); a breaker without a spend reading is `UNOBSERVED`, drawn as a
  warning with an empty meter and the sentence that it is not a safe state, never
  as zero spend; trigger heartbeats say their run state is not available.
- **Spend is shown as a share, not as money.** The ledger's figures are
  API-equivalent US dollars, while [WebUI-PRD WUI-AREQ1](WebUI-PRD.md#wui-areq1)
  shows money as subscription-equivalent dollars and the currency rule of
  Spend Circuit-Breakers (G1-6) is pending. So the gauge shows each measured
  window as the share of its ceiling used ("16.5% of the $2,500 ceiling
  used"), and the drawer shows a role's utilization as the share of its
  envelope used and left this month with a meter ("16.5% of the envelope used
  this month, 83.5% left"); neither shows a spent or remaining dollar amount
  (so the sketch's "$412 / $2,500 monthly" and "$412 used" are not drawn)
  (_pending the operator's review, Spend Circuit-Breakers M8 Spec Changes_).
  A role whose spend was read but whose envelope is `unlimited` or absent
  says there is no share to show.
- **What the projection does not carry, the drawer says it does not carry.** The
  inspection drawer shows granted categories, bound channels, the spend
  envelope, and the holders of a role from the projection. It cannot show a
  role's spend utilization when the spend ledger was not read (no
  `periodSpend`), a person's (the ledger records spend by role, not by
  person), or the approval proposals held at an escalation gate (no proposal
  source is joined into the projection), so those rows read "Not available"
  with the reason, never a number or an empty meter. Likewise the
  `Blocked on Approval` health badge and the link to the textual artifacts of the
  latest tick need data the projection does not have and are not drawn; the
  link to the latest tick's session transcript (`/tasks/{latestSessionId}`) is.
- **"Run Now".** It calls `POST /api/v1/scheduled-tasks/{id}/trigger` for the
  scheduled task whose name equals the schedule id, the same by-name join the
  projection uses until the Extension-Owned Schedules owner key exists, then
  re-reads the chart. It is disabled, with the reason as its description, for
  an event trigger (no trigger-binding store or manual-run API exists), for a
  disabled schedule, and when no scheduled task of that name exists on the
  server.
- **Template catalog: `GET /api/v1/extensions?category=workspace-template`.**
  The picker lists templates through this endpoint, which serves the same
  Extensions as `ah workspace templates list` (installed first, a built-in an
  installed Extension shadows never appears) as `WorkspaceTemplateCatalogResponse`
  (`extensions[]`: name, title, version, description, `categories`, `source`
  `built-in` | `installed`, `autonomyMode`, `enabledPractices`,
  `recommendedConnectors`, `options`, `directories`, `roles`, `escalation`,
  `schedules`, `triggers`; and `problems[]`, one line per manifest that could not
  be read). Manifest strings are returned as written, so a `${options.<key>}`
  reference in a cron expression or spend envelope is left for the client to
  substitute. The REST API's wider `GET /api/v1/extensions` listing (enablement
  state across scopes) is not implemented: only `category=workspace-template`
  is served, and a missing or other category is `400` rather than an empty list.
- **The dry-run preview is the template's content, not a diff.** The picker's
  **Dry-run preview** tab shows the selected template with the operator's
  overrides applied (settings, directories, roles with resolved spend
  envelopes, escalation, schedules with resolved cron expressions, practices,
  connectors) and the same refusals `--set` makes for a wrong type, an enum
  value outside the set, an unknown key or a missing required option. It
  writes nothing. It cannot say which configuration keys would be added or
  updated in an existing `.agents/workspace.toml`, or which credentials the vault
  lacks; that is the server's `dryRun: true` plan (see "Server-Side Template
  Apply") for a workspace the server hosts, or `ah workspace init --template …
--dry-run` in the checkout, and the tab says so and prints the exact
  invocation.
- **Submitting creates the record, then applies the template when the server
  can.** Submitting the dialog creates the workspace record (`POST
/api/v1/workspaces`, the name only) and then asks the server to apply the
  selected template (`POST /api/v1/workspaces/{id}/template`, see "Server-Side
  Template Apply"). When the server hosts no checkout for that identity (the
  usual case for a record created from the dialog: a new record has no checkout
  carrying its identity) the endpoint answers `409`, and the dialog says the
  record was created, that the server could not apply the template and why, and
  prints the `ah workspace init --template <name> --name <name> --set k=v --with
<connector>` invocation that does. A `403` or `422` is reported the same way;
  the record is never rolled back. A successful apply reports the configuration
  keys changed and the setup hints of the plan.

## Cross-References

- [Workspaces](Workspaces.md) — workspace detection, identity, and `.ah-workspace`
- [Organizational Context](Organizational-Context.md) — `[org.roles]`, `[[org.people]]`, `[org.escalation]`, and `[org.spend]`
- [Enabled Practices](Enabled-Practices.md) — practices as Extensions
- [Department SaaS Connectors](Department-SaaS-Connectors.md) — turnkey `--with <connector>` presets for Finance, Marketing, and Legal
- [Persistent Agents](Persistent-Agents.md) — `@coordinator` and `@spec-index` lifecycle and zero-mutation forking
- [Coordinator Agent](Coordinator-Agent.md) — workspace-wide event feed and conflict intervention
- [Spec Index Agent](Spec-Index-Agent.md) — materialized spec index and `ah spec ask`
- [Agent Question Automation](Agent-Question-Automation.md) — unattended question answering
- [Scheduled Tasks](Scheduled-Tasks.md) & [Trigger Bindings](Trigger-Bindings.md) — cron and webhook automation
