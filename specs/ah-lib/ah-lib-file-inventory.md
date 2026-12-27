# Agent Harbor Standard Library (`ah-lib`) File Inventory & Contract Specification

<!-- cspell:words agentharborfs remount remounting subagent subagents unprimed wireframing frontmatter parentage testdir worktree worktrees -->

## 1. Executive Summary & Catalog Architecture

The **Agent Harbor Standard Library (`ah-lib`)** provides the foundational runtime assets, system prompt topologies, procedural capability guides, engineering standards, adversarial review personas, and deterministic TypeScript loop engines for Agent Harbor.

All assets in `ah-lib/` follow a uniform delivery lifecycle:

1. **Source of Truth**: Stored as version-controlled text, markdown, and TypeScript files in `ah-lib/`.
2. **Binary Embedding**: Embedded directly into the compiled `ah` binary via `rust-embed` at build time.
3. **Sandbox Materialization**: Zero-copy remounted or bind-mounted read-only into `.ah/ah-lib/` inside isolated agent execution environments ([`specs/ah-lib/ah-lib-overview.md`](ah-lib-overview.md)).
4. **Customization & Extension**: Supported without rebuilding the binary via `--ah-lib <PATH>` (complete replacement) or `--ah-lib-overlay <PATH>` (layered directory overlay).

This document serves as the normative, file-by-file specification catalog for all assets in `ah-lib/`.

---

## 2. Root System Prompts & Repository Metadata

