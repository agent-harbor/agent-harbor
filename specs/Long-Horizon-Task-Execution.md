---
title: Long-Horizon Task Execution
status: Draft
last_updated: 2026-10-12
---

# Long-Horizon Task Execution

## Summary

Long-Horizon Task Execution enables Agent Harbor to autonomously drive multi-milestone development plans over extended periods (hours to days) with minimal human intervention. The system combines process diagnostics for anti-halting, multi-agent code review, external research integration, and supervisor-driven orchestration to ensure agents complete complex tasks successfully.

This specification defines the architecture and behaviors for:

1. **Manager Agent** (evolved from Start-Up Agent): A meta-agent that analyzes incoming tasks, queries the Semantic Index and Agent Memory, and selects the appropriate execution strategy (one-off, planning, research, or custom loop). See [Manager-Agent.md](Manager-Agent.md) for the full specification.
2. **Task/Session Model**: Tasks are the primary user-facing entity; each task may spawn multiple agent sessions across loop iterations.
3. **Anti-Halting Detection and Mitigation**: Automatically detect stuck or hanging commands, provide diagnostic feedback, and enable agents to interact with backgrounded processes waiting for input. See [Agent-Anti-Halting.md](Agent-Anti-Halting.md).
4. **Manager Agent Orchestration**: Drive milestone completion by coordinating implementation agents, reviewers, and researchers.
5. **Automated Code Review**: Deploy specialized review agents at milestone boundaries to validate quality, security, and correctness.
6. **Research Integration**: Leverage external AI agents and web search to overcome blocking difficulties.
7. **Session Forking for Research Injection**: Use [Agent Time-Travel](Agent-Time-Travel.md) to inject research findings at optimal points.
8. **Human Feedback Integration**: Asynchronous feedback mechanism allowing agents to request user input without blocking execution.

## Goals

- Enable agents to work autonomously on multi-day development tasks defined in [`.milestones.org`](../ah-lib/specs/Milestones-Files.md) files.
- Detect and recover from execution halts (deadlocks, interactive prompts, infinite loops, network timeouts).
- Ensure code quality through multi-perspective automated review before milestone completion.
- Integrate external research capabilities when implementation agents face difficulties.
- Maintain full auditability and reproducibility via [Agent Time-Travel](Agent-Time-Travel.md) and [Session Recording](ah-agent-record.md).

## Non-Goals

- Replacing human judgment on architectural decisions or product direction.
- Fully automated deployment to production without human approval.
- Infinite autonomous operation without periodic human checkpoints.

## Architectural Layers

Long-Horizon Task Execution is built on two distinct architectural layers with clear separation of concerns:

### Agent Harbor Platform (Rust)

The Agent Harbor API provides **general-purpose features** for agentic coding. It is a fixed-function platform that offers stable primitives:

- **Tasks**: The user's unit of work. A task captures what the user wants to achieve, whether large (multi-day refactoring) or small (single bug fix). Tasks track: prompt, workspace path, status, and timestamps. Tasks are agnostic to execution strategy—they simply represent user intent.

- **Sessions**: Individual agent runs that make incremental progress toward the task goal. Sessions are bounded by the agent's context window and execution time. Multiple sessions can belong to a single task.

- **Feedback**: Asynchronous human feedback mechanism. Feedback requests belong to tasks (not sessions) because the user's interaction is with their task, not with implementation details of individual agent runs.

The Rust layer provides these primitives through the REST API and persists them in SQLite. It does **not** contain loop-specific concepts like iteration counts, execution strategies, or phase tracking.

### TypeScript Loop Driver (Orchestration)

