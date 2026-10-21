---
title: Workspace Templates and Async Artifact-Driven Collaboration
status: Draft
last_updated: 2026-10-21
---

# Workspace Templates and Async Artifact-Driven Collaboration

<!-- cspell:words redline redlines battlecards -->

> **Status:** ☐ Proposed. Composes [Workspaces](Workspaces.md),
> [Enabled Practices](Enabled-Practices.md),
> [Persistent Agents](Persistent-Agents.md),
> [Scheduled Tasks](Scheduled-Tasks.md), and
> [Trigger Bindings](Trigger-Bindings.md).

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
enabled practices, persistent agents, artifact directory skeleton, recurring
schedules, trigger bindings, and autonomy/approval policies — into a single
Extension (`categories = ["workspace-template"]`) that can be applied when
initializing or enrolling a workspace (`ah workspace init --template <id>`).
Beyond the default **Department-Owner** templates, Workspace Templates also
provide **Zero-Human Autonomous** configurations where closed-loop schedules,
webhook triggers, and multi-vendor consensus gates operate a workspace with zero
routine human intervention, escalating only when a hard budget or policy
circuit-breaker trips.

## Goals [status:proposed]

- Codify the **Async Text-Driven Collaboration Contract** so every built-in
  practice, persistent oracle, and workspace template reads and writes a shared
  set of durable textual artifacts rather than relying on ephemeral chat or
  verbal synchronization.
- Deliver **Workspace Templates** as standard [Extensions](Extensions.md)
  (`categories = ["workspace-template"]`) so they reuse Extension signing,
  versioning, configuration scoping, and `--explain` provenance without a
  parallel templating subsystem.
- Ship built-in **Department-Owner Templates** (`solo-full-company`,
  `engineering-department`, `marketing-and-docs`, `finance-and-legal`) tailored
  for one human owning an entire functional department at maximum agent velocity.
- Ship built-in **Zero-Human Autonomous Templates** (`zero-human-company`,
  `zero-human-maintainer`) that replace interactive human prompts with
  automated question answering
  ([Agent Question Automation](Agent-Question-Automation.md)), adversarial
  multi-vendor review gates, and hard budget/policy circuit-breakers.
- Expose template selection in `ah workspace init --template <name>`, the WebUI
  **New Workspace** dialog, and the TUI workspace initializer, with a dry-run
  preview of all practices, persistent agents, schedules, and directories the
  template will configure.

## Non-Goals