| File Path                  | Classification       | Delivery / Injection               | Purpose & Contract                                                                                                                                                                                                                                                                                                                                                                      |
| :------------------------- | :------------------- | :--------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `AH-full-system-prompt.md` | Root System Prompt   | Tier 1 (System Prompt Replacement) | Full autonomous senior software engineer persona. Enforces real integration testing without unneeded mocks, anti-vacuity verification, and gate-enforced milestone closure. Used in `full` prompt delivery mode. The spec-driven methodology is not here: the default-enabled `spec-driven-development` practice adds it after this prompt ([§11](#11-extensions--bundles-extensions)). |
| `AH-lite-system-prompt.md` | Root System Prompt   | Tier 1 (System Prompt Append)      | Lightweight operational overlay appended to third-party agent built-in instructions (Claude Code, Codex, OpenCode). Injects workspace invariant rules (gate-enforced milestone closure among them) and `ah` CLI command usage without colliding with the vendor's persona. The spec-driven methodology comes from the `spec-driven-development` practice.                               |
| `AGENTS.md`                | Workspace Guidelines | Developer / Agent Reference        | Maintenance instructions and operational rules for developers and agents modifying `ah-lib` itself. Defines prompt-as-code conventions and test execution.                                                                                                                                                                                                                              |
| `README.md`                | Repository Guide     | Human / Developer Reference        | High-level directory layout, overlay configuration, review prompt override semantics, and relationship to `specs/`.                                                                                                                                                                                                                                                                     |
| `LICENSE`                  | Legal Terms          | Distribution Metadata              | Standard library open-source license agreement.                                                                                                                                                                                                                                                                                                                                         |
| `tsconfig.json`            | Tooling Config       | Build Tooling                      | TypeScript compiler configuration for compiling `loops/` and `workflows/*.ts` into `dist/`.                                                                                                                                                                                                                                                                                             |
| `vitest.config.ts`         | Tooling Config       | Test Runner                        | Vitest configuration for the automated test suite in `tests/`.                                                                                                                                                                                                                                                                                                                          |

---

## 3. Role System Prompts (`roles/`)

Agent Harbor defines first-class operational roles for agent sessions under `roles/<role>/`. Each role provides two prompt variants:

- `full-prompt.md`: Standalone system prompt used when replacing the model's system prompt entirely (`--prompt-mode=full`).
- `lite-prompt.md`: Compact operational rules appended to the model's native system prompt (`--prompt-mode=lite`).

| Role Directory          | Files                                | Primary Responsibility                               | Key Invariants & Allowed Tools                                                                                                                                                        |
| :---------------------- | :----------------------------------- | :--------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `roles/auditor/`        | `full-prompt.md`<br>`lite-prompt.md` | Independent verification and compliance auditing.    | Inspects workspace changes, tests, and documentation without modifying implementation code. Verifies that deliverables match milestone contracts.                                     |
| `roles/implementation/` | `full-prompt.md`<br>`lite-prompt.md` | Autonomous feature authoring and bug fixing.         | Produces code and automated tests. Never edits `:status:` directly; justifies every mock with header comments. Its spec-first rules come from the `spec-driven-development` practice. |
| `roles/planning/`       | `full-prompt.md`<br>`lite-prompt.md` | Milestone decomposition and dependency sequencing.   | Analyzes feature catalogs and specifications to construct topological milestone graphs (`.milestones.org`).                                                                           |
| `roles/research/`       | `full-prompt.md`<br>`lite-prompt.md` | Problem space exploration and competitive discovery. | Conducts broad queries across web search, online services, and documentation; writes structured feature catalogs with provenance tags.                                                |
| `roles/reviewer/`       | `full-prompt.md`<br>`lite-prompt.md` | Adversarial multi-lens code and spec inspection.     | Evaluates code against a specific review lens. Outputs structured review findings JSON; never writes fixes directly to the implementation branch.                                     |
| `roles/supervisor/`     | `full-prompt.md`<br>`lite-prompt.md` | Campaign oversight and iterative steering.           | Triages review findings, tracks progress against milestone goals, directs rework iterations, and certifies readiness for verification gates.                                          |

---

## 4. Agent Personas & Manager Invocations (`agents/`)

### Top-Level Agent Personas

| File Path                        | Type          | Purpose                                                                                                       |
| :------------------------------- | :------------ | :------------------------------------------------------------------------------------------------------------ |
| `agents/Implementation-Agent.md` | Agent Persona | Canonical system instructions for long-horizon implementation workers.                                        |
| `agents/Manager-Agent.md`        | Agent Persona | Canonical system instructions for the autonomous Manager Agent overseeing complex, multi-milestone campaigns. |

### Manager Situation Invocations (`agents/manager/`)

The Manager Agent uses prompt fragments injected dynamically based on operational events:

| File Path                                       | Trigger Event                                                             | Injected Role & Output Contract                                                                                                       |
| :---------------------------------------------- | :------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------ |
| `agents/manager/Answer-Implementer-Question.md` | Worker raises a blocking question via `ah agent question`.                | Resolves technical ambiguities, provides architectural decisions, or escalates to operator when outside pre-approved bounds.          |
| `agents/manager/Channel-Message.md`             | Outgoing broadcast or communication to an external channel.               | Formats high-level progress recaps, blockers, and milestone achievements for humans.                                                  |
| `agents/manager/Feedback-Recommendation.md`     | Asynchronous feedback received from human operator or automated reviewer. | Synthesizes feedback into actionable direction for implementers or adjusts campaign plan.                                             |
| `agents/manager/Heartbeat-Decision.md`          | Periodic heartbeat evaluation in smart or agentic loops.                  | Inspects consumed tokens, elapsed time, and diff progress; decides whether to proceed, rotate reviewers, consolidate, or abort.       |
| `agents/manager/New-Task-Triage.md`             | Operator initiates a new unstructured request.                            | Analyzes scope, determines required engineering phases (research, spec, plan, implement), and initializes branch/milestone structure. |
| `agents/manager/Personal-Assistant-Message.md`  | Direct 1-on-1 interaction with the human developer.                       | Provides conversational, context-aware assistance, explaining session states and answering queries.                                   |
| `agents/manager/design/logo.md`                 | Visual branding or icon design phase.                                     | Injects guidelines for vector logo iteration, SVG composition, and brand palette consistency.                                         |
| `agents/manager/design/website.md`              | Web UI or landing page design phase.                                      | Injects information architecture, layout hierarchy, and responsive styling instructions.                                              |

---

## 5. Procedural Skills (`skills/`)

Skills provide specialized procedural workflows and capability instructions that agents read on demand when tasked with domain-specific activities:

| Skill File                                        | Capability Domain       | Trigger / Use Cases                                                                                                                                                          |
| :------------------------------------------------ | :---------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `skills/Accounting-Operations.md`                 | Financial & Accounting  | Invoicing, ledger reconciliation, margin calculation, and subscription billing operations.                                                                                   |
| `skills/Agentic-Development-With-Agent-Harbor.md` | Substrate Orchestration | **Sole entry point** for driving `ah` from an agent: the core loop, the rules most costly to break, and a router to its single-topic pages in `skills/agentic-development/`. |
| `skills/Blind-Persona-Testing.md`                 | UX Verification         | Running unprimed user persona simulations to detect confusing workflows, broken UI states, and documentation gaps.                                                           |
| `skills/Commercialization-Research.md`            | Commercial Strategy     | Market sizing, competitor pricing tiers, willingness-to-pay surveys, and enterprise packaging analysis.                                                                      |
| `skills/Design-First-Product-Development.md`      | Product Design          | Visual-first iterative development; wireframing and prototyping before backend implementation.                                                                               |
| `skills/Desktop-Automation.md`                    | OS & GUI Control        | Driving graphical interfaces, synthetic keyboard/mouse interaction, screen captures, and accessibility node inspection.                                                      |
| `skills/Figma-Wireframing.md`                     | Design Systems          | Inspecting Figma design files via MCP tools, extracting frame metadata, and validating UI fidelity.                                                                          |
| `skills/Logo-Design.md`                           | Graphic Design          | Vector logo creation, typography selection, palette harmonization, and SVG asset generation.                                                                                 |
| `skills/Marketing-Operations.md`                  | Marketing Campaigns     | Content calendar management, launch announcement drafting, and marketing funnel optimization.                                                                                |
| `skills/Onboard-Project-VM.md`                    | Infrastructure          | Automated VM bootstrapping, dependency toolchain installation, and isolated build configuration.                                                                             |
| [Patent Prior Art Research]                       | Patent Research         | Prior-art searches, evidence-backed claim charts, and independent review of search coverage.                                                                                 |
| `skills/Website-Prototyping.md`                   | Web Frontend            | Rapid static and interactive web page prototyping with HTML, Tailwind CSS, and lightweight scripts.                                                                          |

[Patent Prior Art Research]: ../../ah-lib/skills/Patent-Prior-Art-Research.md

### Topic pages of `Agentic-Development-With-Agent-Harbor.md` (`skills/agentic-development/`)

Each topic of driving `ah` from an agent lives in exactly one page; the entry file links to them and repeats none of them. Links stay inside `ah-lib/`, so the skill works wherever ah-lib ships.

| Page                            | Governs                                                                                                                         |
| :------------------------------ | :------------------------------------------------------------------------------------------------------------------------------ |
| `Phase-Workflows.md`            | `ah research` / `spec` / `plan` / `implement` versus raw sessions; artifacts, gates, `--loop` modes                             |
| `Sessions.md`                   | Workspaces; launching a session (empty start, `--non-interactive`, `--detach`, `--role`, launcher choice); the driving commands |
| `Forking-And-Fan-Out.md`        | Forking from outside (`ah session moment`/`branch`) and from inside (`ah agent command fork`); `ah session children`/`tree`     |
| `Notifications.md`              | `ah agent notifications`: starting it, event kinds, end of stream, `--since`, trust, slow threshold, answers after compaction   |
| `Confirmed-Issues.md`           | `ah agent issue confirmed`/`withdrawn`/`show`, from inside a session                                                            |
| `Observing-Runs.md`             | `ah session report` and its signals, logs, `ah review` panes, recordings                                                        |
| `Liveness-And-Failure-Modes.md` | Progress versus liveness signals; rate-limit, credential and network faults                                                     |
| `Remote-Executors.md`           | `ah executor` discovery, capability matching, entitlement, remote launch and its limits                                         |
| `Cleanup-And-Resources.md`      | Stopping sessions, releasing branches, reaping leftover substrate, the private tmux socket                                      |

---

## 6. Authoritative Engineering Guides (`guides/`)

Guides define standard operating procedures, architectural doctrine, and engineering conventions enforced across all workspaces:

| Guide File                                           | Focus Area                | Core Principles & Rules                                                                                                                                                                                                  |
| :--------------------------------------------------- | :------------------------ | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `guides/AI-Development-Guide.md`                     | Development Lifecycle     | The 5-stage engineering lifecycle: Research → Spec → Plan → Implement → Review. Prescribes convergence gates between phases.                                                                                             |
| `guides/Authoring-Prose-For-Agents.md`               | Communication & Prompts   | Token efficiency, associative density, and unambiguous instructions optimized for LLM comprehension and KV-cache reuse.                                                                                                  |
| `guides/Commercialization-And-Marketing-Playbook.md` | Product Commercialization | Tiered packaging, pricing governance, commercial terms quotes, and SLA framing.                                                                                                                                          |
| `guides/Content-Authoring-Guide.md`                  | Documentation & Copy      | Universal Diátaxis docs, 3-tier progressive disclosure, executable provenance, anti-AI-slop rules, and `/llms.txt` discovery.                                                                                            |
| `guides/Iterative-Planning-Pattern.md`               | Milestone Decomposition   | Slicing complex systems into small, verifiable, topological milestones with explicit verification commands.                                                                                                              |
| `guides/Provisional-Issues.md`                       | Defect Tracking           | The lifecycle of a finding recorded from reading: filed `provisional`, confirmed by an adversarial test that makes the claimed failure happen, and fixed against that test, which stays as the regression test.          |
| `guides/Recording-Issues.md`                         | Defect Tracking           | Structured protocols for documenting bugs, reproduction commands, and root-cause analysis in `issues/`.                                                                                                                  |
| `guides/Spec-Driven-Development.md`                  | Core Engineering Doctrine | Code follows specifications. Specifications are living ground truth; code changes without spec updates are rejected. The reference of the `spec-driven-development` practice, whose prompt fragments point agents to it. |
| `guides/Testing-Architecture.md`                     | Quality & Verification    | Real boundary integration tests over mocks; mandatory header justifications for mocks; anti-vacuity and mutation test standards.                                                                                         |
| `guides/Visual-Design-Iteration.md`                  | Frontend & Visual UX      | Iterative visual design workflow, component decoupling, and aesthetic refinement loops.                                                                                                                                  |

---

## 7. Multi-Lens Adversarial Review Harness (`review-agents/`)

The review system subjects candidate code and specifications to independent review personas, each inspecting the diff through a focused lens.

### Shared Framework

- **`review-agents/Shared-Review-Harness.md`**: Universal execution harness. Enforces front-matter configuration, diff ingestion, structured findings JSON output schema, severity ratings (`blocker`, `warning`, `nit`), and verdict aggregation.
- **`review-agents/Code-Review-Agents-Overview.md`**: Directory overview and selection guide for review lenses.

### Review Lenses Catalog

| Reviewer File                               | Focus Lens                  | What It Inspects                                                                                   |
| :------------------------------------------ | :-------------------------- | :------------------------------------------------------------------------------------------------- |
| `Accessibility-Reviewer.md`                 | A11y & UI Usability         | WCAG standards, ARIA tags, contrast ratios, and keyboard navigation.                               |
| `Architecture-Layering-Reviewer.md`         | Modularity & Boundaries     | Layering violations, circular dependencies, leaky abstractions, and module encapsulation.          |
| `Compatibility-Policy-Reviewer.md`          | Backwards Compatibility     | API stability, breaking changes, schema migrations, and deprecation notices.                       |
| `Concurrency-Reviewer.md`                   | Threading & Async           | Race conditions, deadlocks, channel backpressure, async cancellation, and lock ordering.           |
| `Corner-Cases-Reviewer.md`                  | Edge Cases & Robustness     | Boundary values, empty inputs, network timeouts, disk exhaustion, and unexpected errors.           |
| `Dependency-Hygiene-Reviewer.md`            | Supply Chain & Crates       | Unnecessary dependencies, license compatibility, security advisories, and binary bloat.            |
| `Duplication-DRY-Reviewer.md`               | Code Reusability            | Copy-paste code duplication, missed abstractions, and redundant logic.                             |
| `Goal-Adherence-Reviewer.md`                | Specification Compliance    | Adherence to milestone deliverables; flags scope creep, incomplete tasks, or off-spec additions.   |
| `Idioms-Conventions-Reviewer.md`            | Language Idioms             | Idiomatic Rust/TypeScript practices, formatting standards, and codebase consistency.               |
| `Performance-Reviewer.md`                   | Efficiency & Latency        | Algorithmic complexity, unnecessary allocations, hot-path bottlenecks, and I/O efficiency.         |
| `Test-Integrity-Reviewer.md`                | Test Quality & Anti-Vacuity | Real test boundaries, absence of unneeded mocks, test assertion strength, and mutation survival.   |
| `Security-Reviewer.md`                      | General Security            | General security hygiene and vulnerability scanning across all layers.                             |
| `Security-Access-Control-Reviewer.md`       | Authorization               | Role-based access control, privilege verification, and tenant boundary enforcement.                |
| `Security-Auth-Reviewer.md`                 | Authentication              | Token validation, session lifecycle, password handling, and credential exchanges.                  |
| `Security-Execution-Boundaries-Reviewer.md` | Sandbox Isolation           | Subprocess execution, sandbox escape risks, environment variable sanitization, and path traversal. |
| `Security-Injection-Reviewer.md`            | Injection Flaws             | SQL injection, command injection, cross-site scripting (XSS), and deserialization bugs.            |
| `Security-Lifecycle-Reviewer.md`            | State & Secrets Lifecycle   | In-memory secret wiping, safe destruction, key rotation, and resource cleanup.                     |
| `Security-Secrets-Reviewer.md`              | Secret Shielding            | Accidental secret commits, unmasked logging, credential exposure in errors or telemetry.           |

---

## 8. Specifications, Schemas & Scaffolding Templates (`specs/` & `templates/`)

### Format Specifications (`specs/`)

| File Path                   | Format / Schema              | Specification Summary                                                                                                                                         |
| :-------------------------- | :--------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `specs/Milestones-Files.md` | Org-mode (`.milestones.org`) | Authoritative schema for milestone plans: `:status:`, `:complexity:`, `:depends_on:`, `* Deliverables`, `* Verification` test commands, and transition rules. |
| `specs/Feature-Catalog.md`  | Org-mode (`features/*.org`)  | Authoritative schema for feature discovery catalogs: `:origin:`, `:reported_by:`, priority levels, and dependency cross-references.                           |

### Scaffolding Templates (`templates/`)

| File Path                                       | Output Document         | Purpose                                                                                                |
| :---------------------------------------------- | :---------------------- | :----------------------------------------------------------------------------------------------------- |
| `templates/Authoritative-Requirements.md`       | Requirements Document   | Structured template for executive requirements, business constraints, and target outcomes.             |
| `templates/Commercial-Terms-Quote-And-SLA.md`   | Enterprise SLA Document | Standardized legal and operational template for enterprise support tiers, SLAs, and commercial quotes. |
| `templates/Rollout-Roadmap.md`                  | Deployment Roadmap      | Phased rollout plan template covering alpha, beta, general availability, and rollback gates.           |
| `templates/Website-Information-Architecture.md` | Website IA Document     | Sitemap, page layout hierarchy, user flow mapping, and URL structure template.                         |

---

## 9. Workflow Step Prompt Templates (`workflows/`)

Tier 2 dynamic task turn prompts used by loop engines to instruct agents on specific steps:

### Milestone Execution Templates (`workflows/milestone-execution/`)

| File Path              | Target Role    | Step Purpose                                                                                                      |
| :--------------------- | :------------- | :---------------------------------------------------------------------------------------------------------------- |
| `implementation.md`    | Implementation | Prompts implementer to develop milestone deliverables and automated tests in isolated branch.                     |
| `review.md`            | Reviewer       | Prompts reviewer persona to inspect current diff through a specific lens and emit findings JSON.                  |
| `supervision.md`       | Supervisor     | Prompts supervisor to evaluate reviewer findings, determine pass/fail, and direct rework.                         |
| `coordination.md`      | Coordinator    | Coordinates branch merging, git commit squashing, and pre-push consistency verification.                          |
| `program-authoring.md` | Manager        | Prompts Manager agent in `--loop=program` to inspect or customize orchestration code in `.ah/program-authoring/`. |
| `manager-heartbeat.md` | Manager        | Periodic review of task progress and resource consumption during milestone execution.                             |

### Iterative Planning Templates (`workflows/iterative-planning/`)

| File Path              | Role      | Step Purpose                                                                     |
| :--------------------- | :-------- | :------------------------------------------------------------------------------- |
| `discovery.md`         | Planning  | Deep feature graph inspection and initial milestone decomposition.               |
| `outer-agent.md`       | Planning  | Oversees overall planning campaign and delegates to review sub-passes.           |
| `structural-review.md` | Auditor   | Audits milestone graph for circular dependencies and missing prerequisite edges. |
| `technical-review.md`  | Auditor   | Audits verification commands and deliverable feasibility for each milestone.     |
| `README.md`            | Reference | Explains iterative planning step sequencing and ledger state.                    |

### Issue-Hunting Templates (`workflows/issue-hunting/`)

The repeatable process of an issue-hunting campaign
([Issue-Hunting-Campaigns.md](../Fleet-Balance/Issue-Hunting-Campaigns.md)), following
`guides/Provisional-Issues.md`:

| File Path              | Role      | Step Purpose                                                                                                     |
| :--------------------- | :-------- | :--------------------------------------------------------------------------------------------------------------- |
| `campaign.md`          | Campaign  | Runs a campaign: preflight, ledger, the loop over scope units, the two bounds, the report.                       |
| `hunt.md`              | Finder    | Reads one scope unit and returns candidate findings, corrections below the bar and questions as JSON.            |
| `check.md`             | Checker   | Judges one claim against its citations without the finder's reasoning and returns a verdict JSON.                |
| `confirm.md`           | Confirmer | Writes the adversarial test for one provisional issue, keeps it, records the result and returns an outcome JSON. |
| `confirmation-pass.md` | Campaign  | Runs a pass over a tracker's provisional issues, dispatching the confirmer for each.                             |
| `README.md`            | Reference | Explains the files, the two decisions a campaign is started with, the placeholders and the output contracts.     |

### Refinement Domain Templates (`workflows/refinement-domains/`)

Shared refinement step templates parameterized across `spec`, `plan`, and `research` domains:

| Subdirectory | Files                      | Step Purpose                                                                            |
| :----------- | :------------------------- | :-------------------------------------------------------------------------------------- |
| `plan/`      | `review.md`<br>`triage.md` | Review milestone plan against specifications; triage detected gaps into plan updates.   |
| `research/`  | `review.md`<br>`triage.md` | Review feature catalog against domain boundaries; triage missing features into catalog. |
| `spec/`      | `review.md`<br>`triage.md` | Review specification suite against requirements; triage ambiguities into spec updates.  |

### Specification Refinement Templates (`workflows/spec-refinement/`)

| File Path                   | Step Purpose                                                                                  |
| :-------------------------- | :-------------------------------------------------------------------------------------------- |
| `external-design-review.md` | Prompts external models/personas to conduct un-primed review of a specification bundle.       |
| `unprimed-triage.md`        | Triages external review findings without bias, categorizing valid flaws vs misunderstandings. |
| `apply-findings.md`         | Applies agreed-upon revisions to specification markdown files.                                |
| `consolidation.md`          | Simplification and contradiction-resolution pass across refined specifications.               |
| `frame-challenge.md`        | Adversarial challenge questioning core architectural premises and identifying blind spots.    |
| `voice-repair.md`           | Repairs specification voice to ensure crisp, unambiguous, prescriptive normative statements.  |
| `manager-heartbeat.md`      | Heartbeat evaluation assessing convergence metrics against the soundness gate.                |

### Design Workflow Templates (`workflows/design/`)

| File Path          | Step Purpose                                                                     |
| :----------------- | :------------------------------------------------------------------------------- |
| `explore.md`       | Initial visual exploration and layout brainstorming.                             |
| `refine.md`        | Iterative design refinement based on feedback and guardrail checks.              |
| `review.md`        | Multi-angle review of design artifacts and aesthetic harmony.                    |
| `finalize.md`      | Final asset export, color validation, and production packaging.                  |
| `campaign.md`      | Full design campaign orchestrator prompt.                                        |
| `targets/default/` | `guardrails.md`, `finalization.md`: Default visual guardrails.                   |
| `targets/logo/`    | `guardrails.md`, `finalization.md`: Vector logo and branding guardrails.         |
| `targets/website/` | `guardrails.md`, `finalization.md`: Responsive web design and layout guardrails. |

### Discovery, Research & Lifecycle Templates (`workflows/`)

| File Path                         | Lifecycle Stage     | Purpose                                                                   |
| :-------------------------------- | :------------------ | :------------------------------------------------------------------------ |
| `feature-discovery.md`            | Research (`new`)    | Broad multi-facet feature discovery query prompt.                         |
| `feature-discovery-expand.md`     | Research (`refine`) | Secondary query expanding unexplored feature clusters.                    |
| `feature-elaboration.md`          | Research            | Deep-dive prompt elaborating technical requirements for a single feature. |
| `market-research-competitive.md`  | Research            | Competitive landscape and feature parity analysis.                        |
| `market-research-precedents.md`   | Research            | Prior art and open-source precedent investigation.                        |
| `marketing-ops-cycle.md`          | Marketing           | Content planning, release notes, and launch task sequencing.              |
| `commercialization-playbook.md`   | Commercialization   | Packaging, tiering, and pricing model definition.                         |
| `milestone-planning.md`           | Planning (`new`)    | Synthesizes specs into initial `.milestones.org` draft.                   |
| `milestone-plan-review.md`        | Planning (`refine`) | Structural and dependency review of drafted milestone plan.               |
| `milestone-format-cleanup.md`     | Planning            | Normalizes milestone syntax to pass `ah lint --check-tests`.              |
| `coherence-refinement.md`         | Planning / Spec     | Validates cross-document terminology and naming coherence.                |
| `research-review.md`              | Research            | Evaluates feature catalog completeness before specification handoff.      |
| `spec-generation.md`              | Spec (`new`)        | Multi-document specification generation pipeline.                         |
| `spec-prd.md`                     | Spec                | Product Requirements Document (PRD) authoring prompt.                     |
| `spec-architecture.md`            | Spec                | System Architecture and component topology spec prompt.                   |
| `spec-api.md`                     | Spec                | REST, CLI, and IPC interface specification prompt.                        |
| `persona-blind-test.md`           | Testing             | Simulation prompt executing black-box persona tests.                      |
| `repo-init.md`                    | Bootstrap           | Initial repository layout, manifests, and tooling setup prompt.           |
| `manager-opaque-mode.md`          | Orchestration       | Manager prompt operating in opaque loop execution mode.                   |
| `manager-transparent-mode.md`     | Orchestration       | Manager prompt operating in transparent/program mode.                     |
| `subagent-feature-discovery.md`   | Subagent Task       | Briefing prompt for child feature discovery subagents.                    |
| `subagent-plan-refinement.md`     | Subagent Task       | Briefing prompt for child plan refinement subagents.                      |
| `subagent-spec-refinement.md`     | Subagent Task       | Briefing prompt for child spec refinement subagents.                      |
| `subagent-milestone-execution.md` | Subagent Task       | Briefing prompt for child milestone execution subagents.                  |
| `fragments/loop-design.md`        | Prompt Fragment     | Shared fragment describing loop design principles.                        |
| `fragments/write-output.md`       | Prompt Fragment     | Shared fragment enforcing output file formatting standards.               |

---

## 10. Executable Orchestration Loops & Workflow Routers (`loops/` & `workflows/*.ts`)

Deterministic TypeScript engines driving automated workflows via the Generalized Workflow Engine (`ah exec`):

### CLI Workflow Routers (`workflows/*.ts`)

| Router Script            | Invoking CLI Command | Responsibilities                                                                                                                      |
| :----------------------- | :------------------- | :------------------------------------------------------------------------------------------------------------------------------------ |
| `workflows/implement.ts` | `ah implement`       | Normalizes CLI flags, selects loop driver (`rigid`, `smart`, `agentic`, `program`), resolves milestone range, and initiates campaign. |
| `workflows/research.ts`  | `ah research`        | Dispatches `new` (fan-out discovery) or `refine` (completeness loop) to selected loop engine.                                         |
| `workflows/spec.ts`      | `ah spec`            | Dispatches `new` (generation pipeline) or `refine` (external design review) to selected loop engine.                                  |
| `workflows/plan.ts`      | `ah plan`            | Dispatches `new` (plan authoring) or `refine` (coherence review) to selected loop engine.                                             |
| `workflows/design.ts`    | `ah design`          | Dispatches visual design exploration, review, and finalization passes.                                                                |

### Core Orchestration Engine (`loops/milestone-execution.ts`)

`loops/milestone-execution.ts` is the foundational execution pipeline powering milestone implementation:

- Spawns implementer session in isolated branch.
- Concurrently launches reviewer sessions across assigned lenses.
- Aggregates findings JSON and presents them to the supervisor session.
- Runs loop iterations until supervisor approves or iteration cap is reached.
- Executes `ah review milestone <ID> <FILE>` to enforce the completion gate.

### Outer-Loop Drivers by Mode

```
loops/
├── rigid/              # Deterministic state machine pipelines (lowest overhead)
│   ├── implement.ts    # Fixed implement -> review -> gate loop
│   ├── research.ts     # Fixed multi-service query fan-out
│   ├── spec-new.ts     # Fixed sequential spec generation pipeline
│   ├── spec-refine.ts  # Fixed round cadence external design review
│   ├── plan.ts         # Fixed plan generation pipeline
│   └── design.ts       # Fixed visual design iteration pipeline
│
├── smart/              # Rigid pipelines augmented with Manager judgment
│   ├── implement.ts    # Implementation loop with Manager decision points
│   ├── implement-decision.ts # Manager heartbeat evaluation logic
│   ├── spec-refine.ts  # Spec refinement with Manager lens rotation
│   ├── spec-consolidate.ts # Manager-directed consolidation pass
│   └── Review-Merge-Conflict.md # Guidance for resolving merge conflicts
│
├── agentic/            # Autonomous supervisor agent dynamically driving execution
│   ├── implement.ts    # Launches supervisor agent with CLI tools
│   ├── spec-refine.ts  # Agentic spec refinement campaign
│   └── design.ts       # Agentic design iteration campaign
│
└── program/            # Transparent Program Mode
    ├── implement.ts    # Prepares scaffold workspace, triggers UI build, and executes task-loop.mjs
    ├── workspace.ts    # Scaffolds .ah/program-authoring/ project structure (including src/ui/ SolidJS indicator templates and bundler config)
    └── artifact.ts     # Verifies, hashes, bundles (dist/ui.js), and caches authored program artifacts
```

### Shared Engine Utilities & Subcommands

| Script                                     | Responsibility                                                                              |
| :----------------------------------------- | :------------------------------------------------------------------------------------------ |
| `loops/ask.ts`                             | Queries chat services and local agents; handles thinking modes and timeouts.                |
| `loops/authoritative.ts`                   | Resolves and verifies authoritative inputs and prerequisite milestones.                     |
| `loops/design-targets.ts`                  | Configures target-specific guardrails and file paths for design campaigns.                  |
| `loops/gate.ts`                            | Verifies convergence gates (soundness, completeness, coherence, milestone verification).    |
| `loops/refinement.ts`                      | Generic round execution, ledger recording, and convergence checking for refinement loops.   |
| `loops/review-isolation.ts`                | Ensures independent reviewer sessions run in isolated branches without cross-contamination. |
| `loops/spawn-parentage.ts`                 | Tracks child session hierarchy, task IDs, and resource attribution.                         |
| `loops/utils.ts`                           | Shared string helpers, JSON parsing, file I/O, and CLI invocation wrappers.                 |
| `loops/subcommands/spec-apply-findings.ts` | Subcommand applying review findings to target specifications.                               |
| `loops/subcommands/spec-review-only.ts`    | Subcommand executing a single review round without mutating files.                          |
| `loops/subcommands/spec-status.ts`         | Subcommand rendering refinement ledger metrics.                                             |

---

## 11. Extensions & Bundles (`extensions/`)

Self-contained add-on bundles shipped with the standard library:

| Bundle Path                           | Contents                                                        | Purpose                                                                                                                                                                                                                                                                                                                                                                                                               |
| :------------------------------------ | :-------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `extensions/figma-wireframing/`       | `extra.toml`<br>`README.md`<br>`skills/figma-wireframing.md`    | Built-in Figma wireframing extension providing MCP server definitions, credential requirements, and skill instructions.                                                                                                                                                                                                                                                                                               |
| `extensions/spec-driven-development/` | `extension.toml`<br>`README.md`<br>`prompts/*.md`               | Built-in practice, enabled by default. Prompt fragments after each tier's base prompt and the `implementation` and `planning` role prompts: spec authority and spec-first changes, specs as target reality, spec and milestone separation, greppable milestone IDs, the research → spec → plan workflow, and the `guides/Spec-Driven-Development.md` reference. The milestone closure gate stays in the base prompts. |
| `extensions/feature-branches/`        | `extension.toml`<br>`README.md`<br>`prompts/branching-rules.md` | Built-in `branching-model` practice, disabled by default: one named feature branch per change, landing through review.                                                                                                                                                                                                                                                                                                |
| `extensions/agents-branch-workflow/`  | `extension.toml`<br>`README.md`<br>`prompts/branching-rules.md` | Built-in `branching-model` practice, disabled by default: repository-class mainlines, the `agents` branch, `agents-to-dev-<YYYY-MM-DD>` promotion and merge-commit-only landing, tested against the pinned policy snapshot in the repository's `fixtures/metacraft-branching-policy/`.                                                                                                                                |
| `extensions/reprobuild/`              | `extension.toml`<br>`README.md`<br>`prompts/build-rules.md`     | Built-in `build-tool` practice, disabled by default: environment, build and verification with `repro`.                                                                                                                                                                                                                                                                                                                |

---

## 12. Automated Vitest Test Suite (`tests/`)

`ah-lib` maintains comprehensive test coverage verifying loop drivers and utility contracts without mocking filesystem or process boundaries:

| Test File                               | Verified Invariant / Contract                                                              |
| :-------------------------------------- | :----------------------------------------------------------------------------------------- |
| `ask.test.ts`                           | Verifies query construction, timeout handling, and thinking level parameters for `ah ask`. |
| `consolidate-is-not-a-review.test.ts`   | Asserts that consolidation rounds do not record false review signals in ledgers.           |
| `discovery-sweep.test.ts`               | Validates multi-service fan-out and provider error recording in `Feature-Index.org`.       |
| `fan-out-parentage.test.ts`             | Verifies parent-child session relationships and task ID lineage.                           |
| `generation-pipelines.test.ts`          | Tests sequential document generation pipelines across spec and plan phases.                |
| `implement-loop.test.ts`                | Validates implementation loop state transitions, iteration caps, and retry handling.       |
| `ledger-path.test.ts`                   | Tests resolution and formatting of durable campaign ledger paths.                          |
| `milestone-review-isolation.test.ts`    | Asserts that reviewer sessions execute in clean, isolated working copies.                  |
| `plan-pipeline.test.ts`                 | Validates plan parsing, milestone order extraction, and dependency checking.               |
| `program-authoring.test.ts`             | Tests scaffolding of `.ah/program-authoring/` and program artifact hash verification.      |
| `refinement-apply-guard.test.ts`        | Verifies that unapproved findings cannot mutate specification source files.                |
| `refinement-domains.test.ts`            | Validates multi-domain refinement support across spec, plan, and research.                 |
| `refinement-isolation.test.ts`          | Asserts that reviewers in refinement campaigns cannot observe peer findings.               |
| `refinement-off-topic.test.ts`          | Verifies filtering and rejection of off-topic reviewer comments.                           |
| `refinement-roster.test.ts`             | Tests rotation and scheduling of reviewer lenses across rounds.                            |
| `refinement-round.test.ts`              | Validates ledger property recording (`:reviewers:`, `:checkpoint_commit:`).                |
| `refinement-unreadable-verdict.test.ts` | Tests graceful fallback when reviewer output cannot be parsed as valid JSON.               |
| `review-harness-front-matter.test.ts`   | Asserts that all review persona markdown files contain valid front-matter.                 |
| `rigid-loop-stop-and-resume.test.ts`    | Validates clean suspension and resumption of rigid loops from durable ledgers.             |
| `session-completion.test.ts`            | Tests session exit code handling, output capture, and completion notification.             |
| `session-double.ts`                     | Test double fixture providing controlled mock LLM responses for Vitest runs.               |
| `supervisor-launch.test.ts`             | Validates supervisor session parameterization, prompt assembly, and tool gating.           |

---

## 13. World Data (`world-data/`)

Data files describing the world outside Agent Harbor, updated independently of
Agent Harbor releases (AHLIB-AREQ1). Each file names its schema and schema
version, and every fact carries its `as-of` date and `source`; Agent Harbor
refuses and reports a schema version it does not read. The contract is
[`ah-lib-overview.md` § 5](ah-lib-overview.md#5-world-data-world-data).

| File Path                              | Schema            | Purpose & Contract                                                                                                                                                                                                                                                                   |
| :------------------------------------- | :---------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `world-data/providers/<provider>.toml` | `provider-models` | One upstream LLM provider's current models with their prices, the models filling each model tier (`fast`, `balanced`, `strongest`) in order of preference, and the catalog's refresh interval. Read by the Shared Agent Configuration's model-tier resolver and the freshness check. |