> **Superseded (2026-10-10).** The in-server loop driver — the
> `taskExecutor.engine: "agent-harbor"` engine, which runs
> `packages/loop-driver` inside the REST server process — is superseded.
> What it did lives in the workflow commands (`ah implement`, `ah plan`,
> `ah spec`, `ah research`, `ah review`) and the `ah-lib` workflow library
> (`ah-lib/workflows/`, `ah-lib/loops/`), which drive the same REST and SDK
> surface from outside the server. It is not ported to executors: a hosted
> deployment refuses the engine with `400`
> ([Hosted-Tenant-Isolation.md §Engines](Hosted-Tenant-Isolation.md#engines)),
> because it would run a tenant's orchestration on the hosted server. Local
> deployments still accept it — `ah task`'s loop-driver request and
> `ah plan refine`'s effective engine still select it — and removing it
> there is a separate decision. To a hosted server, `ah task` and `ah plan new`
> send `manager-harness` instead (☐; [CLI/task.md](CLI/task.md#ah-task)). The rest of this section describes that engine
> as built.

The TypeScript layer is **higher-level execution logic** that orchestrates agent sessions using the Agent Harbor platform. It can be modified freely for each task:

- **Start-Up Agent**: Analyzes the incoming task and selects an execution strategy (ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, or SPEC_WRITING). For custom strategies, it can modify the loop driver implementation itself.

- **Loop State**: Strategy-specific state (current iteration, phase, custom configuration) is managed by the TypeScript code in **files**, not in the database. The loop driver is given a directory (typically `.ah/loop-state/`) where it can write:
  - `loop-config.json`: Strategy selection and custom loop configuration
  - `loop-state.json`: Current iteration, phase, and progress markers
  - Custom files for strategy-specific needs

- **One live campaign per in-place working copy** (☐): the loop state, the backlog and the context files under `.ah/` belong to the working copy, not to the task. So a loop-driven task that would work in place in the working copy of another live loop-driven task is refused, and the refusal names that task. The check and the start of the task are one atomic step, also when different servers run the two tasks, so two tasks started at the same moment can't both pass. A campaign that has to run beside another takes an isolated, worktree or copy-on-write working copy, which has its own `.ah/`. Several sessions of one campaign, such as concurrent in-place reviewers, are not affected. _Design choice, 2026-12-23._

- **Flexibility**: Since the TypeScript layer can be customized per task, the JSON/filesystem approach offers full flexibility. Different execution strategies can maintain different state shapes without schema changes.

### Layer Separation Rationale

```
┌─────────────────────────────────────────────────────────────────────────┐
│  TypeScript Loop Driver                                                  │
│  • Execution strategies (ONE-OFF, PLANNING, RESEARCH, CUSTOM, etc.)      │
│  • Loop state in files (.ah/loop-state/*.json)                           │
│  • Customizable per task by Start-Up Agent                               │
│  • Orchestrates sessions via Agent Harbor API                            │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                          REST API / ACP calls
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  Agent Harbor Platform (Rust)                                            │
│  • Tasks (user's unit of work)                                           │
│  • Sessions (individual agent runs)                                      │
│  • Feedback (task-centric human input)                                   │
│  • Snapshots, recordings, multiplexer integration                        │
│  • SQLite persistence (general-purpose entities only)                    │
└─────────────────────────────────────────────────────────────────────────┘
```

This separation ensures:

1. **Platform stability**: The Rust layer provides stable, general-purpose primitives that don't change with execution strategies.
2. **Strategy flexibility**: New execution strategies can be added without database migrations.
3. **Per-task customization**: The Start-Up Agent can tailor the loop driver for specific task patterns.
4. **Clean abstractions**: The database stores what the user cares about (tasks, feedback) without leaking implementation details.

## Task and Session Model

In long-horizon execution, **Tasks** and **Sessions** are distinct entities stored in the Agent Harbor database:

- **Task**: The user's unit of work—something the user wants to achieve. Tasks are general-purpose and strategy-agnostic. The database stores:
  - `id`: Unique task identifier
  - `prompt`: User's original request
  - `workspace_path`: Path to the task's working directory
  - `status`: Current state (pending, running, paused, completed, failed, cancelled)
  - `created_at`, `updated_at`: Timestamps

- **Session**: A single agent execution that contributes to task progress. Sessions are bounded by agent context windows and execution time. The database stores:
  - `id`: Unique session identifier
  - `task_id`: Reference to parent task (sessions belong to tasks)
  - Agent configuration, runtime configuration
  - Status, timestamps, log paths

**Important**: Loop-specific state (execution strategy, iteration count, phase, custom configuration) is **not** stored in the database. This state is managed by the TypeScript loop driver in files (see [Architectural Layers](#architectural-layers)). This separation keeps the database schema general-purpose while allowing unlimited flexibility in execution strategies.

### Session Graph Topology

Sessions within a task form a **directed acyclic graph (DAG)**, not a simple tree:

- **Branching**: When the loop driver launches reviewer sessions from an implementation session, each reviewer is a child of the implementation session. The `parent_session_ids` field on the child session references the parent(s).
- **Merging**: When the supervisor session is launched to merge implementation + review outputs, it has multiple parent sessions. The `parent_session_ids` field (plural) captures all parents, enabling the UI to display merge relationships.
- **Compaction continuations**: When an agent's context window fills and the session is compacted, a new session continues from where the previous one left off. This is tracked via `continues_from` (distinct from `parent_session_ids`) and `compaction_prompt` (the starting prompt injected into the continuation to reconstruct context). The UI groups compaction segments together but keeps them individually navigable so users can inspect the compaction boundary — what context was carried forward and what was dropped.
- **Parallel roots**: When multiple agents are tasked with the same work, they branch from the beginning, creating multiple root sessions with no parents.

The WebUI [Session Navigator](WebUI-PRD.md) displays this graph structure, grouped by session role, so users can navigate between all sessions in a task. See the Session Breadcrumbs section in the WebUI PRD for the full UI specification.

### Session Roles (Loop Driver Concept)

The loop driver assigns roles to sessions it creates. These roles are conceptual tags managed by the TypeScript layer, not database fields:

| Role             | Description                                                  |
| ---------------- | ------------------------------------------------------------ |
| `startup_agent`  | Meta-agent that analyzes task and selects execution strategy |
| `planning`       | Creates plan.org file for planning strategy                  |
| `research`       | Conducts web research for novel tasks                        |
| `implementation` | Primary coding agent executing milestone work                |
| `auditor`        | Detects abandonment and selects reviewers                    |
| `reviewer`       | Specialized review agent (security, test integrity, etc.)    |
| `supervisor`     | Merges fixes, verifies integrity, decides next step          |

### Research & Feature Discovery

When the Manager Agent recognizes a task as a request to build a new project (e.g., "Build me a clone of product P with features X, Y, Z"), it selects the SPEC_WRITING strategy and initiates a structured research-first workflow. The goal is to discover all features the project needs and organize them into a navigable **Feature Catalog** before planning implementation milestones.

The phases below map onto the [`ah research`](CLI.md#ah-research-feature-discovery-lifecycle) command surface: Phases 1–2 are the rigid `ah research new` fan-out; Phase 3 is the agentic `ah research refine` campaign (mirroring `ah spec refine`), which reuses the `ah implement --loop` runtime, named bundles, and workspace isolation modes, and is resumable via its coverage ledger.

#### The first mockup: concurrent with Phase 1, ahead of Phase 4

The phases are numbered by what they produce, not strictly by when they run.
When the request is for a product a user will look at, the **first mockup runs
concurrently with Phase 1** and is put to the user **ahead of Phase 4**
([Design-First-Product-Development.md](Design-First-Product-Development.md)
§ "Why the mockup comes first"): research narrows a space of possibilities, a
mockup tests whether the space is the right one, and the earliest test of the
premise beats the most thorough elaboration of it.

1. **With Phase 1, not after it.** The research facets and one first-mockup
   session start together. The mockup is throwaway HTML of the product's
   primary screen, drawn from the description alone, and it is raised as a
   feedback request ("is this what you had in mind?", the rendered page as a
   `url` attachment) the moment it exists — while the research is still
   running.
2. **Before Phase 4.** The catalog is put to the user for prioritization only
   after the mockup question has been asked, so the user meets the cheap test
   of the premise before the elaborate one.
3. **Answers prune research.** While the mockup question (or any later
   question) is pending, research may continue speculatively on every answer
   it might receive and be pruned by the reply (Design-First § "Speculative
   research, pruned by answers").
4. **A premise the user rejects stops the pipeline** before planning: no plan is
   written until a new mockup re-establishes it.
5. **The Storybook mockups of later milestones stay.** Phase 5 still plans an
   early milestone that stands up the durable design workspace (below); its
   first stories reproduce the agreed mockup. Amending the order moves the
   _first_ mockup forward; it does not remove the ones later milestones build.

`ah exec design-first "<description>"` runs this order end to end
(`ah-lib/loops/rigid/design-first.ts`): Phase 1 facets and the first mockup
concurrently, the mockup question, Phase 4 prioritization, then a Phase 5 plan
that is refused unless it carries the design workspace.

#### Phase 1: Broad Feature Discovery

The research phase begins with broad discovery. The Manager Agent:

1. Launches multiple `ah research` commands in parallel, targeting different facets of the requested project type. Discovery defaults to **deep-research** modality, and each facet may run against a browser chat service or a **local agent** fed the same prompt and told to use web research:
   - Market research: "What are the standard features of [project type]?"
   - Technical research: "What are the technical components needed for [project type]?"
   - Competitive analysis: "What features do the top 5 [project type] products offer?"
   - User expectations: "What do users expect from a modern [project type]?"

2. Research results are collected and deduplicated. Each distinct feature identified becomes a small org-mode file in the project's feature directory (`specs/<Project>/features/`).

3. Initial feature files contain: name, brief description, and rough dependency hints from the research output.

#### Phase 2: Feature Elaboration

For each discovered feature, the system launches targeted research:

1. `ah research` or `ah ask` commands investigate each feature in detail:
   - What sub-features does it require?
   - What are the acceptance criteria?
   - What technical approaches are standard?
   - What are the edge cases and failure modes?

2. Feature files are updated with detailed descriptions, acceptance criteria checklists, and refined dependency links.

3. New features may be discovered during elaboration — they are added to the map.

#### Phase 3: Coherence & Completeness Refinement

Feature discovery is the research analogue of spec refinement: it takes a
brief description to a catalog that independent critics judge **complete and
coherent**. It therefore follows the same methodology and the same convergence
discipline as [Spec-Writing.md §Specification Refinement Methodology](Spec-Writing.md#specification-refinement-methodology)
— completeness is the research analogue of soundness, and "the model stopped
suggesting features" is **not** completeness any more than "the reviewer went
quiet" is soundness. This phase is agentic (convergence is a judgment), calling
rigid tools for each mechanical step:

1. The feature catalog is packed via [`ah bundle`](CLI.md#ah-bundle) (a named
   bundle, replacing the ad-hoc `just repomix-specs` target).

2. The bundle is reviewed by **≥2 independent angles in isolation** — the
   discovery facets (MARKET / TECHNICAL / COMPETITIVE / USER_EXPECTATIONS) are a
   built-in **multi-modal sweep**; each runs in an isolated session (a browser
   no-memory conversation, `ah ask --private`, or a fresh local-agent session)
   in a chosen modality (deep-research | deep-think | plain ask), blind to the
   others, and is asked to:
   - Name feature/coverage gaps a real user would expect (per its facet)
   - Identify contradictions between feature descriptions
   - Find missing or circular dependencies
   - Flag unrealistic complexity estimates
   - Identify features that should be merged or split

3. A **completeness critic** then asks the orthogonal question: _what modality,
   competitor, or user segment did we not explore?_ Its output seeds the next
   sweep.

4. **Consolidation is a counterweight, not an afterthought**: dedup/merge/split,
   resolve contradictions, and treat a newly-introduced catalog contradiction as
   a **regression** — not net progress. Additive-only expansion drifts into
   incoherence faster than it closes gaps.

5. A **coverage ledger** records per round: angles run, genuinely-new features
   added, contradictions introduced, and rounds since the last new feature. The
   catalog is `converged` only under the gate below — never on iteration count.
   `Feature-Index.org` is regenerated each round as the dependency-graph snapshot.

**Completeness gate** (mirrors the refinement convergence gate): the catalog is
complete only when ≥2 independent angles surface **no genuinely-new feature or
coverage gap**, the last round introduced **zero new contradictions**, the
completeness critic is **empty**, the catalog has **survived ≥2 independent
re-sweeps**, and **≥1 round in the catalog's history added a genuinely-new
feature**. This replaces the former "repeat until coherent, 3-5 iterations."

That last condition is the one that separates a complete catalog from an inert
sweep. A campaign whose every round added nothing looks identical to a converged
one on the first four signals, and the likelier explanation for a catalog that
never grew is a sweep, triage or apply step that is not working. It is the same
clause as [Spec-Writing](Spec-Writing.md#convergence-defined) clause 5, because
it is the same gate reading a differently-labelled ledger.

#### Phase 4: User Review & Prioritization

Phase 4 follows the first-mockup question (see "The first mockup" above): the
user is never asked to prioritize a catalog before being asked whether the
product it describes is the one they meant.

The refined feature catalog is presented to the user via the Agent Harbor WebUI:

1. The **Feature Catalog View** shows an interactive dependency graph where each node represents a feature.
2. Users can:
   - Browse the graph visually, seeing how features depend on each other
   - Click features to see full descriptions and acceptance criteria
   - Assign priorities: Critical, High, Medium, Low, or Deferred
   - Provide feedback on individual features (modify descriptions, add criteria, split/merge)
3. Priority changes and feedback are persisted to the feature files and propagated through the feedback mechanism.

#### Phase 5: Feature Catalog → Milestone Planning

Once the user has reviewed and prioritized the feature catalog:

1. Features are grouped into milestones based on:
   - Dependency ordering (features that unblock others come first)
   - Priority level (critical/high features in early milestones)
   - Complexity estimates (balance workload across milestones)
   - Standard practices (environment setup, CI, and dependency milestones first)

2. For UI-heavy projects, early milestones stand up a durable design workspace —
   Storybook, the IsoNim editor, or an equivalent component-isolation environment,
   following the project's own stack. This is the _second_ stage of
   [Design-First-Product-Development.md](Design-First-Product-Development.md):
   early questions are asked with throwaway HTML through the feedback mechanism,
   concurrently with Phase 1 (see "The first mockup" above), and the workspace is
   built once the designs are mostly clear, its first stories reproducing the
   agreed mockup:
   - Mockups are implemented as stories with hardcoded ViewModel state
   - These stories naturally evolve into production code (View components)
   - User feedback on mockups is collected via the feedback mechanism

3. The mapping is performed by `ah ask --deep-think` with the full feature catalog as context, or by `ah feature-catalog to-milestones`.

4. Generated milestone files reference their source features via a `:features:` property.

5. Acceptance criteria from feature files become verification entries in milestone files.

See [Feature-Catalog.md](../ah-lib/specs/Feature-Catalog.md) for the complete feature catalog format specification.

#### Research & Feature Discovery Prompts

The following prompts are used by the loop driver during the research and feature discovery phases. Like the auditor, reviewer, and supervisor prompts, they are structured for LLM API cache efficiency — static framework content first, task-specific content last.

##### Broad Feature Discovery Prompt (Phase 1)

Used with `ah research --all --deep-think`. Launched once per facet (market, technical, competitive, user expectations).

````text
# ═══════════════════════════════════════════════════════════════════════════════
# STATIC SECTION (cached across research sessions)
# ═══════════════════════════════════════════════════════════════════════════════

You are a senior product researcher for Agent Harbor's automated project planning system.

## Your Role

You are conducting feature discovery for a new software project. Your goal is to produce
a comprehensive list of features that a project of the requested type would need.

## Output Format

Produce a structured feature list in the following format. Each feature must have:
- A short, unique kebab-case identifier (e.g., `real-time-collaboration`)
- A concise display name (max 50 characters, e.g., "Real-Time Collaboration")
- A short description (max 280 characters — one paragraph summarizing what and why)
- A complexity estimate: trivial, low, medium, high, or very_high
- A list of dependency identifiers (other features that must exist first)
- 5-10 acceptance criteria (max 120 characters each, must be objectively testable)

Write your output as a YAML document:

```yaml
features:
  - id: user-authentication
    name: "User Authentication"
    description: "Sign up, login, OAuth providers, password reset, session management"
    complexity: medium
    depends_on: []
    acceptance_criteria:
      - "Users can register with email/password"
      - "OAuth login with Google and GitHub"
      - "Password reset via email"
      - "Session tokens with expiry and refresh"
  - id: ...
````

## Guidelines

- Be EXHAUSTIVE — include every feature a production-grade product of this type needs
- Include infrastructure features (CI/CD, monitoring, deployment) not just user-facing ones
- Include "table stakes" features that users expect from any modern product in this category
- Group related sub-features under a single feature entry when they are tightly coupled
- Dependencies should only reference features in your own list
- Complexity estimates should reflect implementation effort, not conceptual difficulty
- Acceptance criteria must be objectively verifiable (testable)

## Research Facet

You are researching the following facet:

${research_facet}

Possible facets:

- MARKET: Standard features expected by the market for this product type
- TECHNICAL: Technical components and infrastructure required
- COMPETITIVE: Features offered by top 5 competing products
- USER_EXPECTATIONS: What users expect from a modern product of this type

# ═══════════════════════════════════════════════════════════════════════════════

# TASK-SPECIFIC SECTION (not cached, varies per session)

# ═══════════════════════════════════════════════════════════════════════════════

## Project Request

The user wants to build: ${task_prompt}

## Additional Context

${repo_context}

````

**Variables:**

- `${research_facet}`: One of MARKET, TECHNICAL, COMPETITIVE, USER_EXPECTATIONS
- `${task_prompt}`: The user's original task description
- `${repo_context}`: Repository structure summary (if existing repo)

##### Feature Elaboration Prompt (Phase 2)

Used with `ah ask --think` or `ah research`. Launched per feature or per batch of related features.

```text
You are elaborating a feature for an automated project planning system.

## Feature to Elaborate

${feature_yaml}

## Project Context

This feature is part of: ${project_description}

## Existing Features in the Map

${existing_features_summary}

## Your Task

1. Expand the description to 2-3 paragraphs covering:
   - What this feature does from the user's perspective
   - Key technical considerations for implementation
   - How it interacts with dependent features

2. Refine the acceptance criteria:
   - Ensure each criterion is objectively testable
   - Add criteria for edge cases and error handling
   - Aim for 5-10 criteria total

3. Identify any MISSING dependencies:
   - Does this feature implicitly require another feature not listed in depends_on?
   - Does it require infrastructure (e.g., database, message queue) not yet in the map?

4. Identify any NEW features that should be added to the map:
   - Sub-features that are complex enough to warrant their own entry
   - Infrastructure features discovered during elaboration

5. Refine the complexity estimate based on your deeper analysis.

## Output Format

Produce updated YAML for this feature, plus a list of suggested new features:

```yaml
updated_feature:
  id: ${feature_id}
  name: "..."
  description: |
    Expanded description...
  complexity: medium
  depends_on: [dep1, dep2, ...]
  acceptance_criteria:
    - "..."

new_features:
  - id: new-feature-id
    name: "..."
    description: "..."
    complexity: medium
    depends_on: [...]
    acceptance_criteria:
      - "..."

missing_dependencies:
  - "Feature X implicitly requires Feature Y because..."
````

````

##### Coherence Refinement Prompt (Phase 3)

Used with `ah ask --deep-think` or `ah ask --xthink`. The full feature catalog is bundled via repomix and provided as context.

```text
You are a senior systems architect reviewing a Feature Catalog for consistency
and completeness. The Feature Catalog is a collection of feature files for a
software project. Your job is to find and report problems.

## Feature Catalog Contents

${repomix_bundle}

## Review Checklist

Analyze the feature catalog and produce a structured report covering:

### 1. Contradictions
Find cases where two features describe conflicting approaches, incompatible
assumptions, or redundant functionality. For each:
- Which features conflict
- What the contradiction is
- Recommended resolution (merge, split, or reconcile)

### 2. Missing Dependencies
Find features that implicitly require another feature but don't list it
in their depends_on field. For each:
- The feature with the missing dependency
- The dependency that should be added
- Why it's required

### 3. Circular Dependencies
Identify any dependency cycles. For each cycle:
- The chain of features forming the cycle
- Recommended break point

### 4. Unrealistic Estimates
Flag features whose complexity estimate seems wrong given their
acceptance criteria and dependencies. For each:
- The feature
- Current estimate
- Suggested estimate
- Reasoning

### 5. Missing Features
Identify capabilities that a production-grade ${project_type} would need
but are absent from the map. For each:
- Feature name and description
- Where it fits in the dependency graph
- Estimated complexity

### 6. Merge/Split Recommendations
Features that are too granular (should merge) or too broad (should split).

## Output Format

Produce a YAML report:

```yaml
contradictions:
  - features: [feature-a, feature-b]
    issue: "..."
    resolution: "..."

missing_dependencies:
  - feature: feature-x
    missing_dep: feature-y
    reason: "..."

circular_dependencies:
  - cycle: [feature-a, feature-b, feature-c, feature-a]
    break_at: feature-b

unrealistic_estimates:
  - feature: feature-x
    current: medium
    suggested: very_high
    reason: "..."

missing_features:
  - id: suggested-feature
    name: "..."
    description: "..."
    depends_on: [...]
    complexity: medium

merge_split:
  - action: merge
    features: [feature-a, feature-b]
    reason: "..."
  - action: split
    feature: feature-x
    into: [sub-a, sub-b]
    reason: "..."
````

````

**Variables:**

- `${repomix_bundle}`: Full contents of all feature files bundled via repomix
- `${project_type}`: The type of project being built (e.g., "design tool", "e-commerce platform")

##### Milestone Planning Prompt (Phase 5)

Used with `ah ask --deep-think` after the feature catalog is finalized and prioritized.

```text
You are a senior engineering manager creating a milestone-based development
plan from a prioritized Feature Catalog.

## Feature Catalog

${repomix_bundle}

## Milestone File Format

Milestones must follow the Agent Harbor .milestones.org format. Key rules:
- Each milestone has deliverables, verification criteria, and dependencies
- Verification criteria must be automated tests (unit, integration, or E2E)
- Milestones should be completable in 1-2 days of agent time
- Each milestone must produce a testable, working increment

## Planning Guidelines

1. **M0: Development Environment** — Always first. Setup: dependencies,
   build system, CI, linting, test framework. Verification: `just build`
   and `just test` pass.

2. **Early UI Milestones** (for UI-heavy projects): Create component-isolation
   stories with hardcoded ViewModel state. These become production
   scaffolding. Verification: the workspace's own build or snapshot command
   passes (`just storybook-build` in this repository).

3. **Dependency Order**: Features with no dependencies → features that
   unblock the most other features → leaf features.

4. **Priority Respect**: Critical features before High before Medium.
   Deferred features are omitted from the initial plan.

5. **Balanced Milestones**: Each milestone should have 3-7 deliverables.
   Don't overload a single milestone.

6. **Integration Milestones**: After every 3-4 feature milestones, add
   an integration milestone that verifies cross-feature behavior.

## User Priorities

Features are prioritized as follows (from the Feature Catalog):
- Critical (must-have for MVP): ${critical_features}
- High (important for first release): ${high_features}
- Medium (expected, can defer): ${medium_features}
- Low (nice to have): ${low_features}
- Deferred (explicitly excluded): ${deferred_features}

## Output Format

Produce an Org-mode milestone file following the format in Milestones-Files.md.
Each milestone must reference the features it implements:

```org
** M1: Environment Setup & Core Infrastructure
:PROPERTIES:
:status: planned
:depends_on:
:features: user-authentication canvas-engine
:END:
*** Deliverables
- [ ] Project scaffolding with build system
- [ ] CI pipeline with lint + test + build
*** Verification
- test_name: test_build_passes
  file: (pending)
  description: Project builds without errors
  status: pending
````

Include at least M0 through M6 (or more for large projects).
Reference feature IDs in the `:features:` property.

```

**Variables:**

- `${repomix_bundle}`: Full feature catalog contents
- `${critical_features}`, `${high_features}`, etc.: Comma-separated feature names grouped by priority

### Task Lifecycle

```

┌─────────────────────────────────────────────────────────────────┐
│ Task Created (status: queued) │
│ └─> Start-Up Agent session launched │
│ └─> Strategy selected (one-off, planning, research, custom)│
└─────────────────────────────────────────────────────────────────┘
│
▼
┌─────────────────────────────────────────────────────────────────┐
│ Task Running (status: running) │
│ └─> Loop iterations execute │
│ ├─> Iteration 1: impl → coord → reviews → supervisor │
│ ├─> Iteration 2: impl → coord → reviews → supervisor │
│ └─> ... │
└─────────────────────────────────────────────────────────────────┘
│
▼
┌─────────────────────────────────────────────────────────────────┐
│ Task Complete (status: completed | failed | cancelled) │
│ └─> All sessions archived │
│ └─> Final milestone file reflects completion │
└─────────────────────────────────────────────────────────────────┘

````

## Architecture Overview

```text
                         +-------------+
                         | User Prompt |
                         +------+------+
                                |
                    +-----------v-----------+
                    |    Start-Up Agent     |
                    | (Strategy Selection)  |
                    +-----------+-----------+
                                |
           +--------------------+--------------------+
           |                    |                    |

+--------v--------+ +--------v--------+ +--------v--------+
| ONE-OFF | | PLANNING | | RESEARCH |
| (Direct exec) | | (Create status) | | (Web search |
+-----------------+ +--------+--------+ | then plan) |
| +--------+--------+
| |
+-----------v--------------------v--------+
| Development Plan |
| (.milestones.org) |
+-------------------+---------------------+
|
+-------------------v---------------------+
| Main Execution Loop |
| ┌──────────────────────────────────┐ |
| │ Implementation → Auditor → │ |
| │ Reviews → Supervisor (iterate) │ |
| └──────────────────────────────────┘ |
+-------------------+---------------------+
|
+-------------------------------+-------------------------------+
| | |
+-------v-------+ +-------v-------+ +-------v-------+
| Implementation| | Code Review | | Research |
| Agent | | Agents | | Agent |
+-------+-------+ +-------+-------+ +-------+-------+
| | |
(Localized Anti- (Fixes & Reports) (Forks Session)
Halting Measures)

````

### Component Relationships

- **Start-Up Agent**: A meta-agent launched first when a task is created. It analyzes the user's prompt and selects the appropriate execution strategy. It can also modify the loop driver implementation for task-specific iteration patterns.
- **Manager Agent**: A stateless orchestrator that wakes up to evaluate the state of the workspace (original changes + review improvements). It decides whether to merge changes and trigger the next phase (continue milestone, next milestone, or new reviews), then terminates.
- **Implementation Agent**: The primary coding agent (e.g., Claude Code, Codex) executing milestone tasks.
- **Code Review Agents**: Specialized agents launched in isolated workspaces via the REST API (or `ah acp` for local execution). They validate quality and **proactively fix** confirmed issues (e.g., by reproducing bugs in tests and fixing them) before reporting back.
- **Research Agent**: Activated if the implementation agent is detected to have abandoned goals due to technical difficulties. It uses web search to find solutions and forks the session from the point of divergence.
- **Anti-Halting Measures**: A set of localized measures that ensure agents (implementation, review, etc.) do not get stuck, transparent to the supervisor.

## Execution Strategies

The Start-Up Agent selects one of five execution strategies based on task analysis:

### ONE-OFF Strategy

For simple tasks that can be completed in a single session without iteration. This includes both coding tasks and conversational Q&A.

**Characteristics:**

- No plan.org file created
- Single session
- Direct completion or failure
- No review loop (optional single review pass for coding tasks)

**Sub-types:**

| Sub-type      | Description                      | Detection                                                 |
| ------------- | -------------------------------- | --------------------------------------------------------- |
| Simple coding | Small, well-defined code changes | Imperative request: "Add...", "Fix...", "Update..."       |
| Conversation  | Questions about the codebase     | Interrogative: "How does...", "Where is...", "What is..." |

**Example tasks (coding):**

- "Add a logout button to the navbar"
- "Fix the typo in README.md"
- "Update the version number in package.json"

**Example tasks (conversation):**

- "How does the authentication flow work?"
- "Where are the database migrations defined?"
- "What's the purpose of the AgentHarborFS module?"
- "Explain the architecture of the REST API"

### PLANNING Strategy (the planning **workflow**)

For complex tasks requiring structured development with milestones and iterative execution.

> **Level disambiguation.** "PLANNING" names a **task-level workflow** here — the
> outer orchestration for novel/complex/from-scratch projects that intermixes the
> phases _preliminary research → initial planning → implementation & refinement →
> (optionally) deploying_ and is driven by the `ah research`, `ah plan`,
> `ah implement`, and `ah review` commands. This is a **different, higher level**
> than the `ah implement` **milestone-execution engine** (the per-milestone loop
> the loop driver runs, historically also selected with the `--strategy PLANNING`
> token). Where this document says "planning **workflow**" it means the task
> level; where it says "the `ah implement` execution engine" or
> "milestone-execution loop" it means level 2. See
> [Execution Levels and the Rigid↔Dynamic Spectrum](#execution-levels-and-the-rigiddynamic-spectrum)
> for the full framing. The code-level strategy token is unchanged; only the prose
> is clarified so a reader is never confused about which level is meant.

**Characteristics:**

- Creates a plan.org file with milestones, deliverables, and verification criteria
- Full loop execution (implementation → auditor → reviews → supervisor) via the
  `ah implement` milestone-execution engine
- Multiple iterations until all milestones complete
- Progress tracked via milestone file updates

**Example tasks:**

- "Implement user authentication with JWT and social login"
- "Add a real-time notification system"
- "Refactor the database layer to support multiple backends"

#### Iterative-Planning composition

When the Manager Agent selects the PLANNING strategy and the task
requests milestone-file generation, the planning step is implemented
by the `ah plan` workflow described in
[Iterative-Planning.md](Iterative-Planning.md). Architecturally the
generation surface `ah plan new` is a _prompt generator_: it substitutes
a goal and an iterations setting (`auto`, `1`, or `N`) into the
outer-agent prompt template and launches a single agent invocation against
the standard task contract. The agent runs the discovery → draft → review
→ fix flow itself using its built-in Read / Edit / Write / Bash / Task
tools and decides when to stop iterating; no special REST mode is
involved. Driving an _existing_ plan to its coherence gate is the job of
`ah plan refine`, which — like `ah spec refine` / `ah research refine` —
reuses the `ah implement --loop agentic` campaign runtime. (The
`--iterations` knob is the backward-compatible shorthand: `1` == `new`
only, `auto` == generate then refine to the gate, `N` == `--rounds N`.)
The produced milestone file then feeds a subsequent
PLANNING-strategy execution session that implements the milestones.
See
[Iterative-Planning.milestones.org](../milestones/Iterative-Planning.milestones.org)
for the implementation campaign and the
[Iterative Planning Pattern Guide](../ah-lib/guides/Iterative-Planning-Pattern.md)
for design rationale.

The literal string `mode = "iterative-planning"` is mentioned here
only for cross-reference with the historical milestone file (IP-M5
shipped a REST `mode` discriminator that was subsequently retired in
the architecture revision; see Iterative-Planning-Decisions.md D1).

### RESEARCH Strategy

For novel tasks requiring domain research before planning.

**Characteristics:**

- Research session conducts web search first
- Synthesizes findings into a research report
- Transitions to PLANNING with research context injected
- Useful for unfamiliar technologies or complex integrations

**Example tasks:**

- "Build a real-time collaboration feature like Google Docs"
- "Integrate with the new OpenAI Assistants API"
- "Add support for WebAuthn passwordless authentication"

### CUSTOM LOOP Strategy

For tasks that benefit from specialized iteration patterns: bug hunts, security audits, lint cleanups, migrations, spec validations, performance tuning, test-coverage drives — anything where the work decomposes into many small, mostly-independent units against a shared codebase.

The default implementation is the **Curated Backlog Loop**, which supersedes the naive Ralph-Loop "repeat the same prompt" pattern with one that learns from prior iterations. Ralph Loop remains available as a degenerate sub-mode (no backlog file, fixed prompt every iteration) for the simplest cases, but Curated Backlog is recommended.

**Why a richer pattern than Ralph Loop:** Ralph Loop's strengths are real — fresh context per iteration, filesystem-as-state, objective verification — but it has no mechanism to accumulate insight across iterations. Each iteration re-discovers the codebase from zero. The Curated Backlog Loop preserves Ralph's strengths while adding a structured persistent file that:

- Lists open items the next iteration should pick from
- Records completed iterations as numbered, append-only entries with commit SHAs and key decisions
- Captures conventions discovered during the campaign (e.g. "pattern X works for panel migrations; see commit ABC")
- Tracks per-mission-goal status so the picker can balance leverage

This turns the loop from "repeat prompt N times" into "execute a curated, ratcheting plan whose state lives entirely in one file."

**Token-economics rationale:** the loop driver's per-iteration prompt is _output tokens_ (charged at full rate). The persistent file the agent reads is _input tokens_ (cheap, often cache-hit). Therefore the dispatcher prompt should be short and point at the file; the file accumulates context. Over a long campaign this is the difference between a small constant per-iteration cost and a linearly-growing prompt cost.

**The Curated Backlog file (`<workspace>/.ah/backlog.md`):**

A plain Markdown file with a few canonical sections that all curated-backlog loops share:

- `# Mission` (section 0): per-goal objectives with one-line `STATUS:` lines. Picker uses this to balance work across goals.
- `# Iterations` (numbered append-only entries `1.X`): each completed iteration appends a short entry citing the commit SHA(s), what was closed, what was discovered. This is the institutional memory.
- `# Test status` (section 2): aggregate counts that change across iterations (passing / failing / skipped, by group).
- `# Open items` (section 5): the picker's input. Each item has a leverage hint (e.g. "high — closes 3 tests", "medium — single panel migration"), and may have a closed-item reference for a worked-example commit.

The schema is enforced by convention, not by code parsing — the loop reads sections 0/5 + recent iteration entries via `Read` with offset/limit (the file may grow to tens of thousands of tokens; section markers are grep-able).

**Per-iteration loop:**

1. **Pick** one item from section 5. Picker heuristics live in section 5's preamble (alternate work types, prefer high-leverage, cluster low-friction items).
2. **Spawn** a fresh sub-session with a _short_ dispatcher prompt that tells it which item to work on and points at the relevant sections plus a worked-example commit SHA. The sub-session reads the file itself (input tokens, often cached).
3. **Verify** cheaply: `git log --oneline @{u}..HEAD` confirms commits landed; `grep '^1\.X' .ah/backlog.md` confirms the iteration entry was appended.
4. **Append** the new `1.X` entry to the backlog file (the sub-session does this; the loop driver verifies it happened).
5. **Decide** continue/stop based on section 5 status, iteration count, and context budget.

**Outer restart loop (anti-halting at the dispatcher level):**

Even with the dispatcher reading the file each iteration, the _dispatcher session itself_ eventually fills its context window. The Curated Backlog Loop's distinguishing feature versus Ralph Loop is its **outer restart loop**: when the dispatcher session signals exhaustion (context budget exceeded, max-iteration cap reached, or graceful stop requested), the loop driver automatically spawns a fresh dispatcher session pointing at the same backlog file. The new dispatcher reads sections 0, 2, 5, and the most recent iteration entries — that is its handoff. Outer-loop termination is one of:

- Section 5 empty (mission complete) → success
- Outer-iteration cap reached (configurable) → blocked, surfaces to human
- Explicit stop signal in the backlog file (`# Stop` directive) → controlled halt

This restart pattern is what Agent Harbor exists to provide: the user starts the task once and the system keeps it running across as many fresh dispatcher sessions as needed, with no human-in-the-loop required to "kick it off again" between sessions. See [Agent Anti-Halting](Agent-Anti-Halting.md) for related anti-halting measures applied to individual agent sessions.

**Strategy interface:**

```typescript
// CustomLoopConfig (existing) is extended with a "curated_backlog" loopType
// that the Start-Up Agent can select. The strategy reads its working state
// from the backlog file rather than from in-memory loop state.

interface CuratedBacklogConfig extends CustomLoopConfig {
  loopType: 'curated_backlog';
  backlogPath: string; // default: '.ah/backlog.md'
  innerMaxIterations: number; // dispatcher iterations per session
  outerMaxRestarts: number; // fresh dispatcher sessions per task
  contextBudgetTokens?: number; // soft cap; restarts when exceeded
}
```

**Example campaign mappings:**

- **Bug Hunt**: section 0 mission "find and fix bugs in <area>", section 5 seeded with "audit module X", "audit module Y". Each iteration picks one module, audits, files findings as new section-5 items.
- **Lint Cleanup**: section 0 "drive lint to clean", section 5 enumerates lint groups. Iterations close groups; new findings (e.g. "ESLint rule Z has a class of false positives") become new entries.
- **Migration Campaign**: section 0 enumerates target panels/files; section 5 lists each individually with leverage hints. Worked-example commits accumulate as the migration proceeds and accelerate later iterations dramatically.

### SPEC_WRITING Strategy

For new products or complex features that require comprehensive specification before implementation. This strategy invokes the automated specification writing process described in [Spec-Writing.md](Spec-Writing.md).

The from-scratch pipeline is **chained through its gates**: the Manager runs
`ah research new` → `ah research refine` (driving the feature catalog to its
**completeness gate**), then `ah spec new` → `ah spec refine` (driving the spec
suite to its **convergence gate**), and only then enters `ah plan`. Each gate is
the phase transition into the next stage — not a fixed iteration count. `ah plan`
refuses to enter the planning phase until the `.feature-discovery` catalog has
passed completeness and the `.spec-refinement` suite has passed convergence
(ledger-checked; `--skip-gate` overrides).

**Characteristics:**

- Chains `ah research new→refine` (completeness gate) then `ah spec new→refine` (convergence gate) as first-class phases, with the gates as the transitions
- `/quickspec` skips refinement (single-pass generation); `/deepspec` generates then refines to the convergence gate
- Performs market research and technical research using external AI services (Perplexity, ChatGPT, Gemini)
- Generates a complete specification suite (PRD, Architecture, API Contracts, etc.)
- Runs specialized **spec review agents** for critical assessment as part of the refinement campaign
- Refines to the gate (not a fixed round count): quickspec skips refinement, deepspec runs `ah spec refine` until convergence
- Upon completion, automatically transitions to PLANNING with the gate-passed catalog and specs

**Example tasks:**

- "Build a credential management system for AI agents"
- "Design a new billing and subscription module"
- "Create a mobile app for managing agent tasks"

**Spec Writing Sub-Loop:**

```
┌─────────────────────────────────────────────────────────────────────────┐
│  SPEC_WRITING: From-Scratch Pipeline, Chained Through the Gates          │
├─────────────────────────────────────────────────────────────────────────┤
│                                                                          │
│  1. Context Gathering                                                    │
│     - Scan existing specs in specs/                               │
│     - Identify project scope (new product, subsystem, or feature)        │
│     - Find related documents and potential conflicts                     │
│                                                                          │
│  2. Feature Discovery (rigid seed — `ah research new`)                   │
│     - Discover table-stakes features via external deep research          │
│     - Seed the .feature-discovery coverage ledger                        │
│                                                                          │
│  3. Discovery Refinement (agentic — `ah research refine`)                │
│     - Drive the catalog to the COMPLETENESS gate                         │
│  ── completeness gate ──▶ transition into the spec phase                 │
│                                                                          │
│  4. Document Generation (rigid pipeline — `ah spec new`)                 │
│     - Generate Tier 1-5 documents per Document Taxonomy                  │
│     - `--quick` stops here (skips refinement); `--deep` continues        │
│     - Each document informed by all previously generated documents       │
│     - Collect human feedback asynchronously (via Feedback API)           │
│                                                                          │
│  5. Spec Refinement Campaign (agentic — `ah spec refine`)                │
│     - Bundle by subsystem; >=2 independent isolated reviewers            │
│     - Un-primed triage; apply in design-as-planned voice; consolidate    │
│     - Run to the CONVERGENCE gate (not a fixed iteration count)          │
│  ── convergence gate ──▶ transition into the planning phase             │
│                                                                          │
│  6. Finalization                                                         │
│     - Generate Spec-Index.md with document map                           │
│     - `ah plan` proceeds only once BOTH ledgers show passed              │
│     - Transition to PLANNING strategy (catalog + specs past their gates) │
│                                                                          │
└─────────────────────────────────────────────────────────────────────────┘
```

**Mode Selection:**

| Criterion      | quickspec                  | deepspec                                         |
| -------------- | -------------------------- | ------------------------------------------------ |
| Scope          | Feature or small subsystem | New product or major system                      |
| Research depth | Web search only            | Deep research + competitive analysis             |
| Documents      | Tier 1-2 (5-8 docs)        | Tier 1-5 (15-30+ docs)                           |
| Refinement     | Optional single pass       | Agentic `ah spec refine` to the convergence gate |
| Duration       | 15-30 minutes              | 1-4 hours                                        |
| External AI    | Standard models            | Extended thinking (GPT Pro, Claude max thinking) |

See [Spec-Writing.md](Spec-Writing.md) for the complete specification writing process, document taxonomy, and stage-specific prompts.

**Browser Automation for Deep Research:**

SPEC_WRITING's research phase uses browser automation to access external AI services:

- [Agent Browser Profiles](Agent-Browsers/Agent-Browser-Profiles.md) provide persistent, named browser profiles with authenticated sessions to research platforms (ChatGPT, Perplexity, Gemini, etc.)
- [Browser Automation](Browser-Automation/README.md) describes Playwright-driven automation running inside Electron, bound to a selected profile
- When authentication expires, the automation window surfaces for user intervention, then resumes

This enables the research agent to conduct deep research across multiple platforms without repeatedly prompting for credentials.

## Execution Levels and the Rigid↔Dynamic Spectrum

The [Execution Strategies](#execution-strategies) above and the [Manager Agent
Execution Modes](#manager-agent-execution-modes) below are two views of the same
machinery. This section provides the unifying frame: there are **two execution
levels**, and a single **rigid↔dynamic spectrum** applies at _both_ of them. It
also introduces the **inner per-milestone strategy** axis and the enforced
`ah milestone complete` boundary gate. Nothing here replaces the sections it
references — it names and connects pieces the spec already describes.

### The Two Levels

**Level 1 — `ah task` → Manager selects a workflow.** When `ah task` starts, the
[Manager Agent](Manager-Agent.md) analyzes the request and selects the
appropriate **workflow** — one of the [Execution Strategies](#execution-strategies)
(ONE-OFF, RESEARCH, PLANNING, CUSTOM LOOP, SPEC_WRITING). The **planning
workflow** (the [PLANNING Strategy](#planning-strategy-the-planning-workflow)) is
the workflow for novel/complex/from-scratch projects. It consists of phases that
may be **intermixed** rather than run strictly in order:

1. preliminary research (`ah research`)
2. initial planning (`ah plan`)
3. implementation & refinement (`ah implement`, `ah review`)
4. optionally, deploying

**Level 2 — `ah implement` = a single milestone-campaign (or single-milestone)
execution.** `ah implement` executes ONE milestone campaign — all milestones in a
file/wiki, or a single milestone selected by ID/range. It is invoked either by the
planning workflow's implementation phase (Level 1) **or directly by a user**. This
is the `ah implement` **milestone-execution engine** referenced throughout the
[PLANNING Strategy](#planning-strategy-the-planning-workflow) prose; it is a
_different, lower level_ than the task-level planning workflow that calls it.
Keeping these levels distinct is the reason the prose prefers "planning
**workflow**" (Level 1) versus "the `ah implement` execution engine" /
"milestone-execution loop" (Level 2).

### Axis A — The Rigid↔Dynamic Spectrum (the OUTER loop)

At **each** level, the _outer_ loop that calls implementer/phase agents can sit at
one of four selectable points. Making the point selectable lets a task be run at
different points and the results A/B compared. `ah implement` exposes this as
`--loop rigid|smart|agentic|program` (see [CLI.md](CLI.md)); the task-level
workflow orchestration exposes the same choices for the phase loop
(research → plan → implement → deploy).

1. **`rigid` — fixed loop** — a hardcoded phase sequence encoded as deterministic
   TypeScript control flow in the loop driver. At Level 2 this is the
   per-milestone `implementation → review → supervisor` loop of the
   [Execution Loop](#execution-loop); at Level 1 it is the fixed per-task
   `research → plan → implement → deploy` phase sequence. No agent judgment is
   injected between steps.

2. **`smart` — fixed loop + a Manager spawned to decide** — the same fixed loop,
   but at each decision point (heartbeat, stalled task, implementer question, review
   merge conflict) the loop **spawns a Manager session from the journal** (`FM-AREQ25` in
   [`Manager-Agent.md`](Manager-Agent.md#spawn-from-journal-execution-manager-journal-discipline-and-stale-resumption);
   operator decision, 2026-11-13, replacing a fork of a long-lived canonical Manager
   session) to inject judgment: continue / steer / continue-while-asking-async /
   answer-a-blocked-question / make-a-product-decision / rewind, governed by the
   self-adjusting autonomy model (`FM-AREQ30`) and autonomy bias. Because every
   spawn's seed shares the previous spawn's prefix (Workspace Index, Manager Behavior
   Files, and Manager Journal, in a fixed order with new entries appended:
   [`Manager-Agent.md` → The seed](Manager-Agent.md#the-seed-fixed-order-append-only)), each
   `--loop smart` decision sees full workspace context at cached-read cost, reads the
   referenced specs and logs before deciding (`FM-AREQ26`), and writes back at most
   1–2 short Manager Journal entries before exiting. The loop skeleton stays fixed; the
   spawned Manager adds judgment. This corresponds to
   [**Opaque API Mode**](#opaque-api-mode) — the Manager orchestrates by calling
   `ah` commands as black boxes — plus the Manager decision templates in
   `ah-lib/agents/manager/` (`Heartbeat-Decision.md`,
   `Answer-Implementer-Question.md`).

   **How the decision point reaches the Manager** (FM4, decided 2026-12-21
   under Shared Design Principle 14, _Single Contract Ownership, Pragmatic
   Spec–Implementation Co-Evolution, and Familiar Conventions_). The loop sends it to the server's Manager with
   [`POST /api/v1/manager/loop-decisions`](REST-Service/API.md#ask-the-manager-for-a-loop-decision)
   and reads the decision back with its `GET`; the server processes it as an
   event fork, so the loop's decisions and the
   evaluation scheduler's are one Manager's and share its journal. When the
   server runs no Manager (`409 no_manager`), or the loop acts for a person
   whose organization role may not use it (`403 manager_not_permitted`: a
   plain member, or a launch that carries no person's role), the loop decides
   with the stateless supervisor session it ran before, and logs once why its
   decisions are not seeded from the journal. Any other refusal fails the
   decision, as a failed Manager does. Both `ah implement` paths do this:
   the native loop driver's `SMART` strategy and `ah-lib/loops/smart/implement.ts`.

3. **`agentic` — live agent-driven** — a capable agent **session drives the whole
   process with no fixed loop**, deciding each step live and using `ah` commands
   as its tools (`ah implement <milestone>`, `ah review`, `ah milestone complete`,
   `ah session prompt`, `ah feedback respond`) and spawning sub-agents. This
   corresponds to the existing
   [**Sub-Agent Milestone Execution**](#sub-agent-milestone-execution) pattern
   (`ah-lib/workflows/subagent-milestone-execution.md`). A human-supervised Claude
   Code / Codex session handed a campaign prompt is the working example. The
   supervising session runs under the [relaunch watchdog](#relaunch-watchdog).

4. **`program` — the Manager writes the loop** — instead of a dev-hardcoded loop
   (`rigid`) or deciding each step live (`agentic`), the Manager is given the
   automation SDK, the harness workspace (loop-driver code), the workflow
   examples, and the
   [AI Development Guide](../ah-lib/guides/AI-Development-Guide.md), and
   **authors a deterministic loop program** matched to the task, which then runs.
   This is [Transparent Workspace Mode](#transparent-workspace-mode)'s distinct
   capability — a _prompt-recognition_ step (recognize the task shape, emit a
   matching loop). It is the closest analogue to an author-then-run orchestration
   tool: the control flow is produced once, up front, rather than decided live
   (`agentic`) or written by AH developers ahead of time (`rigid`). The SDK and
   worked examples handed to the authoring Manager **must be rich enough that the
   authored loop can itself embed `smart`-style behavior** — i.e. they expose the
   Manager decision-injection, heartbeat, and feedback building blocks (the same
   ones `smart` uses) so a `program`-authored loop can reproduce and go beyond
   what `smart` offers. In other words, `smart` is one of the reference examples
   the `program` author is given.

   **The authoring step is "choose, adapt, or write" — in that order.** The
   Manager is launched in a workspace where the
   [TaskOrchestrationSDK](Task-Orchestration-SDK.md) packages and `ah-lib/loops/`
   are checked out together, and its standing instruction is to first look for a
   shipped loop that already fits the task, then for one it can adapt, and only
   then to author a new one. Framing it as authoring-from-scratch is a mistake:
   the shipped loops encode decisions — the convergence gate, role assignment,
   the feedback hand-off — that a from-scratch loop tends to omit precisely
   because their absence is not visible until a campaign has been running for
   hours.

   The pairing of the two directories is what makes this work. `ah-lib`'s loops
   **are** SDK consumers, so they cannot drift from the surface they demonstrate:
   they are the shipped loops the loop-mode matrix tests, not documentation
   samples. A Manager reading them learns which shapes survive contact with this
   system's agents, roles, and gates — the part an API reference cannot convey,
   and the part a model's general familiarity with workflow engines does not
   supply.

   Two properties of the handed-over surface are therefore load-bearing, and both
   have been violated by implementations that looked correct:
   - The Manager gets the **typed SDK packages** (`@agent-harbor/sdk`,
     `@agent-harbor/workflow-sdk`), not a base URL and a bearer token. Handed raw
     HTTP, an authoring Manager spends its budget rediscovering request shapes
     instead of designing a loop, and produces loops that call endpoints that do
     not exist.
   - The example set **is** the design. A Manager given five loops will
     overwhelmingly pick or lightly edit one rather than invent a sixth — which is
     mostly the desired behaviour, but it means a shape absent from `ah-lib/loops/`
     is a shape the authored loop will almost never have. The examples must span
     the intended space (single-shot, curated-backlog, review-fan-out,
     research-first), and adding a shape to the space means adding an example, not
     documenting it.

   An authored loop expresses its plan as a
   [task graph](Task-Orchestration-SDK.md#task-graphs) rather than as in-process
   control flow, for the same reason the Manager is stateless: a plan held in a
   JavaScript call stack does not survive the Manager's own restart, and a
   long-horizon loop will be restarted.

The spectrum applies at **both** levels: to the Level 1 task workflow
orchestration (how the research/plan/implement/deploy phases are sequenced and
supervised) **and** to the Level 2 `ah implement` outer loop (how milestones and
their review rounds are sequenced and supervised).

<a id="axis-b--inner-per-milestone-strategy-within-ah-implement"></a>

### Axis B — Inner Per-Milestone Loop (within `ah implement`)

Independently of Axis A, each individual milestone inside an `ah implement` run
is itself driven by an inner loop that sits on the **same rigid↔dynamic spectrum**
(Axis A applies at this level too — see the "both levels" note above). The inner
loop is selected by `--milestone-strategy` on the CLI and the equivalent field on
the REST task-launch API (see [CLI.md](CLI.md)). The available inner loops:

- **agentic curated-backlog loop (default)** — the milestone is handed to an
  **agent** whose standing instruction is: _repeatedly launch sub-agents to drive
  this milestone's deliverables to completion, using the milestone file as your
  backlog_. The agent curates outstanding work, dispatches **implementer**
  sub-agents each round, inspects the result via `ah session`/`git`, and records
  progress and remaining tasks **in the milestone file itself** (checking off
  deliverables as they land), until it judges the milestone's deliverables
  complete. **Key insight: the milestone file IS the backlog.** This is the
  default because a single milestone is rarely completed in one shot; the agentic
  loop keeps working until it is genuinely done rather than handing a rough first
  pass upward. **Review is not the inner loop's job** — it drives implementation
  only. When the inner loop reports the milestone done, the **Axis-A outer loop**
  reviews it (auditor + reviewers) and runs the `ah milestone complete` gate,
  which is what actually flips `:status:` to `completed`; a failed review sends the
  milestone back to the inner loop with the findings.
- **rigid curated-backlog loop** — the same "milestone file is the backlog" engine
  (the ralph-like [CUSTOM LOOP Strategy](#custom-loop-strategy) / "Curated Backlog
  Loop"), but driven by the fixed loop driver rather than an agent. Iterates with
  sub-agents so the milestone is more complete _before_ review; deterministic and
  cheaper, no live judgment about when to stop beyond the gate.
- **single-shot** — one implementer session drives the whole milestone, then hands
  off to review. The cheapest inner loop; appropriate for trivial milestones.

`--milestone-strategy auto` selects among these from the milestone's optional
`:complexity:` property (see
[Milestones-Files.md](Milestones-Files.md#milestone-properties)): trivial/small →
single-shot; otherwise → the agentic curated-backlog loop. Both the CLI flag and
the REST field let the operator pin the inner loop explicitly, overriding `auto`.

Both the "backlog is the milestone file" mechanic and the loop work for the
single-file-many-milestones layout and the
[milestone-wiki layout](Milestones-Files.md#milestone-wiki-structure): the driver
injects `"milestone <ID> from <file-path>"` as the backlog reference rather than a
generated `.ah/backlog.md`.

Nesting note: when the Axis-A outer loop is itself `agentic`, an agentic
supervisor spawns these agentic inner loops — agentic loops nest. Each inner
`ah implement` writes its own process-scoped driver prompt (see the agentic
launch in `crates/ah-cli/src/implement.rs`), so nested agentic loops never share
or clobber a prompt file, and an outer supervisor never mistakes an inner loop's
prompt for a recursion of its own campaign.

### Relaunch Watchdog

☐ [Adaptive-Execution-Loops M7](../milestones/Adaptive-Execution-Loops.milestones.org)

**Relaunch watchdog.** The process that starts an agentic supervisor watches it.
When the supervisor exits, cleanly or not, the watchdog asks the
campaign-complete probe; if the campaign is not complete it relaunches the
supervisor, which resumes from the durable ledger, up to `max_relaunches` times
(default 3; 0 disables). A relaunch is recorded in the ledger with the exit
status that caused it.

Every agentic supervisor runs under it: `ah implement --loop agentic` and the
agentic refinement campaigns that reuse its runtime (`ah spec refine`,
`ah research refine`, `ah plan refine`). A clean exit is not evidence that the
campaign is done: a supervisor can end its turn at a milestone boundary with work
left, which is how the
[external-review campaign](Agentic-Loop-Case-Studies/2026-07-external-review-and-login-campaign.md)
stopped. The probe, not the exit status, decides.

| Campaign                               | Durable ledger                               | Complete when                                                                              |
| -------------------------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `ah implement --loop agentic`          | the milestones file it was given             | every milestone the campaign was given is `completed`                                      |
| agentic `ah spec/research/plan refine` | the campaign's refinement or coverage ledger | the ledger's gate passed (`--until-converged`), or its round cap is reached (`--rounds N`) |

- **Budget spent.** When the supervisor exits with the campaign incomplete and no
  relaunch is left, the command exits non-zero, naming the last exit status and
  the number of relaunches. The ledger still holds every finished round, so a
  later run resumes from it.
- **Operator stop.** An exit the operator caused (the campaign was cancelled, or
  `ah` itself was interrupted) is not relaunched.
- **Waiting on a person.** An exit while the campaign's task holds a pending
  [feedback request](Agent-Feedback.md) the supervisor raised is a wait, not a
  crash. The watchdog relaunches the supervisor when that request leaves
  `pending` (answered, expired or withdrawn), and that relaunch does not count
  against `max_relaunches`. The ledger records the wait with the request's id.
- **Exits only.** The watchdog acts when the supervisor exits. While the
  supervisor runs, it is governed by process liveness; there is no wall-clock
  deadline on it (see `--timeout` in [CLI/ai-workflow.md](CLI/ai-workflow.md)).

### The Enforced Boundary Gate: `ah milestone complete`

Every orchestrator — at any point on Axis A and with either Axis-B inner strategy
— closes a milestone through the **`ah milestone complete <id>`** command rather
than by trusting an agent to hand-edit `:status:`. This command runs `ah lint`
plus the `ah milestone check` gates (structural integrity, all deliverables
`[x]`, verification criteria satisfied) and only then flips the milestone
`:status:` to `completed`; otherwise it fails loudly and leaves the status
unchanged. An orchestrator always passes `--run-tests` (☐), so that the milestone
closes on tests run at `HEAD` and not on recorded statuses
([CLI/milestone.md](CLI/milestone.md#ah-milestone-complete)). Rationale: agents given only prompt instructions routinely forget to
correctly update the milestone file, so the enforced check-then-close boundary is
more reliable than a prompt reminder. It complements the existing
[`ah milestone check`](Milestones-Files.md#milestone-file-linter) (which only
checks). See [CLI.md](CLI.md) for the command specification.

## Phase-Oriented CLI Commands

The execution phases can be driven manually via CLI commands, each producing
a well-defined set of output files:

| Phase          | Command                      | Input                                          | Output Files                                                                                                                                                              |
| -------------- | ---------------------------- | ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Research       | `ah research new` / `refine` | Project description                            | Feature map files (`specs/features/*.org`), `Feature-Index.org`, coverage ledger (`.feature-discovery/<project>.milestones.org`). `refine` runs to the completeness gate. |
| Specification  | `ah spec new` / `refine`     | Description + feature catalog                  | PRD.md, Architecture.md, API.md, Spec-Index.md, refinement ledger (`.spec-refinement/<project>.milestones.org`). `refine` runs to the convergence gate.                   |
| Planning       | `ah plan new` / `refine`     | Converged specs + complete catalog             | `.milestones.org` with deliverables and verification. `refine` runs to the milestone-graph coherence gate.                                                                |
| Implementation | `ah implement`               | `.milestones.org` or split milestone directory | Code changes, test results, milestone status updates (one milestone-campaign; Level 2 — see [Execution Levels](#execution-levels-and-the-rigiddynamic-spectrum))          |
| Review         | `ah review`                  | Code changes (git diff)                        | Review JSON per reviewer type                                                                                                                                             |

### Workflow Pipeline

The commands chain together. Research and specification each have a rigid
generation phase followed by a first-class **agentic refinement campaign that
runs to a gate**; the gate is the phase transition — planning consumes a catalog
past its **completeness gate** and specs past their **convergence gate**, never a
one-shot draft:

```text
ah research new "Build me a clone of product P with features X, Y, Z"
    -> specs/<project>/features/*.org        # initial catalog (rigid fan-out)
ah research refine                                  # agentic; runs to the COMPLETENESS gate
    -> refined catalog + .feature-discovery/<project>.milestones.org (coverage ledger)

ah spec new --from-features specs/<project>/features/
    -> specs/<project>/*.md                  # generated suite (rigid pipeline)
ah spec refine                                      # agentic; runs to the CONVERGENCE gate
    -> refined suite + .spec-refinement/<project>.milestones.org (refinement ledger)

ah plan new --from-spec specs/<project>/ --from-features specs/<project>/features/
    -> REFUSES until both ledgers show passed (completeness + convergence);
       --skip-gate downgrades the refusal to a warning
    -> plan.milestones.org                          # bare `ah plan` == `ah plan new`
ah plan refine                                      # agentic; runs to the COHERENCE gate

ah implement
    -> executes milestones, runs ah review at boundaries

ah implement --dry-run
    -> shows execution plan without executing
```

`ah spec new --deep` runs the generation and hands directly into `ah spec refine`
(likewise a deep research run flows discover → refine), so the from-scratch path
can also be driven as two commands whose refinement stages self-gate.

### Deep Research via ah ask

The original deep research capability (long-running AI queries with file output)
is available via `ah ask --deep-research`. The `ah research` command was
repurposed for feature discovery. See [CLI.md SS 9a](CLI.md#9a-ai-ask--research-ah-ask-ah-research)
for full command documentation.

## Manager Agent Execution Modes

The Manager Agent can operate in two modes, selectable via configuration:

### Transparent Workspace Mode

The Manager Agent receives the full TypeScript workspace containing the
harness implementations (`packages/cloud-harness/`, `packages/manager-harness/`,
`packages/loop-driver/`). It can read and modify workflow code to adapt
execution for the specific task. The agent also receives the
[AI Development Guide](../ah-lib/guides/AI-Development-Guide.md)
for planning and implementation best practices.

**Advantages:**

- Maximum flexibility — agent can customize any aspect of the loop
- Agent can add task-specific verification logic
- Can adapt review criteria based on project domain

**Trade-offs:**

- Large context window usage (~30K tokens for harness code)
- Risk of breaking working code through edits
- Requires capable model (Opus-class)

**When to use:** Novel tasks that don't fit standard workflows, tasks
requiring domain-specific verification, exploratory projects.

### Opaque API Mode

The Manager Agent receives descriptions of high-level CLI commands
(`ah research`, `ah spec`, `ah plan`, `ah implement`, `ah review`)
and harness APIs. It orchestrates by calling these as black boxes.

**Advantages:**

- Smaller context window (~5K tokens for API descriptions)
- Cannot accidentally break workflow implementations
- Works with less capable models
- Faster iteration (less context = faster responses)

**Trade-offs:**

- Cannot customize workflows beyond what the API exposes
- Limited to predefined execution strategies

**When to use:** Standard tasks, well-understood project types,
cost-sensitive deployments.

### Execution via Local Agents or Online Services

Both modes work with:

- **Local agents** (Claude Code, OpenCode, Codex, Goose) via ACP protocol
- **Online LLM services** (Claude, ChatGPT, Gemini) via the cloud harness
  adaptation layer that translates harness API calls to web-based interactions

### Sub-Agent Milestone Execution

An alternative to the full loop driver is the
[sub-agent milestone execution](../ah-lib/workflows/subagent-milestone-execution.md)
pattern, where a supervising agent executes milestones using sub-agents in an
implement-review-fix cycle. This is lighter-weight than the full harness and
works well with local agents that support sub-agent spawning.

## Execution Loop

The long-horizon execution loop is driven by a simple state machine that launches agents via the REST API (or `ah acp` command for local execution). All agents run as **ACP servers** (not just external programs) because the loop driver may need to send **follow-up messages** to agents when they fail to deliver on their goals—for example, when the agent claims tests pass but verification shows they don't, or when output doesn't conform to the required schema.

### Loop Structure

```
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 0: Launch Start-Up Agent (via REST API or `ah acp`)               │
│                                                                         │
│  Prompt: "Analyze this task and select the best execution strategy:     │
│           ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, or SPEC_WRITING.    │
│           Task: <user_prompt>                                           │
│           You may review and modify the loop driver implementation."    │
│                                                                         │
│  → Start-Up Agent analyzes task complexity and characteristics          │
│  → Outputs strategy selection with reasoning                            │
│  → For PLANNING/RESEARCH: Creates or instructs on plan.org creation     │
│  → For CUSTOM: Outputs modified loop implementation                     │
│  → For ONE-OFF: Proceeds directly to implementation                     │
│  → For SPEC_WRITING: Invokes spec writing sub-loop, then PLANNING       │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                        (If ONE-OFF, skip to Step 1)
                        (If RESEARCH, conduct research first, then PLANNING)
                        (If SPEC_WRITING, run spec sub-loop, then PLANNING)
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 1: Prepare Workspace, Then Launch Implementation Agent            │
│                                                                         │
│  Workspace preparation is a separate operation from agent start. The    │
│  orchestrator first prepares or selects the workspace (`ah agent         │
│  workspace prepare`, REST workspace APIs, or an equivalent provider      │
│  call), records cleanup metadata, and then starts the agent in that      │
│  prepared workspace via REST, ACP, or a direct foreground launcher.      │
│                                                                         │
│  Prompt: "Read the milestone file at <path> and implement the next           │
│           milestone. Update deliverable checkboxes as you complete      │
│           them. Signal completion by updating the milestone status."    │
│                                                                         │
│  → Loop driver monitors session for completion signal (via SSE or ACP)  │
│  → Anti-halting measures run transparently (stall detection, etc.)      │
│  → Agent may request feedback via the Human Feedback API                │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 2: Prepare Workspace, Then Launch Auditor Review Agent            │
│                                                                         │
│  The auditor examines the implementation agent's changes and logs       │
│  to determine:                                                          │
│    a) Whether abandonment occurred (agent deviated due to blockers)     │
│    b) Which review agents should be invoked for this milestone          │
│                                                                         │
│  Output: JSON with either:                                              │
│    - { "outcome": "deliver-expert-help", ... } → triggers research      │
│    - { "outcome": "request-reviews", "reviewers": [...] }               │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 3: Prepare Workspaces, Then Launch Review Agents                  │
│                                                                         │
│  Execution modes:                                                       │
│    • SEQUENTIAL: Each reviewer runs in the main workspace, seeing       │
│      fixes from previous reviewers. This is the default when no          │
│      workspace isolation is requested.                                  │
│                                                                         │
│    • CONCURRENT ISOLATED: When workspace isolation is requested, the    │
│      coordinator prepares one workspace per reviewer and runs all        │
│      reviewers concurrently by default. Providers that support cheap     │
│      branching may create a shared base snapshot first and branch each   │
│      reviewer from it via FsSnapshotProvider::branch_from_snapshot();    │
│      other providers may call the workspace-preparation path once per    │
│      reviewer. Cleanup tokens are retained and cleaned after reports     │
│      are archived.                                                      │
│                                                                         │
│    • CONCURRENT IN-PLACE: A user may explicitly request more than one    │
│      reviewer session in the same checkout. This is not the default      │
│      because reviewers can race on files and tests.                     │
│                                                                         │
│  Each reviewer outputs JSON per the Shared Review Harness schema.       │
└─────────────────────────────────────────────────────────────────────────┘
                                    │
                                    ▼
┌─────────────────────────────────────────────────────────────────────────┐
│  STEP 4: Prepare Workspace, Then Launch Manager Agent                   │
│                                                                         │
│  The supervisor:                                                        │
│    1. Merges fixes from review agents (resolving conflicts)             │
│    2. Runs the project test suite to verify integrity                   │
│    3. Updates the milestone file to reflect progress                         │
│    4. Checks for pending feedback responses                             │
│    5. Decides next action:                                              │
│       - CONTINUE_DEVELOPMENT → loop back to Step 1 (same milestone)     │
│       - NEW_REVIEW_ROUND → loop back to Step 3 (re-review merged code)  │
│       - DEVELOPMENT_COMPLETE → exit loop successfully                   │
│       - NOTIFY_MANAGEMENT → pause for human input (blocking feedback)   │
│       - AWAITING_FEEDBACK → continue other work while waiting           │
│       - STOP_DEVELOPMENT → exit loop with failure                       │
└─────────────────────────────────────────────────────────────────────────┘
```

### Learned-Context Supplement (Cross-Milestone Memory)

The PLANNING strategy's milestone loop runs sequential milestones M1 → M2 → M3 → ... Each milestone's implementation agent receives the same template-based prompt with its specific milestone details substituted in. By default, nothing carries forward from one milestone to the next except commits in the workspace and the milestone file's checkbox state.

Most non-trivial campaigns benefit from richer carry-forward: conventions established in M1 (file layout, commit message style, test patterns), worked-example commit SHAs, pitfalls encountered, and tactical guidance discovered during reviews. Re-deriving these from scratch in M2 wastes both tokens and elapsed time.

**The Synthesizer phase:** after the supervisor marks a milestone `MILESTONE_COMPLETE` and before the next milestone's implementation phase begins, a short Synthesizer agent runs. Its inputs:

- Git commits in the just-completed milestone's range (via `git log <prev>..<head>`)
- The milestone's evidence directory (prompts, transcripts, review verdicts)
- The milestone-file diff for the milestone's section
- The current `.ah/learned-context.md` file (if it exists)

Its output is a small Markdown file at `<workspace>/.ah/learned-context.md` with two sections: **`# Recent`** (the current and last 1–2 milestones, full detail) and **`# Archive`** (older milestones compressed to one line each: `M1: <one-line summary> — see commit <sha>`). The Synthesizer rolls entries from Recent to Archive on each pass.

**Token-economics constraint:** the Synthesizer's prompt explicitly demands citations over paraphrase. Each Recent entry must reference commit SHAs and file paths; future implementation agents `git show` those SHAs as input tokens (often cached) rather than reading paraphrased prose embedded in the prompt as output tokens.

**Injection point:** the implementation, auditor, supervisor, and review prompts each render a `[STATIC base] [STATIC learned-context-as-of-last-milestone] [DYNAMIC current task]` cache layout. The learned-context block sits between the framework's static base (cached across all sessions) and the dynamic per-milestone content (charged at full rate). It is therefore static for the duration of one milestone — the cache is invalidated only at the milestone boundary when the Synthesizer rewrites the file.

**Pruning policy:** the Synthesizer is responsible for keeping `.ah/learned-context.md` under a configurable size cap (default 10k tokens). When the cap is approached, the Synthesizer compresses older Recent entries to Archive form and drops Archive entries that no longer cite live commits. Because the Synthesizer is itself an LLM session, it can apply judgment about which entries are still load-bearing for the campaign — not just oldest-first eviction.

**Configuration:** the learned-context phase is on by default for the PLANNING strategy. It can be disabled via `[loop_driver] learned_context = false` for tasks where carry-forward is not useful (e.g. very short milestone runs).

### Why ACP Instead of Simple Subprocess Execution?

The loop driver uses the [Agent Control Protocol (ACP)](ACP.md) for all agent interactions because:

1. **Verification and Correction**: The driver can send follow-up prompts when agents fail to deliver on their claims. For example:
   - Agent claims "all tests pass" but the loop driver runs verification and finds failures → send correction request with actual test output
   - Reviewer outputs malformed JSON → request schema-compliant output
   - Agent marks deliverable complete but verification criteria fail → request fixes

2. **Structured Communication**: ACP provides typed messages for tool calls, terminal commands, and completion signals—enabling reliable detection of agent state and verification of claims.

3. **Unified Infrastructure**: The same `ah acp` command and ACP client infrastructure handles all agent types (implementation, review, supervisor), simplifying the loop driver implementation.

### Workspace Isolation for Concurrent Reviews

When review concurrency is greater than one and a workspace-isolated working
copy mode is selected, reviewers need separate prepared workspaces so they can
confirm findings and make fixes without interfering with each other. The loop
driver handles this as two distinct phases:

1. **Prepare workspaces**: create a base snapshot when the provider supports
   cheap branching, then prepare one reviewer workspace from that snapshot. When
   a provider does not expose shared base-snapshot branching, call the normal
   workspace preparation path once per reviewer. Record each `exec_path` and
   cleanup token.
2. **Start reviewer sessions**: launch the configured agent transport inside
   each prepared workspace. The launch transport may be REST, ACP, or a direct
   foreground launcher, but it does not own workspace creation.

In-place review defaults to one active reviewer session. A user may explicitly
set concurrency above one for in-place review, but the orchestrator must treat
that as a deliberate shared-checkout mode because reviewers can race on files
and tests.

**v1 (Sequential)**: Uses existing `AcpAgentSession` infrastructure:

```rust
// Launch reviewer sessions sequentially using AcpAgentSession
for reviewer in selected_reviewers {
    let config = AcpSessionConfig {
        agent_command: reviewer.agent_command(),
        workspace_dir: Some(workspace_path.clone()),
        initial_prompt: Some(reviewer.prompt.clone()),
        ..Default::default()
    };
    let mut session = AcpAgentSession::new(session_id, config)?;
    session.start().await?;

    // Wait for reviewer to complete, collect JSON output
    let result = wait_for_completion(&mut session).await?;
    reviewer_results.push(parse_reviewer_output(result)?);
}
```

**Concurrent isolated review with branching**: Uses ACP or REST workspace
branching when available:

```rust
// Create base snapshot (internal function call)
let snapshot = ah_snapshot_service::take_snapshot(SnapshotRequest {
    workspace: &workspace_path,
    label: Some("pre-review-m3".into()),
    ..Default::default()
}).await?;

// Launch reviewer sessions via _ah/branch_create (see ACP.extensions.md)
for reviewer in selected_reviewers {
    let response = acp_client.request("_ah/branch_create", json!({
        "sessionId": impl_session_id,
        "from": { "snapshotId": snapshot.id },
        "branch": {
            "name": format!("review-{}", reviewer.name),
            "prompt": reviewer.prompt,
            "agents": [{ "type": reviewer.agent_type }],
            "agentStartOptions": { "workingCopy": "worktree" }
        }
    })).await?;
    // response.newSessions contains the ACP session IDs
}
```

The `_ah/branch_create` method (documented in [ACP.extensions.md](ACP.extensions.md))
combines branch creation and session creation for ACP-based flows. Newer
orchestrators should keep the conceptual split explicit: prepare or branch the
workspace first, then start the agent in the returned `exec_path`. Each reviewer
works in their own branch or prepared workspace, and their changes are merged
after completion.

Without workspace isolation support, reviews default to sequential execution in
the shared workspace. Operators can still override concurrency for in-place
review, but that mode is intentionally not the default.

## Human Feedback Integration

Long-horizon tasks need human oversight without blocking agent execution entirely. The Human Feedback API provides an asynchronous mechanism where:

1. **Agents queue questions**: During execution, agents can request user input via the Feedback API
2. **Users respond at leisure**: Pending feedback requests appear in the UI; users respond when convenient
3. **Responses are delivered**: Feedback is incorporated into subsequent sessions via shareholder feedback messaging

This differs from the `NOTIFY_MANAGEMENT` decision which pauses the loop entirely. With feedback integration, agents can continue working on other aspects while awaiting responses, or the loop can intelligently pause only the blocked work item.

### Feedback Model and Agent SDK

The full conceptual model for feedback — the five request types
(`question`, `options`, `confirmation`, `information`, `custom_form`),
rich media attachments, the per-feedback content directory served from
`.ah/feedback/{taskId}/{feedbackId}/`, the sandboxed iframe rendering
contract, the `postMessage` protocol between the iframe and the WebUI
parent, and the language-agnostic agent SDK — is specified in
[Agent-Feedback.md](Agent-Feedback.md). The REST endpoints that back the
model are in [REST-Service/API.md §Feedback](REST-Service/API.md#feedback).

The remainder of this section describes how the **loop driver** plugs
into that subsystem — when feedback requests fire during the long-horizon
loop, how responses are recorded to the milestone file for audit, and
how the supervisor incorporates feedback into subsequent agent sessions.

### Feedback Recording

Feedback events are recorded in two places to maintain a complete audit trail:

#### 1. Milestone File Recording

Feedback requests and responses are appended to the task's milestone file under a dedicated section:

```org
* Feedback Log

** [2024-01-15 10:23] FEEDBACK_REQUESTED: auth-method-choice
:PROPERTIES:
:FEEDBACK_ID: fb-a1b2c3
:SESSION_ID: sess-xyz789
:ITERATION: 3
:TYPE: options
:STATUS: pending
:END:

Question: Which authentication method should we use?
Options:
- jwt: JWT Tokens
- sessions: Session Cookies

** [2024-01-15 14:45] FEEDBACK_RESPONDED: auth-method-choice
:PROPERTIES:
:FEEDBACK_ID: fb-a1b2c3
:RESPONDED_BY: user@example.com
:END:

Response: jwt
Comment: "JWT is better for our mobile app plans"
```

This ensures:

- Full audit trail of human decisions during development
- Context preservation for future sessions reviewing the task history
- Ability to understand why certain implementation choices were made

#### 2. Session System Messages

When a feedback response is received, it is delivered to relevant sessions as a **system message**:

```typescript
// System message format delivered to sessions
interface FeedbackSystemMessage {
  type: 'feedback_response';
  feedbackId: string;
  originalQuestion: string;
  response: {
    selectedOptions?: string[];
    text?: string;
    confirmed?: boolean;
  };
  respondedBy: string;
  respondedAt: string;
  userComment?: string; // Optional explanation from the user
}
```

The loop driver determines which sessions receive the feedback:

- **Requesting session** (if still active): Receives immediate follow-up message via ACP
- **Supervisor session**: Always receives feedback for decision-making
- **Next implementation session**: Receives feedback in initial context if relevant to current milestone

### Feedback Delivery

When a user responds to a feedback request:

1. Response is persisted to the task's feedback queue
2. **Milestone file is updated** with the response (see Recording section above)
3. SSE event is broadcast (`feedback_responded`)
4. Loop driver detects response
5. **System message is delivered** to relevant active sessions via ACP
6. Next relevant session receives response in initial context

The existing shareholder feedback mechanism is extended to handle asynchronous feedback responses. Responses can be incorporated by:

- **Supervisor injection**: Supervisor includes feedback in the next implementation session's context
- **Session prompt augmentation**: Loop driver appends feedback to the session's initial prompt
- **Follow-up message**: For active sessions, feedback is sent as a follow-up user message via ACP
- **System message**: Feedback delivered as a structured system message (see above)

### REST API Endpoints

See [REST-Service/API.md](REST-Service/API.md) for the full API specification. Key endpoints:

- `POST /api/v1/tasks/{id}/feedback` - Agent creates feedback request
- `GET /api/v1/tasks/{id}/feedback` - List pending feedback requests
- `POST /api/v1/tasks/{id}/feedback/{fid}/respond` - User submits response
- `DELETE /api/v1/tasks/{id}/feedback/{fid}` - Agent withdraws request
- `GET /api/v1/tasks/{id}/feedback/{fid}/` - Serve feedback HTML content (index.html)
- `GET /api/v1/tasks/{id}/feedback/{fid}/*` - Serve feedback assets (images, videos, etc.)

### Context Files API

Long-horizon loop drivers accumulate mid-run state in files in (or near) the task workspace's `.ah/` directory: curated backlogs, dispatcher prompt templates, learned-context caches, process-observation logs, and a user-instruction inbox. The **context files API** exposes those files over REST so an external UI (or the user via a CLI / extension) can inspect and edit them while the loop is running — without restarting the campaign.

The API is **deliberately generic and abstract**. It lists files by short stable names without hardcoding what each name means. Interpretation of edits is the manager agent's job; the daemon never parses file contents.

#### `ContextFile` shape

| Field          | Type    | Notes                                                                  |
| -------------- | ------- | ---------------------------------------------------------------------- |
| `name`         | string  | Kebab-case, unique per task. MUST match `^[a-z0-9][a-z0-9-]{0,62}$`.   |
| `path`         | string  | Absolute filesystem path on the daemon host.                           |
| `purpose`      | string  | One-line human-readable description.                                   |
| `editable`     | bool    | False for files the loop driver owns exclusively (`PUT` returns 403).  |
| `appendOnly`   | bool    | True for inboxes / append-only logs. `PUT` returns 403; use `/append`. |
| `lastModified` | string  | RFC3339 UTC mtime. Filesystem-derived, populated by the daemon.        |
| `size`         | integer | Filesystem size in bytes; null when the file does not yet exist.       |
| `etag`         | string  | Strong ETag derived from path+mtime+size. Used for `If-Match`.         |
| `source`       | string  | `"registered"` (declared at task creation) or `"auto-discovered"`.     |

#### Endpoints

- `GET    /api/v1/tasks/{taskId}/context-files` — list registered + auto-discovered entries with filesystem metadata populated.
- `GET    /api/v1/tasks/{taskId}/context-files/{name}` — return UTF-8 text content. Sets `ETag` and `Last-Modified` headers. 404 if `name` is not in the listing.
- `PUT    /api/v1/tasks/{taskId}/context-files/{name}` — replace the file. Honours `If-Match` and `If-Unmodified-Since` for optimistic concurrency (412 on mismatch). Refuses `editable: false` and `appendOnly: true` entries with 403.
- `POST   /api/v1/tasks/{taskId}/context-files/{name}/append` body `{ "text": "…" }` — append to the file. Used for `appendOnly` inboxes (process observations, user instructions).

#### Auto-discovery

When serving the listing, the daemon also scans `<workspace>/.ah/` (one level deep) and synthesizes an entry for each non-hidden regular file whose name normalizes into a valid `name` (lowercase, kebab-case). Auto-discovered entries default to `editable: true`, `appendOnly: false`, and an empty `purpose`. Registered entries (declared in `CreateTaskRequest.taskContextFiles`) win on `name` collisions.

#### Registration

Task spawners register context files by passing a `taskContextFiles` array on the `CreateTaskRequest`:

```json
{
  "prompt": "Drive the panel migration backlog",
  "repo": { "mode": "none" },
  "runtime": { "type": "local" },
  "agents": [{ "type": "claude-code", "version": "latest", "settings": { "model": "sonnet" } }],
  "output": { "format": "stream-json", "flavor": "ah" },
  "workspace_path": "/work/migration-campaign",
  "taskContextFiles": [
    {
      "name": "backlog",
      "path": "/work/migration-campaign/.ah/backlog.md",
      "purpose": "Curated panel migration backlog",
      "editable": true,
      "appendOnly": false
    },
    {
      "name": "process-observations",
      "path": "/work/migration-campaign/.ah/process-observations.md",
      "purpose": "Per-iteration objective metrics appended by the meta-reviewer",
      "editable": false,
      "appendOnly": true
    },
    {
      "name": "instructions",
      "path": "/work/migration-campaign/.ah/instructions.md",
      "purpose": "User-instruction inbox the manager agent reads each iteration",
      "editable": true,
      "appendOnly": true
    }
  ]
}
```

#### Path-traversal safety

- The handlers **never treat the URL `{name}` as a path**. They look up the absolute path through the registered/auto-discovered list, so a name segment can never escape the workspace.
- A registered `path` is confined to the task's `<workspace>/.ah/` on every deployment, symbolic links resolved, at registration and again on every route ([REST-Service/API.md §Task Context Files](REST-Service/API.md#task-context-files)). The name check above protects the URL; this one protects the registered target.
- `name` is constrained to `^[a-z0-9][a-z0-9-]{0,62}$`. Names with uppercase letters, dots, slashes, or `..` are rejected with HTTP 400 before any filesystem call.
- `editable: false` entries refuse `PUT`. `appendOnly` entries refuse full `PUT` and only accept the dedicated `POST .../append` endpoint.

#### Design intent

The manager agent (and the user via UI) are responsible for what to do with edits — the API does not interpret file contents. Examples of what callers might use it for:

- The user opens a "task context" panel in the UI showing the curated backlog mid-run, edits Section 5 to reorder open items, and saves; the next dispatcher iteration picks the new top item.
- The user appends `"Halt the rewrite of the audit checklist; the previous structure was fine."` to the `instructions` inbox; the manager agent reads it on the next iteration and adjusts dispatch. The WebUI exposes this as a chevron-triggered popup anchored to the Manager avatar in the task-details breadcrumb (also reachable via `Ctrl+M` / `⌘M`); see [Manager Agent §WebUI Follow-Up Surface](Manager-Agent.md#webui-follow-up-surface).
- The loop driver atomically appends iteration-N metrics to `process-observations`; the UI shows a tail of the log without the user editing it.

## Agent Anti-Halting

Anti-halting is a set of localized measures that allow the task implementation agent (and others) to reach completion without halting. The loop driver (not the Manager Agent) applies these measures transparently to all agent sessions. See [Agent Anti-Halting](Agent-Anti-Halting.md).

## Start-Up Agent (Step 0)

The Start-Up Agent is the first agent launched when a task is created. It analyzes the user's prompt and selects the appropriate execution strategy.

### Role and Responsibilities

1. **Task Analysis**: Evaluate task complexity, scope, and characteristics
2. **Strategy Selection**: Choose ONE-OFF, PLANNING, RESEARCH, or CUSTOM LOOP
3. **Loop Customization**: For CUSTOM strategy, modify the loop driver implementation
4. **Initial Setup**: For PLANNING/RESEARCH, initiate milestone file creation or research session

### Start-Up Agent Prompt

The Start-Up Agent prompt is structured for **LLM API cache efficiency**. Modern LLM APIs (including Anthropic's) cache prompts from the prefix—if the beginning of a prompt matches a previously seen prompt, those tokens get cache hits at reduced cost. Since every Start-Up Agent session reviews the same framework documentation and loop driver code, we structure the prompt with:

1. **Static content first** (strategy docs, loop driver code) — identical across all sessions, maximizes cache hits
2. **Task-specific content last** (user prompt, repo context) — varies per session, only these tokens are charged at full price

```text
# ═══════════════════════════════════════════════════════════════════════════════
# STATIC SECTION (cached across sessions)
# ═══════════════════════════════════════════════════════════════════════════════

You are the Start-Up Agent for Agent Harbor's long-horizon task execution system.

## Execution Strategies

Your role is to analyze the user's task and determine the best execution strategy:

### 1. ONE-OFF
Simple tasks that can be completed in a single session. Includes both coding and conversation.
- No planning document needed
- Direct execution or Q&A
- No review loop (optional single review pass for coding)

Sub-types:
- **Simple coding**: Small code changes ("Add...", "Fix...", "Update...")
- **Conversation**: Questions about the codebase ("How does...", "Where is...", "What is...")

Example coding tasks:
- "Add a logout button to the navbar"
- "Fix the typo in README.md"

Example conversations:
- "How does the authentication flow work?"
- "Where are the database migrations defined?"

### 2. PLANNING
Complex tasks requiring structured development with milestones.
- Creates a plan.org file with milestones, deliverables, verification criteria
- Full loop execution (implementation → auditor → reviews → supervisor)
- Multiple iterations until all milestones complete

Example tasks:
- "Implement user authentication with JWT and social login"
- "Add a real-time notification system"
- "Refactor the database layer to support multiple backends"

### 3. RESEARCH
Novel tasks requiring domain research before planning.
- Research session conducts web search first
- Synthesizes findings into a research report
- Transitions to PLANNING with research context injected

Example tasks:
- "Build a real-time collaboration feature like Google Docs"
- "Integrate with the new OpenAI Assistants API"
- "Add support for WebAuthn passwordless authentication"

### 4. CUSTOM LOOP
Tasks that decompose into many small, mostly-independent units against a shared codebase.
- Default execution pattern is the Curated Backlog Loop: a persistent `.ah/backlog.md` file accumulates open items, completed iterations, and conventions discovered along the way
- The dispatcher session reads sections 0/5 of the file and picks the next item; sub-sessions execute one item each
- An outer restart loop spawns fresh dispatcher sessions when the current one fills its context window, until section 5 (open items) is empty
- Pick this strategy when the task is a campaign of similar work units (audits, migrations, cleanups, drives) rather than a single feature implementation

Example custom loops:
- Bug Hunt: section 5 enumerates modules to audit; iterations close one each
- Migration Campaign: section 5 lists files/panels; worked-example commits from early iterations accelerate later ones
- Spec Validation: section 5 lists specs to verify; failures spawn new section-5 entries
- Performance Tuning: section 5 lists hotspots; commits track before/after benchmarks

### 5. SPEC_WRITING
New products or complex features requiring comprehensive specification before implementation.
- Triggers `/quickspec` or `/deepspec` workflow based on project complexity
- Performs market research and technical research using external AI services
- Generates complete specification suite (PRD, Architecture, API Contracts, etc.)
- Runs specialized spec review agents for critical assessment
- Upon completion, automatically transitions to PLANNING

Example tasks:
- "Build a credential management system for AI agents"
- "Design a new billing and subscription module"
- "Create a mobile app for managing agent tasks"

Triggers for SPEC_WRITING:
- Task describes a "new product", "new system", or "new module"
- Task requires significant architectural decisions not covered by existing specs
- Task involves multiple user types, complex workflows, or compliance requirements
- No existing specification covers the requested functionality

## Loop Driver Framework

Below is the TypeScript loop driver implementation. For CUSTOM LOOP strategy, you may
modify this code to implement task-specific iteration patterns.

${loop_driver_code}

## Repository Context

${repo_context}

## Output Format

Analyze the task and respond with JSON in /tmp/startup_decision.json:

{
  "strategy": "ONE_OFF | PLANNING | RESEARCH | CUSTOM | SPEC_WRITING",
  "reasoning": "Explanation of why this strategy was selected",
  "custom_loop": null | { /* Modified loop implementation for CUSTOM strategy */ },
  "planning_hints": null | {
    "suggested_milestones": ["M1: ...", "M2: ..."],
    "estimated_complexity": "low | medium | high",
    "key_technical_challenges": ["challenge1", "challenge2"]
  },
  "research_questions": null | ["question1", "question2"],
  "spec_writing": null | {
    "mode": "quickspec | deepspec",
    "scope": "product | subsystem | feature",
    "document_tiers": [1, 2] | [1, 2, 3, 4, 5],
    "research_areas": ["market", "technical", "compliance"]
  }
}

# ═══════════════════════════════════════════════════════════════════════════════
# TASK-SPECIFIC SECTION (not cached, varies per session)
# ═══════════════════════════════════════════════════════════════════════════════

## User's Task

${task_prompt}
```

**Variables:**

- `${loop_driver_code}`: Reference loop driver implementation (TypeScript) — **static**, included in cached prefix
- `${repo_context}`: Summary of repository structure, languages, and patterns — **static per repository**, included in cached prefix
- `${task_prompt}`: The user's original task description — **dynamic**, not cached

**Caching Note:** The prompt is structured for maximum cache efficiency:

1. Strategy documentation and loop driver code are identical across all sessions
2. Repository context is identical across all tasks in the same repository
3. Only the user's task prompt varies per session

This means for multiple tasks in the same repository, only the final task prompt incurs full token costs. The substantial framework code and repo context benefit from prompt caching.

### Strategy Selection Criteria

| Criterion          | ONE-OFF                     | PLANNING               | RESEARCH                | CUSTOM                | SPEC_WRITING                  |
| ------------------ | --------------------------- | ---------------------- | ----------------------- | --------------------- | ----------------------------- |
| Request type       | Imperative or interrogative | Imperative             | Imperative              | Imperative            | Imperative                    |
| Task scope         | Single file/feature or Q&A  | Multiple files/systems | Unknown domain          | Iterative/exploratory | New product/major system      |
| Estimated time     | < 1 hour                    | Hours to days          | Needs research first    | Variable              | Days to weeks                 |
| Clear requirements | Yes                         | Yes                    | No                      | Partially             | No (to be defined)            |
| Iteration pattern  | None                        | Standard loop          | Standard after research | Custom logic          | Spec review loop → PLANNING   |
| Milestone file     | No                          | Yes                    | Yes (after research)    | Optional              | Generated after spec complete |
| Existing specs     | Cover the task              | Cover the task         | Partial coverage        | Partial coverage      | No coverage                   |
| Output             | Code changes or answers     | Code + status updates  | Research report → code  | Variable              | Spec suite → code             |

**Detecting conversation requests**: The Start-Up Agent recognizes questions about the codebase by their interrogative form ("How does...", "Where is...", "What is...", "Why does...", "Can you explain..."). These are handled as ONE-OFF conversations without code review.

## Implementation Agent (Step 1)

The implementation agent is the primary coding agent that executes milestone work. See [Implementation-Agent.md](Implementation-Agent.md) for the full prompt specification.

The implementation agent is launched with a prompt instructing it to:

1. Read the milestone file and understand the current milestone goals
2. Implement the required deliverables
3. Update deliverable checkboxes as work is completed
4. Run verification criteria to confirm correctness
5. Signal completion by updating the milestone status

### Completion Detection

The loop driver monitors the ACP session for completion signals:

1. **Explicit Signal**: Agent updates milestone status to "completed" in the milestone file
2. **Session End**: Agent terminates normally (exit code 0)
3. **Implicit Idle**: Agent produces no tool calls for a configured duration (with anti-halting measures having been attempted)

Upon detecting completion, the loop driver proceeds to Step 2 (Auditor).

## Manager Agent (Step 4)

The Manager Agent is invoked after all review agents complete. It is **stateless**—each invocation is a fresh session that analyzes the current state and makes a decision.

### Role and Responsibilities

The Manager Agent's lifecycle is:

1. **Analyze Context**: It examines:
   - Original changeset from the implementation agent
   - Diffs and JSON reports from Code Review Agents
   - Patches generated by reviewers (files to merge)
   - Current `.milestones.org` file
2. **Merge Fixes**: Apply reviewer patches, resolving conflicts if multiple reviewers modified the same files
3. **Verify Integrity**: Run the project's full test suite to ensure merged changes don't break the build
4. **Update Status**: Reflect progress in the `.milestones.org` file. This includes updating the `:executive_summary:` property — a one-line (~120 char) high-level status visible on the dashboard. The summary should mention: current milestone, overall progress percentage, and any compromises or deviations from the original plan (e.g., "M2/5 Rate Limiting 40% — switched from Redis to in-process due to latency requirements").
5. **Decide Next Step**:
   - **Continue Current Milestone**: If work is incomplete or needs more iteration
   - **Next Milestone**: If all verification criteria are met
   - **New Review Round**: If merged changes are substantial and need re-verification
   - **Notify Management**: If human input is needed
   - **Stop Development**: If insurmountable blockers are encountered
6. **Terminate**: The supervisor session ends. The loop driver reads its decision and proceeds accordingly.

### Auditor Review Agent (Step 2)

The auditor review agent is the first agent launched after the implementation agent completes. Its dual responsibility is to:

1. **Detect abandonment**: Determine if the implementation agent deviated from the plan due to technical blockers (in which case, research intervention is needed)
2. **Select reviewers**: If no abandonment, decide which specialized review agents should examine the changes

This two-in-one design avoids launching expensive review loops when the implementation work needs research intervention first.

### Auditor Prompt

```text
Your role is Senior Engineering Manager

# CONTEXT

## Initiative Description and Status
${baseline_status_file_content}

## Code Changes for Review (Diff Summary)
${diff_summary}

## Agent Execution Logs
${agent_logs}

# TASK
The above logs and code changes were produced by an AI coding agent (e.g., Claude Code, Codex) working on the cited initiative with the cited status as a starting point.

Analyze the logs and code changes against the initiative description and status. Determine if the implementation agent has DEVIATED from the plan due to a blocking technical challenge.

CRITERIA for ABANDONMENT:
1. The agent is looping on the same error or issue.
2. The agent has explicitly noted a blocker in its logs (e.g., "cannot implement X because...").
3. The agent has explicitly described the milestone goal as too difficult and complicated and has opted for an alternative simpler solution that doesn't meet the milestone goals.
4. The current code drift is unrelated to the milestone goals (tangential refactoring).

If ABANDONMENT is detected, produce a STANDALONE RESEARCH BRIEF for an external expert:
- Describe the specific technical context (files, lines, APIs involved). Be mindful that the external expert won't have access to our codebase, so make sure to provide enough context for understanding the problem.
- Explain *why* the implementation agent failed (the gap between intent and reality).
- Formulate 2-3 precise research questions that, if answered, would unblock development.
- Do NOT include generic instructions like "search the web". Focus on the *problem*.

Pass the research brief as stdin to the `ah agent ask-expert` command. The command will return the expert feedback on stdout.

Branching points in the log represent moments in time where we have taken a complete file system and memory state snapshot of the AI coding agent, allowing us to fork the coding session at that point in time. Pick the best branching point ID from the agent logs to deliver the helpful feedback from the expert, so the coding agent can resume work from the point in time just before deviating from the plan.

If ABANDONMENT is not detected, your task is to decide which of the following code review specialists should perform review of the code changes:

{code_review_agent_names_and_descriptions}

To complete your task, you must create a JSON file `/tmp/task_output.json` with one of the following outcomes:

{
    "outcome": "deliver-expert-help",
    "branch_point_id": "<BRANCH_POINT_ID>",
    "expert_feedback": "<EXPERT_FEEDBACK>"
}

or

{
    "outcome": "request-reviews",
    "reviewers": ["<CODE_REVIEWER_NAME>", ...]
}
```

**Variables:**

- `${baseline_status_file_content}`: Full content of the long-horizon task `.milestones.org`, as it existed at the beginning of the coding session of the implementation agent (before the code changes).
- `${agent_logs}`: Full session transcript from the implementation agent session, interleaved with branching point IDs.
- `${diff_summary}`: A compressed summary of file changes made in the current session.
- `${code_review_agent_names_and_descriptions}`: A list of code review agents and their descriptions. The list combines the standard code review agents shipped with Agent Harbor with any custom code review agents specified in the repository configuration. This list includes only code review agents that don't use the `always` trigger and the description provides the conditions under which the code review agent should be selected.

If abandonment is detected:

1. **Research Agent** is launched (with web search access).
2. It investigates the technical challenge.
3. It creates a **forked session** via the REST API (using `POST /api/v1/sessions` with `from_snapshot` parameter) from the "best moment" (the branch point) where the implementation agent took a wrong turn.
4. It injects targeted, helpful instructions to unstuck the agent.

### Auditor Decision Flow (Step 2)

The Auditor examines the implementation agent's work and decides the next action:

```mermaid
flowchart TD
    start[Auditor Launch] --> analyze[Analyze Changes & Logs]
    analyze --> abandonment{Abandonment Detected?}

    abandonment -->|Yes| research[Output: deliver-expert-help]
    research --> done_coord[Auditor Done]

    abandonment -->|No| select[Select Reviewers]
    select --> output[Output: request-reviews]
    output --> done_coord
```

### Supervisor Decision Flow (Step 4)

The Supervisor merges reviewer fixes and decides how to proceed:

```mermaid
flowchart TD
    start[Supervisor Launch] --> merge[Merge Reviewer Fixes]
    merge --> test[Run Test Suite]
    test --> pass{Tests Pass?}

    pass -->|No| fix[Fix or Revert]
    fix --> test

    pass -->|Yes| update[Update Milestone File]
    update --> decision{Decision?}

    decision -->|Continue Milestone| continue[CONTINUE_DEVELOPMENT]
    decision -->|Next Milestone| next[CONTINUE_DEVELOPMENT]
    decision -->|Re-Review| review[NEW_REVIEW_ROUND]
    decision -->|All Done| complete[DEVELOPMENT_COMPLETE]
    decision -->|Need Help| notify[NOTIFY_MANAGEMENT]
    decision -->|Fatal| stop[STOP_DEVELOPMENT]

    continue --> done_sup[Supervisor Done]
    next --> done_sup
    review --> done_sup
    complete --> done_sup
    notify --> done_sup
    stop --> done_sup
```

### Milestone File Integration

The loop driver orchestrates work through **milestone files** (`.milestones.org`) that track implementation progress. See [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md) for the complete specification.

Milestone files may be inline plans, indexed milestone wiki roots, or
split-only milestone directories. For wiki inputs, the loop driver first
extracts the authoritative ordered milestone list from the root execution index
or split-page `:milestone_order:` metadata, resolves each entry to its detail
page, and then runs the same implementation -> review -> supervisor loop over
that normalized list. Navigation headings, reading lists, and grouping tables
are context only; they are not executable milestones unless they appear in the
authoritative execution index or split-page metadata.

#### Implementation Agent Responsibility

Implementation agents are responsible for keeping milestone files up to date. The loop driver monitors these updates to detect completion and progress.

### Supervisor Prompts

The supervisor uses structured prompts to analyze situations:

# Supervisor Prompt (Team Lead)

```text
You are the **Software Development Team Lead**.

Your objective is to **drive the project forward** by accepting/refining work, incorporating management feedback, and maintaining the development plan (`${status_file_path}`).

# CONTEXT

## Project Status (${status_file_path})
${current_status_file_content}

## Baseline Status (${status_file_path} snapshot)
${baseline_status_file_content}

## Implementation Changes (Diff Summary)
${diff_summary}

## Reviewer Outputs
The reviewers have analyzed the code. For each reviewer, you will see their feedback and any patch they generated.
${reviewer_outputs}
(Format: `Agent Name`: `[Feedback]` -> `[Patch Path]`)

## Feedback from Higher Management
${management_feedback}
(Feedback provided by the user)

# YOUR TASK AND RESPONSIBILITIES

1. **Review & Merge**:
   - Analyze the reviewer reports and their proposed patches.
   - You may use tools (including web search) to verify claims or check best practices if a reviewer's comment is ambiguous.
   - **Apply the patches** that improve quality/correctness. You are the final gatekeeper.
   - **Previous Work**: Some of the patches may already be applied. Distinct check before applying.

2. **Verify Integrity (CRITICAL)**:
   - After merging patches, you **MUST run the project's full test suite**.
   - Do not rely on previous results; the detailed interaction of patches might break the build.
   - If tests fail, you must fix the issues (by editing code or reverting the bad patch) before proceeding.

3. **Update Plan**:
   - Update `${status_file_path}` to reflect verified progress.
   - Based on management feedback, you may need to add new outstanding tasks, revisit completed milestones, or define entirely new deliverables and verification goals.

4. **Decide Next Step**:
   - If you merged significant changes, use `NEW_REVIEW_ROUND` to let the reviewers double-check the integrated result.
   - Otherwise, proceed with the lifecycle.

# DECISION MATRIX

- **NEW_REVIEW_ROUND**:
  - Significant code was merged (patches applied).
  - You want reviewers to re-validate the *integrated* state to ensure no regressions.

- **CONTINUE_DEVELOPMENT**:
  - Verification passed.
  - Plan is clear.
  - Proceed to next milestone or continue current one.

- **DEVELOPMENT_COMPLETE**:
  - All goals in `.milestones.org` are marked as completed.
  - No blocking issues remain.

- **NOTIFY_MANAGEMENT**:
  - Significant issues exist that make following the plan difficult.
  - You need to raise a flag asynchronously.

- **STOP_DEVELOPMENT**:
  - Unsurmountable technical blocks.
  - Clear contradictions in specifications that prevent any valid progress.
  - Safety/Security failures that cannot be fixed.

# OUTPUT FORMAT (JSON)

Produce a JSON object in `/tmp/supervisor_decision.json`.


{
  "decision": "CONTINUE_DEVELOPMENT | NEW_REVIEW_ROUND | DEVELOPMENT_COMPLETE | NOTIFY_MANAGEMENT | STOP_DEVELOPMENT",
  "reasoning": "Explanation of the decision",
  "notification_message": "Message to management (required if NOTIFY or STOP)",
  "status_file_updated": true
}
```

**Variables:**

- `${status_file_path}`: The absolute path to the milestone file (usually ending in `.milestones.org`).
- `${current_status_file_content}`: Current content of the milestone file (includes recent agent edits).
- `${baseline_status_file_content}`: Content of `.milestones.org` before the current run.
- `${diff_summary}`: Concise summary of code changes this session.
- `${reviewer_outputs}`: Consolidated list of reviewer name, json output, and path to the generated patch file (if any).
- `${management_feedback}`: A list of messages/interventions from the user.

## Automated Code Review (Step 3)

After the Auditor (Step 2) determines which reviewers are needed, the loop driver launches those review agents. Each agent focuses on a specific quality aspect. Crucially, following the **"Fix, Don't Just Complain"** philosophy, reviewers are expected to **confirm findings** (e.g., by creating a reproduction test case) and **implement fixes** directly in their workspace. They report back with the specific improvements made.

### Review Concurrency

The loop driver supports two execution modes for review agents:

**Sequential in-place mode** (default when no workspace isolation is selected):

- Reviewers run one at a time in the main workspace
- Each reviewer sees fixes applied by previous reviewers
- Simpler to implement, no workspace isolation required
- Slower overall execution time

**Concurrent isolated mode** (default when workspace isolation is selected):

- Uses [FS Snapshot](FS-Snapshots/FS-Snapshots-Overview.md) support such as
  AgentHarborFS, ZFS, Btrfs, or git worktrees
- Each reviewer gets an isolated prepared workspace
- All selected reviewers run concurrently by default, capped by the configured
  job count when one is provided
- Fixes must be merged after all reviewers complete, with potential conflicts
- Workspaces and temporary branches are cleaned after reports and patches are
  archived unless the run is explicitly kept for debugging

**Concurrent in-place mode** (explicit operator override):

- Multiple reviewers run in the same checkout
- Useful for read-only audits or controlled experiments
- Not the default because reviewers can race on files, generated artifacts, and
  test state

### Standalone Review Completion Policies

The full long-horizon loop owns review landing through the supervisor: reviewer
fixes are merged, verified, and either accepted or sent into another review
round. Standalone `ah review` exposes the same handoff point as an explicit
operator policy:

- `--merge-policy manual` leaves the successful coordinator branch
  `ah-review/<run-id>` for the caller to merge. This is the default for
  standalone review because it preserves the historical inspect-before-landing
  behavior.
- `--merge-policy on-pass` automatically merges a produced coordinator branch
  into the invoking branch after reviewer verification passes. Clean reviews
  with no reviewer branches are a successful no-op. The policy is valid only
  for isolated reviewer working copies.
- `--push-policy never` never pushes review-produced changes. This is the
  default.
- `--push-policy on-pass` pushes the invoking branch only after
  `--merge-policy on-pass` has landed a coordinator branch and the branch has a
  configured upstream. Clean reviews with no reviewer branches do not push.

These policies are coordinator-owned. Review agents receive the selected policy
in their prompt context so they understand the landing path, but they must not
push themselves and must not weaken the shared review harness obligations.

### Execution & Verification Loop

The system drives code review agents as daemon sessions: every reviewer, for a
local `ah review` run as for an orchestrated one, is launched by the daemon
through the orchestration SDK. Both review drivers are ah-lib loops:
`ah implement`'s review round (`ah-lib/loops/milestone-execution.ts` with
`review-isolation.ts`) and `ah review`'s fan-out (`ah-lib/loops/review-fan-out.ts`), sharing one
resolution of concurrency, one reviewer-launch core (`launchReviewerSession`:
every reviewer is an orchestration-SDK session the daemon launches), one
collection step and one run manifest. The operator's launcher flags (sandbox,
home isolation, accounts) reach every reviewer through the review task's launch
envelope, stored on the task row and applied by the executor to every session
of the task, with each reviewer's environment reduced to its own agent's
credentials (`specs/Task-Orchestration-SDK.md` § "The task's launch envelope").
Workspace preparation happens before launch; the
review agent receives an already selected working directory. Structured output
is still mandatory so results can be mechanically aggregated.

1. **Prepare and Launch**: The system prepares or selects the reviewer workspace,
   starts a new session with the reviewing agent, and sends the
   [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) prompt,
   injecting a target path for the output file, for example
   `/tmp/ah_review_result.json`.
2. **Verification Loop**:
   - **On Turn End**: The system waits for the agent to signal completion (or pause for input).
   - **Check Output**: The system inspects `${output_file}` in the agent's workspace.
   - **Validate Schema**: The content is parsed against the stricter JSON schema defined in the harness.
   - **Done (Pass)**: If the file exists and is valid JSON, the agent is terminated, and the result is accepted.
   - **Nudge (Fail)**: If the file is missing or invalid, the system sends an automated follow-up user message via ACP:
     > "System Error: The output file `${output_file}` was not found or contains invalid JSON. Please ensure you write the final report to this file matching the required schema. Errors: <ValidationErrors>"
   - **Retry**: The agent is given another turn to correct the output. This repeats up to a configured limit (e.g., 3 retries) before the review is marked as "failed" (infrastructure failure).

Full prompt specifications and design rationale are documented in the [Code-Review-Agents](Code-Review-Agents/Code-Review-Agents-Overview.md) directory. All review agents use the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) which establishes output schema, evidence requirements, and safety guardrails.

### Team Lead Verification

While the Team Lead orchestrates the process, the system enforces a final integrity check:

- **Decision Verification**: The system verifies the JSON output in `/tmp/supervisor_decision.json`.
- **State Enforcement**: If the Team Lead applied any patches (or modified code), the system **runs the full project test suite**.
  - **On Failure**: The system "nudges" the Team Lead (via ACP) to fix the broken build, providing test logs. It allows a limited number of retries before fully restarting the team lead session.
  - **On Success**: The decision is accepted and executed.

### Review Agent Types

| Agent                                                                           | Focus                        | Blocking    | Prompt Specification                                                   |
| ------------------------------------------------------------------------------- | ---------------------------- | ----------- | ---------------------------------------------------------------------- |
| [Goal Adherence](Code-Review-Agents/Goal-Adherence-Reviewer.md)                 | Milestone requirements match | Yes         | Verify deliverables are actually met, catch "demo shortcuts"           |
| [Test Integrity](Code-Review-Agents/Test-Integrity-Reviewer.md)                 | Anti-cheating                | Yes         | Detect weakened assertions, stubbed tests, CI gaming                   |
| [Security](Code-Review-Agents/Security-Reviewer.md)                             | Vulnerabilities              | Yes         | OWASP Top 10, injection, auth bypass, crypto misuse                    |
| [Dependency Hygiene](Code-Review-Agents/Dependency-Hygiene-Reviewer.md)         | Supply chain                 | Warn        | Version drift, package hallucinations, risky installs                  |
| [Architecture & Layering](Code-Review-Agents/Architecture-Layering-Reviewer.md) | Module boundaries            | Warn        | Layering violations, cycles, cross-platform leaks                      |
| [Duplication & DRY](Code-Review-Agents/Duplication-DRY-Reviewer.md)             | Code clones                  | Warn        | Repeated logic, clone-and-tweak patterns                               |
| [Performance](Code-Review-Agents/Performance-Reviewer.md)                       | Algorithms                   | Conditional | Asymptotic regressions, unbounded growth (blocking only with evidence) |
| [Concurrency](Code-Review-Agents/Concurrency-Reviewer.md)                       | Threading                    | Warn        | Deadlocks, races, unnecessary complexity                               |
| [Idioms & Conventions](Code-Review-Agents/Idioms-Conventions-Reviewer.md)       | Best practices               | No          | Project style, ecosystem patterns                                      |
| [Compatibility Policy](Code-Review-Agents/Compatibility-Policy-Reviewer.md)     | Breaking changes             | Warn        | Unnecessary compat layers, undocumented breaks                         |
| [Corner Cases](Code-Review-Agents/Corner-Cases-Reviewer.md)                     | Real-world assumptions       | Warn        | Time, filesystem, network, encoding assumptions                        |
| [Accessibility](Code-Review-Agents/Accessibility-Reviewer.md)                   | UI/TUI a11y                  | Warn        | Keyboard nav, screen reader, visual accessibility                      |

### Process Meta-Reviewer (Per-Milestone Self-Critique)

In addition to the code-focused reviewers above, the Auditor may invoke a **Process Meta-Reviewer** that critiques _how the milestone was executed_, not the code itself. The meta-reviewer's outputs feed `.ah/process-observations.md`, which the Synthesizer (Learned-Context Supplement above) consumes when building cross-milestone memory.

**Cache-friendly invocation pattern:** instead of spawning a fresh agent that has to re-read the milestone's transcripts and prompts, the meta-reviewer is invoked as a **follow-up message appended to the existing implementation session**. From ACP's perspective the implementation session has already exited; the meta-review reuses the session's transcript via cached prompt prefix and asks the agent to critique its own work. This saves the cost of re-uploading the transcript to a fresh agent and is the dominant cost-saving for this reviewer type — full-transcript re-reads would otherwise dwarf the value the meta-reviewer adds.

**Automated metrics input:** alongside the appended-message critique, the loop driver computes objective metrics from the implementation session's transcript and includes them as structured input to the meta-reviewer:

| Metric                                         | Signal                                                                          |
| ---------------------------------------------- | ------------------------------------------------------------------------------- |
| Time to first edit                             | Long → likely too much exploration before action; prompt may lack file pointers |
| Failed tool invocations (count + dedup'd list) | High → tool documentation gaps or wrong-tool habits                             |
| Repeated identical/near-identical tool calls   | High → agent is confused or backtracking                                        |
| Time to first build / test run                 | Long → verification not prioritized; consider stronger build-first instruction  |
| Total elapsed wall-clock                       | Cross-milestone trend; rising → growing complexity or prompt drift              |
| Context-token utilization                      | High → prompt is bloated or session is too long                                 |

The metrics layer is implemented in the loop driver itself (no LLM cost) and is delivered to the meta-reviewer as a short structured block. The meta-reviewer can then weigh objective signal against its qualitative assessment of the transcript.

**Output schema:** the meta-reviewer emits the same JSON envelope as other reviewers (per the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md)) but with a `process_observations` payload:

```json
{
  "verdict": "advisory",
  "process_observations": {
    "what_worked": [
      "The worked-example commit pointer in the prompt let me skip codebase exploration."
    ],
    "what_did_not": [
      "I spent 4 minutes searching for X — the prompt should have named src/path/to/X."
    ],
    "metrics_summary": "Time-to-first-edit 3:21 (high). 7 failed reads, 4 unique paths. 0 build runs.",
    "suggested_prompt_edits": [
      "Add a 'File map' section to the implementation prompt naming X, Y, Z.",
      "Promote the Test-Co-Location-Convention pointer above the worked-example commit."
    ]
  }
}
```

**Verdict:** the meta-reviewer is **advisory only** — its `verdict` is always `advisory` and never blocks milestone advancement. Its observations accumulate in `.ah/process-observations.md` for the Synthesizer (and optionally the end-of-task Prompt Distiller) to consume.

**Configuration:** the process meta-reviewer is on by default for the PLANNING strategy. It can be disabled via `[loop_driver] process_meta_review = false`.

### Prompt Distiller (Opt-in, End-of-Task)

For Agent Harbor framework developers refining the loop driver's prompt templates: at end-of-task, an optional **Prompt Distiller** agent reads `.ah/process-observations.md` (accumulated across all milestones), the milestone-file diff, and the implementation prompt templates themselves. It produces a draft pull request against the prompt template files (`packages/loop-driver/src/prompts/*.ts` and the equivalent Rust fallback in `crates/loop-driver-poc/src/prompt.rs`) with suggested edits.

**Output:** a branch in the agent-harbor repo plus a Markdown rationale document. Never auto-merged. Intended for the maintainers of the framework, not for end-user task runs.

**Configuration:** opt-in via `[loop_driver] prompt_distiller = true` in `ah.toml`. Default off. When enabled, also requires a writable agent-harbor checkout path in `[loop_driver] framework_repo_path`.

**Why opt-in:** the distiller's edits are general-purpose framework changes whose value depends entirely on having an actual agent-harbor working tree to PR against. Most end users have neither — turning this on by default would add noise to every task run for negligible benefit to anyone but framework maintainers.

### Spec Review Agents (SPEC_WRITING Strategy)

During the SPEC_WRITING strategy, a different set of review agents critically assess the generated specifications. These agents focus on specification quality rather than code quality.

| Agent                 | Focus                    | Blocking | Review Criteria                                                                   |
| --------------------- | ------------------------ | -------- | --------------------------------------------------------------------------------- |
| Business Alignment    | Strategic fit            | Yes      | Does the spec align with stated business goals? Are success metrics measurable?   |
| Technical Feasibility | Implementability         | Yes      | Can the proposed architecture meet requirements? Are there hidden dependencies?   |
| Completeness          | Coverage                 | Yes      | Are there requirements without acceptance criteria? Components without ownership? |
| Consistency           | Cross-document coherence | Yes      | Do all documents use consistent terminology? Do references resolve?               |
| Scope Creep           | Complexity management    | Warn     | Is there unnecessary complexity? Are there features that don't serve the goals?   |
| Security Posture      | Threat coverage          | Warn     | Does the threat model cover all attack surfaces? Are mitigations adequate?        |
| User Experience       | UX coherence             | Warn     | Do user flows make sense? Are edge cases handled gracefully?                      |
| Testability           | Verification coverage    | Warn     | Are acceptance criteria objectively verifiable? Is test strategy adequate?        |

**Spec Review vs Code Review:**

| Aspect            | Spec Review (SPEC_WRITING)         | Code Review (PLANNING/Implementation) |
| ----------------- | ---------------------------------- | ------------------------------------- |
| Input             | Generated specification documents  | Implementation code changes           |
| Output            | Consistency report + corrections   | Review JSON + patches                 |
| Iterations        | 1-5 passes until issues resolved   | Per-milestone review rounds           |
| Blocking criteria | High-severity inconsistencies      | Failed tests, security issues         |
| External research | May consult standards, competitors | Limited to technical references       |

### Review Agent Configuration

```yaml
review_agents:
  # Blocking reviews - must pass for milestone to advance
  - name: goal_adherence
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Goal-Adherence-Reviewer.md
    trigger: 'always'

  - name: test_integrity
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Test-Integrity-Reviewer.md
    trigger: 'always'

  - name: security
    model: sonnet
    blocking: true
    prompt_file: Code-Review-Agents/Security-Reviewer.md
    trigger: 'always'

  # Warning reviews - should be addressed but don't block
  - name: dependency_hygiene
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Dependency-Hygiene-Reviewer.md
    trigger: 'always'

  - name: architecture
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Architecture-Layering-Reviewer.md
    trigger: 'always'

  - name: duplication
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Duplication-DRY-Reviewer.md
    trigger: 'always'

  # Conditional blocking - depends on evidence
  - name: performance
    model: haiku
    blocking: conditional # Only blocks for unbounded growth or clear O(n²)
    prompt_file: Code-Review-Agents/Performance-Reviewer.md
    trigger: 'always'

  - name: concurrency
    model: sonnet # Use stronger model for concurrency
    blocking: false
    prompt_file: Code-Review-Agents/Concurrency-Reviewer.md
    trigger: 'always'

  # Non-blocking suggestions
  - name: idioms
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Idioms-Conventions-Reviewer.md
    trigger: 'always'

  - name: compatibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Compatibility-Policy-Reviewer.md
    trigger: 'always'

  - name: corner_cases
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Corner-Cases-Reviewer.md
    trigger: 'always'

  - name: accessibility
    model: haiku
    blocking: false
    prompt_file: Code-Review-Agents/Accessibility-Reviewer.md
    trigger:
      paths: ['**/*.tsx', '**/*.html', '**/*.css', '**/tui/**/*.rs']
```

### Anti-Halting Commands

```
ah diagnose <PID>

DESCRIPTION
  Analyze a potentially stuck process and generate diagnostic report.

OPTIONS
  --timeout <DUR>              Analysis timeout (default: 30s)
  --output <FILE>              Write report to file
  --json                       Output as JSON
  --include-children           Include child process analysis
```

### Background Process Commands

Commands for interacting with processes that have been moved to the background
due to waiting for user input.

```
ah agent pty-snapshot <COMMAND_ID>

DESCRIPTION
  Display the current PTY state of a backgrounded process. Shows what the
  process would display if it were in the foreground.

OPTIONS
  --json                       Output as JSON with cursor position and attributes
  --rows <N>                   Number of rows to display (default: 24)
  --cols <N>                   Number of columns (default: 80)
```

```
ah agent send-keys <COMMAND_ID> [KEYS]

DESCRIPTION
  Send keystrokes to a backgrounded process's PTY.

OPTIONS
  --enter                      Append Enter key after KEYS
  --ctrl-c                     Send Ctrl+C (SIGINT)
  --ctrl-d                     Send Ctrl+D (EOF)
  --ctrl-z                     Send Ctrl+Z (SIGTSTP)
  --escape                     Send Escape key
  --tab                        Send Tab key

EXAMPLES
  ah agent send-keys cmd-456 "y"          # Send 'y'
  ah agent send-keys cmd-456 "y" --enter  # Send 'y' followed by Enter
  ah agent send-keys cmd-456 --ctrl-c     # Send Ctrl+C to interrupt
  ah agent send-keys cmd-456 --enter      # Just send Enter
```

```
ah agent kill <COMMAND_ID>

DESCRIPTION
  Terminate a backgrounded process immediately.
```

```
ah agent list-background

DESCRIPTION
  List all currently backgrounded processes with their command IDs,
  original commands, and time remaining before auto-termination.

OPTIONS
  --json                       Output as JSON
```

## Configuration

### Full Configuration Schema

```toml
# ah.toml - Long-horizon task execution configuration

[supervisor]
# Enable Manager Agent orchestration
enabled = true

# Model to use for supervisor decisions
model = "sonnet"

# Automatically advance milestones when verification passes
auto_advance = true

# Maximum revision attempts before escalation
max_revisions = 3

# Time before escalating to human
escalation_timeout = "4h"

# Minimum time between supervisor check-ins
check_interval = "5m"

[supervisor.implementation]
# Default agent for implementation work
default_agent = "claude-code"

# Model override for implementation agent
model = "sonnet"

# Maximum session duration before supervisor intervention
max_session_duration = "2h"

[anti_halting]
# Enable anti-halting detection
enabled = true

# Patterns indicating interactive prompts (used for classification)
interactive_patterns = [
  "\\[y/n\\]",
  "\\[Y/n\\]",
  "password:",
  "Password:",
  "passphrase:",
  "Press .* to continue",
  "Are you sure",
  "Enter to continue",
]

[anti_halting.timeouts]
# Base timeout when no progress signals detected
base_timeout = "5m"

# Maximum timeout extension when progress is detected
max_extended_timeout = "30m"

# How much to extend deadline when progress detected
extension_increment = "60s"

# Progress score threshold for extending timeout (0.0-1.0)
progress_threshold = 0.3

# Progress score below which to diagnose early (0.0-1.0)
stuck_threshold = 0.1

# Minimum runtime before checking for stuck state (avoids startup false positives)
min_runtime_before_stuck_check = "30s"

# EWMA smoothing factor (0.0-1.0, higher = more responsive to recent samples)
ewma_alpha = 0.3

# Sample interval for progress signals
sample_interval = "500ms"

# Number of stack samples required for stable-stack detection
stable_stack_samples = 3

[anti_halting.diagnostic_agent]
# Enable diagnostic agent for complex/ambiguous cases
enabled = true
model = "haiku"
timeout = "30s"
# Confidence threshold below which to invoke diagnostic agent
confidence_threshold = 0.7

[code_review]
# Enable automated code review at milestone completion
enabled = true

# Review agents to launch
agents = ["goal_verification", "security_review", "code_quality", "performance_review", "idiom_review"]

# Workspace mode for review agents. In-place reviews default to one active
# reviewer. Isolated reviews default to all reviewers concurrently.
working_copy = "isolated"

# Maximum concurrent reviewer sessions. "auto" means all selected reviewers when
# working_copy is isolated, and 1 when working_copy is in-place.
jobs = "auto"

# Review agents are not stopped by a fixed wall-clock timeout. The supervisor
# watches durable progress signals, stable report files, and process liveness
# instead, so long-running verified fixes can complete.

# Verdicts that block milestone advancement
blocking_verdicts = ["fail"]

[code_review.models]
# Model assignments for review agents
goal_verification = "sonnet"
security_review = "sonnet"
code_quality = "haiku"
performance_review = "haiku"
idiom_review = "haiku"

[loop_driver]
# Agent sessions have no fixed wall-clock deadline by default. Implementation,
# coordination, review, supervision, and synthesis wait for terminal lifecycle
# state, explicit cancellation, or process/transport failure. The loop-driver
# CLI and session-based `ah implement` modes accept an explicit positive
# `--timeout <milliseconds>` operator deadline up to 2147483647; the unbounded case is represented
# by the option being absent and schedules no timer.

# Carry conventions, worked-example commits, and pitfalls forward across milestones via .ah/learned-context.md
learned_context = true

# Maximum size of the learned-context file before the Synthesizer compresses older entries
learned_context_max_tokens = 10000

# Run a process meta-reviewer (appended-message + automated metrics) per milestone
process_meta_review = true

# Off by default. When true, an end-of-task agent suggests edits to the framework's prompt templates.
# Requires a writable agent-harbor checkout; intended for framework maintainers only.
prompt_distiller = false
framework_repo_path = ""

[loop_driver.curated_backlog]
# Path to the persistent backlog file (relative to workspace root)
backlog_path = ".ah/backlog.md"

# Maximum dispatcher iterations within a single dispatcher session before requesting an outer restart
inner_max_iterations = 15

# Maximum fresh dispatcher sessions per task before surfacing as blocked
outer_max_restarts = 8

# Soft cap on context-token utilization; dispatcher requests an outer restart when exceeded
context_budget_tokens = 600000

[research]
# Enable research integration
enabled = true

# Trigger research after N failed revision attempts
trigger_after_revisions = 2

# Model for research agent (problem statement preparation)
agent_model = "sonnet"

# External research targets
external_targets = ["web_search", "chatgpt_deep_research"]

# Browser profile for external AI research
browser_profile = "research-agent"

# Maximum research duration
timeout = "30m"
```

## Integration with Existing Components

### Command Execution Tracing

The anti-halting system builds on [Command Execution Tracing](Command-Execution-Tracing.md):

- Process tree visibility from the command trace shim provides the basis for stuck process detection.
- `CommandStart` and `CommandChunk` events enable output pattern analysis.
- The same IPC infrastructure carries diagnostic requests and responses.

### Agent Time-Travel

Research injection leverages [Agent Time-Travel](Agent-Time-Travel.md):

- `SessionMoment` events mark logical boundaries for research injection.
- `FsSnapshot` restoration ensures the workspace matches the injection point.
- `SessionBranch` creation enables non-destructive exploration with research findings.

### Browser Automation

External research uses [Browser Automation](Browser-Automation/README.md):

- Agent Browser Profiles provide persistent authentication state.
- Playwright automation navigates research platforms.
- Response extraction handles dynamic content.

## CLI Integration

Individual steps of the long-horizon execution loop are available as standalone CLI commands for manual invocation and debugging:

- **`ah code`** — Launch an implementation agent (Step 1). Equivalent to `ah agent start` with native task executor. See [CLI.md § Code](CLI.md#21-code-ah-code).
- **`ah review`** — Run automated code review agents on current changes or specific commits (Step 3). See [CLI.md § Review](CLI.md#22-review-ah-review).
- **`ah milestone check`** — Verify milestone completion gates: structural lint, deliverable completeness, and verification criteria (Step 4 gates). See [CLI.md § Milestone Verification](CLI.md#23-milestone-verification-ah-milestone).
- **`ah milestone list`** / **`ah milestone status`** — Inspect milestone progress without running the full loop.
- **`ah codex`**, **`ah claude`**, etc. — Launch specific agents directly with MCP convenience flags (`--github`, `--puppeteer`, `--desktop`, etc.). See [CLI.md § Direct Agent Launchers](CLI.md#20-direct-agent-launchers-ah-codex-ah-claude-).

These commands use the same agent infrastructure as the loop driver and can be composed to manually drive a long-horizon workflow step by step.

## Example: Executing a Plan.org Plan

The following example demonstrates end-to-end long-horizon execution:

```bash
# Start the long-horizon execution loop on a development plan
ah long-horizon run specs/MVP.milestones.org

# Or with explicit configuration
ah long-horizon run specs/MVP.milestones.org \
  --impl-agent claude-code \
  --review-working-copy isolated \
  --review-jobs auto \
  --max-retries 3
```

The `ah long-horizon run` command:

1. Parses the milestone file to determine the current milestone
2. Starts the execution loop (Steps 1-4 as described above)
3. Prepares workspaces, then launches agents via the configured transport
   (the v1 POC uses `ah acp` sessions)
4. Continues until all milestones complete, human intervention is requested, or a fatal error occurs

### Version 1 Limitations

The initial Rust loop driver POC (v1) has the following limitations:

- **No Start-Up Agent**: Tasks go directly to implementation without strategy selection.
- **No Research Agent**: The auditor will detect abandonment but cannot invoke external research. Instead, it will flag the situation for human intervention.
- **Limited review fan-out**: Workspace-isolated concurrent reviews require an
  available isolation provider; otherwise the POC defaults to one in-place
  reviewer unless the operator explicitly overrides the job count.
- **Single Implementation Agent**: Multi-agent collaboration on parallel sub-tasks is not supported.
- **No Human Feedback API**: Only synchronous NOTIFY_MANAGEMENT is available.
- **Direct ACP Only**: Must use local ACP sessions; no REST API integration.

### Planned for Next Iteration (TypeScript Loop Driver)

The next iteration addresses these limitations with a TypeScript-based loop driver that implements the [Architectural Layers](#architectural-layers) design:

**Platform Integration (using Agent Harbor API)**:

- **REST API-Based**: Full integration with Agent Harbor REST API for session management.
- **Task/Session Model**: Proper task entity (user's unit of work) with multiple sessions per task.
- **Human Feedback API**: Asynchronous feedback during loop execution (task-centric).

**Orchestration Logic (TypeScript layer)**:

- **Start-Up Agent**: Meta-agent for strategy selection and loop customization. The start-up agent is given a directory where it can write customizations.
- **Execution Strategies**: ONE-OFF, PLANNING, RESEARCH, CUSTOM LOOP, and SPEC_WRITING modes.
- **Loop State in Files**: Strategy-specific state (iteration count, phase, custom config) stored in `.ah/loop-state/` directory as JSON files—not in the database.
- **Loop Customization**: Start-Up Agent can modify loop implementation for task-specific patterns. The JSON/filesystem approach offers full flexibility for arbitrary customizations.

See [../milestones/Long-Horizon-Loop-Driver.plan.org](../milestones/Long-Horizon-Loop-Driver.plan.org) for the detailed implementation plan.

## Security Considerations

- **Research agent isolation**: External research queries are sanitized to avoid leaking sensitive code.
- **Review agent sandboxing**: Concurrent review agents should work in separate
  isolated writable workspaces when an isolation provider is available. A
  reviewer's cleanup token is retained until its report and patch are archived,
  and consumed then; a terminal status alone does not release the workspace
  (`finished` still holds it).
- **Credential protection**: Research browser profiles use isolated credential stores.
- **Audit logging**: All supervisor decisions and interventions are logged for compliance.

## Performance Considerations

- **Concurrent reviews**: Isolated review agents run concurrently to minimize milestone boundary latency.
- **Incremental verification**: Only run changed test suites when possible.
- **Research caching**: Cache external research results to avoid redundant queries.
- **FsSnapshot efficiency**: Use CoW providers (ZFS/Btrfs/AgentHarborFS) for fast session forking.

## Future Work

- **Learning from history**: Train models on successful milestone completions to improve supervisor decisions.
- **Multi-agent collaboration**: Allow multiple implementation agents to work on parallel sub-tasks within a single iteration.
- **Distributed multi-machine execution models**: Beyond simultaneous leader/follower multi-OS testing ([Multi-OS-Testing.md](Multi-OS-Testing.md)), long-horizon campaigns actively explore **Reprobuild distributed builds** across fleet hosts and **live session migration across machines** ([Session-Leadership-Migration.md](Session-Leadership-Migration.md) and [Native-Session-Migration.md](Native-Session-Migration.md)) so a long-running task can hand off execution or offload cross-OS builds seamlessly.
- **Continuous research monitoring**: Background research on trending issues affecting the codebase.
- **Custom review agents**: User-defined review agents for domain-specific quality criteria.
- **Integration with issue trackers**: Automatically create/update issues based on review findings.
- **Feedback analytics**: Track response times and common patterns to improve feedback request design.
- **Conditional feedback**: Only ask questions if certain conditions are met during execution.
- **Batch feedback**: Multiple questions in a single feedback request for related decisions.

## References

- [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md) - Milestone file format specification for tracking implementation progress
- [Spec-Writing.md](Spec-Writing.md) - Automated specification writing process for SPEC_WRITING strategy
- [Implementation-Agent.md](Implementation-Agent.md) - Implementation agent prompt specification
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md) - Anti-halting measures applied by infrastructure
- [Code-Review-Agents/](Code-Review-Agents/) - Code review agent specifications
- [Agent-Browsers/Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md) - Browser profile convention for authenticated research
- [Browser-Automation/](Browser-Automation/) - Playwright automation for external AI services
- [../milestones/Long-Horizon-Loop-Driver.plan.org](../milestones/Long-Horizon-Loop-Driver.plan.org) - Implementation status tracking
- [long-horizon-execution-gaps.milestones.org](../milestones/long-horizon-execution-gaps.milestones.org) - Implementation gaps milestones
- [REST-Service/API.md](REST-Service/API.md) - REST API specification for session management
- [AI Development Guide](../ah-lib/guides/AI-Development-Guide.md) - Planning and implementation best practices for agents
- [Sub-Agent Milestone Execution](../ah-lib/workflows/subagent-milestone-execution.md) - Lightweight sub-agent execution pattern

## Planned Changes: Graph-Backed Loop Modes

☐ Implement rigid/smart control flow as shipped graph templates without changing
phase order, quality gates, defaults, consent, or decision-agent costs. Add
`--loop=custom`: the Manager chooses/adapts/authors a graph program in a prepared
SDK workspace. Keep program mode's general code path on the same operation API;
compare both before deciding on consolidation. See
[Graph Workflows](Graph-Workflows.md#loop-modes-and-shipped-graphs).