- Inventing a second configuration store. Applying a Workspace Template writes
  standard workspace-scoped configuration keys (`extensions.<name>.enabled`,
  practice options, schedule definitions) into the workspace's configuration
  source ([Workspace Repositories](Workspace-Repositories.md)).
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
  copy-on-write sandboxes ([FS Snapshots](FS-Snapshots/Architecture.md)),
  supervised by the [anti-halting harness](Agent-Anti-Halting.md) and verified
  by cross-vendor [Review Agents](Code-Review-Agents/Architecture.md).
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
  ├── reports/**               (financial ledgers, legal redlines, battlecards)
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
   `issues/`, or department report directories) alongside the immutable session
   transcript.
3. **Agents Summarize Across Humans:** Any human (or their Manager Agent) asks
   [`@coordinator`](Coordinator-Agent.md) or [`@spec-index`](Spec-Index-Agent.md)
   directly — or receives an automated daily/weekly executive digest — and gets
   an immediate, citation-backed synthesis of what other department owners and
   their agent fleets accomplished, decided, or blocked on.

## Workspace Template Architecture

### Extension Manifest (`[[workspace_templates]]`)

A Workspace Template is declared in an Extension's `extension.toml` with
`categories = ["workspace-template"]` and a `[workspace_template]` table:

```toml
[extension]
name = "solo-full-company"
version = "0.1.0"
title = "Solo Full-Company Operating System"
description = "One human owning Engineering, Marketing, Finance, and Legal through async textual artifacts."
categories = ["workspace-template"]

[workspace_template]
autonomy_mode = "department-owner" # "department-owner" | "zero-human"
enabled_practices = [
  "spec-driven-development",
  "agents-branch-workflow",
  "workspace-coordinator",
  "spec-index-agent",
  "cross-vendor-review",
]

[workspace_template.options]
"agents-branch-workflow.promote_target" = "dev"
"cross-vendor-review.min_vendors" = 2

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

[[workspace_template.schedules]]
name = "daily-cross-department-briefing"
cron = "0 8 * * *"
target = "@coordinator"
prompt = "Synthesize all commits, spec updates, milestone transitions, and open blockers across Engineering, Marketing, Finance, and Legal from the last 24 hours into a concise executive digest."
```

### Built-In Workspace Templates

| Template ID              | Autonomy Mode      | Target Operator                                                          | Bundled Practices, Oracles & Schedules                                                                                                                                                                                                                                                                                                                                                                    |
| ------------------------ | ------------------ | ------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `solo-full-company`      | `department-owner` | Solo founder or 2–5 person company running all departments               | Enables `spec-driven-development`, `workspace-coordinator` (`@coordinator`), `spec-index-agent` (`@spec-index`), `agents-branch-workflow`, decoupled `live-docs` / `live-marketing-website` publishing, and daily cross-department executive digests.                                                                                                                                                     |
| `engineering-department` | `department-owner` | Solo engineering lead owning architecture, implementation, QA & DevOps   | Enables `spec-driven-development`, 18-lens adversarial multi-vendor code review, multi-OS follower testing, `@coordinator`, `@spec-index`, and automated `agents` → `dev` promotion.                                                                                                                                                                                                                      |
| `marketing-and-docs`     | `department-owner` | Single owner driving docs, website, competitive intelligence & SEO/GEO   | Scaffolds `specs/Marketing/`, competitor matrices, `llms.txt` / `llms-full.txt` validation, link/prose quality gates, and direct publication to `live-docs` and `live-marketing-website`.                                                                                                                                                                                                                 |
| `finance-and-legal`      | `department-owner` | Single owner governing unit economics, vendor ledgers, MSAs & compliance | Scaffolds `departments/finance/` and `departments/legal/`, schedules recurring token/cloud cost reconciliation, and configures compliance evidence collection and redline review checklists.                                                                                                                                                                                                              |
| `zero-human-company`     | `zero-human`       | Unattended autonomous company or business unit                           | Enables everything in `solo-full-company` plus **Zero-Human Governance**: routes all agent questions through [Agent Question Automation](Agent-Question-Automation.md) (seeded from `@coordinator` and `@spec-index`), requires 3-vendor consensus before branch promotion, enforces hard daily/monthly spend circuit-breakers, and pages a human channel (Telegram/Slack) only on circuit-breaker trips. |
| `zero-human-maintainer`  | `zero-human`       | Autonomous open-source or internal repository maintenance                | Watches issue/PR webhooks ([Trigger Bindings](Trigger-Bindings.md)), reproduces bugs in CoW sandboxes, authors verified fixes, runs adversarial review, and merges green changes under a bounded daily token quota.                                                                                                                                                                                       |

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
   violation or budget exhaustion immediately freezes the offending branch and
   sends an escalation digest to the operator's external notification channel.

## CLI, WebUI, and TUI Surface

### CLI

```text
ah workspace init [--template <NAME>] [--dry-run] [PATH]
ah workspace templates list [--json]
ah workspace templates show <NAME>
```

- `ah workspace init --template solo-full-company` creates or updates
  `.ah-workspace`, enables the template's practices in the workspace
  configuration, creates any missing artifact directories with their starter
  `README.md` files, and registers the template's persistent agents and
  schedules.
- `--dry-run` prints the exact configuration keys, directories, persistent
  agents, and schedules that would be written without modifying disk or server
  state.

### WebUI and TUI

- **New Workspace / Enroll Workspace Dialog:** Presents a template picker card
  grid grouped into **Department-Owner (1 Human Per Department)** and
  **Zero-Human Autonomous** templates, with an expandable preview of the bundled
  practices, persistent oracles (`@coordinator`, `@spec-index`), and artifact
  layout.

## Cross-References

- [Workspaces](Workspaces.md) — workspace detection, identity, and `.ah-workspace`
- [Enabled Practices](Enabled-Practices.md) — practices as Extensions
- [Persistent Agents](Persistent-Agents.md) — `@coordinator` and `@spec-index` lifecycle and zero-mutation forking
- [Coordinator Agent](Coordinator-Agent.md) — workspace-wide event feed and conflict intervention
- [Spec Index Agent](Spec-Index-Agent.md) — materialized spec index and `ah spec ask`
- [Agent Question Automation](Agent-Question-Automation.md) — unattended question answering
- [Scheduled Tasks](Scheduled-Tasks.md) & [Trigger Bindings](Trigger-Bindings.md) — cron and webhook automation
