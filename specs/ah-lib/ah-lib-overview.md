# Agent Harbor Standard Library (`ah-lib`) Overview

<!-- cspell:words agentharborfs remount remounting subagent subagents vacuity wireframing -->

## Authoritative Requirements

Namespace `AHLIB`.

<a id="ahlib-areq1"></a>

### AHLIB-AREQ1: ah-lib carries world data, updated independently of Agent Harbor releases behind a stable, versioned contract `[status:approved]`

Stated by the operator on 2026-12-08:

> "I've recently asked for a new type of resource to be added which updates
> independently of agent harbor. This are data file that describe the reality
> of the world outside of agent harbor. Our browser automation scripts can also
> fall under this resource. ... I think it should be part of ah-lib (or ah-lib
> is this resource - there is little downside to updating prompts and scripts
> as long as we have a stable contract between agent harbor and ah-lib)"

and, the same day:

> "Capability facts stemming directly from the software code stay in our static
> model. But what are the latest models of the upstream LLM providers and their
> prices changes over time, so it belongs to this new resource."

ah-lib carries **world data**: data files describing the world outside Agent
Harbor, such as the upstream LLM providers' current models and their prices,
and browser-automation scripts. World data is updated independently of Agent
Harbor releases, behind a stable, versioned contract between Agent Harbor and
ah-lib: each data kind has a schema version, and Agent Harbor refuses a schema
version it does not know and reports it, never guessing at its meaning. Facts
that stem from an agent's own code stay in the
[Agent Capability Model](../Agent-Capability-Model.md#configuration-facet)'s
static records.

Rationale: the providers' models and prices change over time, independently
of Agent Harbor's releases (the operator's words above).

Observed when it holds: a provider's new model or price reaches a running
Agent Harbor by updating ah-lib alone.

## 1. Overview & Purpose

The **Agent Harbor Standard Library (`ah-lib`)** is the canonical collection of runtime assets, prompt topologies, reference guides, procedural skills, and executable loop drivers shipped with Agent Harbor. It forms the foundational operating environment for both autonomous third-party agents (Claude Code, Codex, OpenCode, Gemini, Cursor) and the higher-level orchestration loops.

`ah-lib` establishes a structured boundary between fixed platform primitives (process isolation, credential security, sandboxing, session state) and dynamic agent behaviors. It ensures that agents operating within an Agent Harbor workspace adhere to strict engineering standards: Spec-Driven Development, real integration boundaries without unneeded mocks, high-assurance verification (mutation testing and anti-vacuity guards), and gate-enforced milestone closure.

This document specifies the architecture, directory topology, delivery mechanisms, and materialization contracts of `ah-lib`.

---

## 2. Directory Topology & Resource Taxonomy

`ah-lib` resources are organized into four distinct operational classes:

```
ah-lib/
├── AH-lite-system-prompt.md               # Root workspace overlay system prompt
├── AH-full-system-prompt.md               # Root autonomous engineer system prompt
├── AGENTS.md                              # Workspace developer guidance for ah-lib maintenance
│
├── roles/                                 # Role-specific system prompts (Tier 1)
│   ├── implementation/                    # [lite-prompt.md, full-prompt.md]
│   ├── supervisor/                        # [lite-prompt.md, full-prompt.md]
│   ├── reviewer/                          # [lite-prompt.md, full-prompt.md]
│   ├── auditor/                           # [lite-prompt.md, full-prompt.md]
│   ├── research/                          # [lite-prompt.md, full-prompt.md]
│   └── planning/                          # [lite-prompt.md, full-prompt.md]
│
├── agents/                                # Canonical agent personas and situation prompts
│   ├── Implementation-Agent.md            # Implementation worker persona
│   ├── Manager-Agent.md                   # Long-horizon manager persona
│   └── manager/                           # Event-triggered Manager decision prompts
│
├── workflows/                             # Ephemeral task prompt templates (Tier 2) & CLI step definitions
│   ├── milestone-execution/               # implementation.md, coordination.md, supervision.md, program-authoring.md
│   ├── iterative-planning/                # Step definitions for plan refinement
│   ├── issue-hunting/                     # Hunt, check, confirm and campaign prompts for issue hunting
│   ├── refinement-domains/                # Domain-specific refinement prompts (spec, plan, research)
│   ├── spec-refinement/                   # Multi-stage external-design-review prompts
│   ├── design/                            # Visual design exploration, review, and finalization prompts
│   └── implement.ts, research.ts, ...     # Generalized Workflow Engine CLI routers
│
├── review-agents/                         # Multi-lens adversarial code review personas
│   ├── Shared-Review-Harness.md           # Universal reviewer schema and execution protocol
│   ├── Code-Review-Agents-Overview.md     # Reviewer catalog and selection guide
│   ├── Security-Reviewer.md               # Privilege boundaries, injection, secret shielding
│   ├── Test-Integrity-Reviewer.md         # Real boundaries, vacuity guards, mutation proofs
│   ├── Architecture-Layering-Reviewer.md  # Modularity and dependency boundaries
│   └── ... (18 specialized review lenses)
│
├── guides/                                # Authoritative engineering & design standards
│   ├── AI-Development-Guide.md            # End-to-end lifecycle: Research -> Spec -> Plan -> Implement -> Review
│   ├── Spec-Driven-Development.md         # Living ground truth, wiki organization, greppable milestone IDs
│   ├── Authoring-Prose-For-Agents.md      # Token efficiency, associative density, unambiguous instructions
│   ├── Content-Authoring-Guide.md         # Universal Diátaxis docs, copywriting, anti-AI-slop & llms.txt standards
│   ├── Testing-Architecture.md            # Integration test infrastructure and mock exceptions
│   ├── Iterative-Planning-Pattern.md      # Milestone decomposition and dependency mapping
│   ├── Recording-Issues.md                # Standardized bug reporting format in issues/
│   ├── Provisional-Issues.md              # Suspected defect → adversarial test → regression test
│   ├── Visual-Design-Iteration.md         # Visual frontend and design review workflow
│   └── Commercialization-And-Marketing-Playbook.md # Commercial positioning and pricing playbooks
│
├── skills/                                # Built-in procedural capability guidelines (one entry file per skill)
│   ├── Agentic-Development-With-Agent-Harbor.md # Sole entry point for driving ah from an agent; routes to:
│   ├── agentic-development/               # One page per topic: sessions, notifications, observing runs, cleanup, ...
│   ├── Desktop-Automation.md              # GUI automation, OS input control, accessibility hooks
│   ├── Blind-Persona-Testing.md           # Unprimed black-box UX testing simulations
│   ├── Figma-Wireframing.md               # Figma MCP inspection and component verification
│   └── ... (Design, Marketing, Accounting, VM Onboarding)
│
├── specs/                                 # Machine-readable schemas and format definitions
│   ├── Milestones-Files.md                # Authoritative .milestones.org schema and verification fields
│   └── Feature-Catalog.md                 # Feature mapping schema and provenance tags (:origin:)
│
├── templates/                             # Scaffolding templates
│   ├── Authoritative-Requirements.md      # Executive requirements template
│   ├── Commercial-Terms-Quote-And-SLA.md  # Enterprise SLA and pricing template
│   ├── Rollout-Roadmap.md                 # Progressive deployment template
│   └── Website-Information-Architecture.md # Sitemap and UI hierarchy template
│
├── extras/                                # First-class bundled extensions
│   └── figma-wireframing/                 # Shipped Figma MCP + credential mapping + skill
│
├── world-data/                            # World data (AHLIB-AREQ1), one directory per data kind (§5)
│   └── providers/                         # Provider model catalogs: <provider>.toml
│
└── loops/                                 # Generalized Workflow Engine loop drivers (TypeScript)
    ├── milestone-execution.ts             # Core supervision, review, and coordination driver
    ├── smart/                             # Manager-injected judgment loop
    ├── program/                           # Manager program-authoring loop
    ├── agentic/                           # Autonomous supervisor loop
    ├── rigid/                             # Fixed iteration loop
    └── subcommands/                       # CLI loop sub-steps (apply-findings, review-only, status)
```

> [!NOTE]
> **Comprehensive File-by-File Catalog**: For the complete, normative inventory detailing the contract, inputs, and outputs of every single file in `ah-lib`, consult the companion specification: [**`specs/ah-lib/ah-lib-file-inventory.md`**](ah-lib-file-inventory.md).

### Resource Taxonomy

| Class                              | Purpose                                                                            | Primary Directory                        | Consumed By                             |
| ---------------------------------- | ---------------------------------------------------------------------------------- | ---------------------------------------- | --------------------------------------- |
| **Control & Persona Assets**       | Define agent operating identities, invariant rules, and ephemeral task parameters. | `roles/`, `workflows/`, `review-agents/` | LLM APIs & Agent CLI launchers          |
| **Reference & Educational Assets** | Authoritative guidelines, format schemas, and procedural instructions.             | `guides/`, `skills/`, `specs/`           | Agents via file-reading tools           |
| **Executable Orchestration Code**  | Deterministic TypeScript loop engines and workflow routers.                        | `loops/`, `workflows/*.ts`               | Generalized Workflow Engine (`ah exec`) |
| **World Data**                     | Versioned data describing the world outside Agent Harbor (AHLIB-AREQ1, §5).        | `world-data/`                            | Agent Harbor's world-data loader        |

---

## 3. Two-Tier Prompt Architecture & Delivery Modes

Agent Harbor enforces a strict separation of concerns between static system instructions and dynamic task context.

### The Two Tiers

1. **Tier 1: Static System Prompt (`roles/<role>/` or root `AH-*.md`)**:
   - Establishes persona, invariant boundaries (never edit `:status: completed` by hand, zero frivolous mocks, require mutation proofs), and available `ah` commands.
   - Remains static across turns and sub-sessions.
   - **KV-Cache Optimization**: When passed via dedicated system prompt channels, modern LLM APIs (Anthropic Prompt Caching, OpenAI Prefix Caching) achieve 90%+ cache hit rates.
   - **Instruction Hierarchy**: Instructions housed in the `system` role enjoy stronger anti-tamper and prompt-injection resistance than instructions in the `user` role.
2. **Tier 2: Dynamic Task Turn Prompt (`workflows/**/\*.md`)\*\*:
   - Contains run-specific parameters (`{{MILESTONE_ID}}`, `{{MILESTONE_FILE}}`, `{{GUIDANCE}}`, diff summaries).
   - Injected into the conversation as the ephemeral initial user turn.

### Delivery Modes & Adapter Capabilities

Configured via `[prompts]` in `config.toml` (see [`specs/Configuration.md`](../Configuration.md#prompts-section)):

| Mode             | Behavior                                                                                                                             | Mechanism / CLI Flag                                           | Adapter Requirement               |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------- | --------------------------------- |
| `auto` (default) | Probes adapter capabilities. Uses `lite` if append is supported; `full` if replace is supported; otherwise falls back to `assembly`. | Dynamic probe.                                                 | None (always succeeds).           |
| `lite`           | Appends workspace operational rules to the agent's built-in system prompt.                                                           | `--append-system-prompt <file\|text>`                          | `Capability::AppendSystemPrompt`  |
| `full`           | Replaces the agent's system prompt with Agent Harbor's autonomous engineer prompt.                                                   | `--system-prompt <file\|text>` or `--instruction <file\|text>` | `Capability::ReplaceSystemPrompt` |
| `assembly`       | Bypasses system prompt flags; prepends instructions into the initial user prompt turn inside `<system_instructions>` tags.           | Stdin / Positional Arg                                         | Universal fallback.               |

---

## 4. Prompt-as-Index & Sandbox Materialization

### The Prompt-as-Index Model

Rather than translating markdown documentation into fragile vendor-specific tool schemas, `ah-lib` employs the **prompt-as-index** paradigm:

- The system prompt lists key standards and guides ([`ah-lib/guides/*`](../../ah-lib/guides), [`ah-lib/skills/*`](../../ah-lib/skills)).
- The runtime materializes `ah-lib` at a known path in the workspace (e.g. `.ah/ah-lib`).
- When an agent requires procedural details (e.g. desktop automation or writing non-vacuous tests), it consults the materialized file on demand using its native file-reading tools.

### Zero-Copy Sandbox Remounting

In isolated sandbox environments ([AgentHarborFS](../AgentHarborFS/AgentHarborFS.md), macOS FSKit, Linux mount namespaces, WinFsp):

- The platform remounts or bind-mounts the host's active `ah-lib` directory read-only into `.ah/ah-lib` inside the sandbox root.
- This provides instant, zero-copy, read-only access for child agent processes without polluting git tracking or copying files across disks.

### Synergy with Agent Harbor Extensions ([`specs/Extensions.md`](../Extensions.md))

Agent Harbor maintains a clear distinction between standard library assets and dynamic add-ons:

- **`ah-lib` Reference Assets**: Core engineering guides, schemas, and base capability instructions bundled with every distribution.
- **Agent Harbor Extensions (`[extensions]`)**: Modular, project/team/tenant-scoped extensions (`extension.toml`) providing MCP servers, external tools, sealed credentials, and agent-native skill files (e.g. `figma-wireframing`).

> [!TIP]
> **Agentic Performance Evaluation**: The platform evaluates whether prompt-indexed reference files or vendor-native skill files (materialized via the Extensions pipeline) achieve superior task completion rates and token efficiency across models.

---

## 5. World Data (`world-data/`)

Serves: AHLIB-AREQ1.

World data is the part of `ah-lib` that Agent Harbor reads as data: facts
about the world outside Agent Harbor that change on the world's schedule, not
on Agent Harbor's. Each **data kind** is one directory under `world-data/` with
one schema. The kind defined today is `providers/`, the provider model
catalogs. Browser-automation scripts are world data too (AHLIB-AREQ1); they
become a data kind of their own, with their own schema, when they move into
`ah-lib`.

### The contract

- **Schema identifier and version in every file.** Each file names its data
  kind (`schema`, e.g. `provider-models`) and that kind's schema version
  (`schema-version`, an integer). A change that a reader of the previous
  version can ignore (a new optional field) keeps the version; any other
  change is a new version.
- **An unknown version is refused and reported, never guessed at.** A file
  whose schema or schema version the running Agent Harbor does not read, that
  does not parse, or that breaks the rules of its schema version (a tier
  naming a model the catalog does not list, a file not named after its
  provider), is not used. The operation that needed it reports the file, its
  schema and version and the versions this Agent Harbor reads (for the model
  tiers, a launch report line), and the data that file would have replaced
  stays in effect: the same file from the next layer down the overlay chain,
  ending at the copy embedded in the release. The embedded copy ends the
  chain even when a base `ah-lib` is configured (which replaces the embedded
  copy of every other asset), because it is the one copy certain to carry a
  schema version the running Agent Harbor reads. Keys a reader of the file's
  version does not know are ignored, which is what lets a new optional field
  keep the version.
- **Read through the ah-lib overlay chain.** World data is read through the
  ah-lib overlay chain the trusted configuration layers select
  ([Packaging.md § Customization](../Packaging.md#customization),
  [Configuration.md § `[ah-lib]` Section](../Configuration.md#ah-lib-section)),
  like every other `ah-lib://` asset. Every use reads the current files, so a
  catalog updated in an overlay or in the selected `ah-lib` directory applies
  from its next use, with no Agent Harbor rebuild or release.
- **Each fact carries its date and source.** A fact (a model, its tier, its
  price) records when it was last checked (`as-of`, a date) and where it was
  read (`source`: a URL, or the installed artifact it came from, such as a
  harness's own model catalog file).
- **Each catalog states its refresh interval.** A catalog names how often its
  facts must be rechecked (`refresh-interval-days`). The world-data freshness
  check reports a catalog holding a fact whose `as-of` is older than that
  interval. Stale data stays in use; the check only reports it. It checks
  the copy of each catalog in effect (a refused copy is not in use, and the
  loader reports it), against a day its caller gives
  (`ah_world_data::check_provider_catalog_freshness`).

### Provider model catalogs (`world-data/providers/<provider>.toml`)

One file per upstream LLM provider (schema `provider-models`). It lists the
provider's current models, each with its price and its `as-of` and `source`,
and the models that fill each model tier (`fast`, `balanced`, `strongest`), in
order of preference. The tier resolver of the Shared Agent Configuration reads
the tiers
([Session-Settings.md § Model and reasoning effort](../Shared-Agent-Configuration/Session-Settings.md#model-and-reasoning-effort));
which of those models an agent version can select is a static fact of the
[Agent Capability Model](../Agent-Capability-Model.md#configuration-facet),
not world data. For example, the OpenAI catalog's tiers as of 2026-12-08,
which Codex resolves to: `fast` `gpt-6-luna`, `balanced` `gpt-6.1-sol`,
`strongest` `gpt-6-astra`.

Schema version 1 of `provider-models`:

| Key                                                     | Meaning                                                                                                                                                                                                     |
| ------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `schema`, `schema-version`                              | `"provider-models"`, `1`.                                                                                                                                                                                   |
| `provider`                                              | The provider (`openai`, `anthropic`, `google`); the file is named `<provider>.toml`. A provider name is lowercase ASCII letters, digits and `-`.                                                            |
| `display-name`                                          | Optional.                                                                                                                                                                                                   |
| `refresh-interval-days`                                 | How often the catalog's facts must be rechecked (at least 1).                                                                                                                                               |
| `[[models]]`                                            | One per current model: `id`, optional `aliases` (other names the model is selected by, such as Claude Code's `haiku`; every id and alias is unique in the file), optional `description`, and the fact keys. |
| `[models.price]`                                        | Optional (a price with no source is left out, not guessed): USD per million tokens, `input` and `output`, optional `cached-input` and `cache-write`, and the fact keys.                                     |
| `[tiers.fast]`, `[tiers.balanced]`, `[tiers.strongest]` | Optional: `models`, a non-empty list of the catalog's model ids or aliases in order of preference, and the fact keys.                                                                                       |
| Fact keys                                               | `as-of` (a TOML local date), `source` (non-empty), optional `note` (a qualification, such as a price's prompt-length band).                                                                                 |

One catalog serves every launcher of its provider: a launcher takes, per
tier, the first listed model its own catalog offers. For example Google's
`fast` lists `gemini-4-hydrogen` (Antigravity CLI's fast model, per the
operator on 2026-12-07; agy 1.5.18 offers it as `gemini-4-hydrogen-low`,
one of the model's aliases) before `gemini-3.1-flash-lite` (Gemini CLI's, which
offers no Gemini 4 model).

---

## 6. Program Mode: Ready-to-Run Scaffold Project

In Program Mode (`ah implement --loop=program`), the Manager agent does not author orchestration code from a blank slate. Instead, `prepareAuthoringWorkspace()` scaffolds `.ah/program-authoring/` as a **complete, runnable project**:

```
.ah/program-authoring/
├── package.json              # Runnable npm scripts: "start", "build:ui", "test", etc.
├── vite.ui.config.ts         # Vite bundler config compiling src/ui into dist/ui.js
├── README.md                 # Architecture guide for the Manager agent
├── src/
│   ├── index.mjs             # Default campaign orchestrator (wires the lifecycle together)
│   ├── research.mjs          # Feature discovery & catalog mapping (completeness convergence)
│   ├── spec.mjs              # Specification drafting & soundness refinement
│   ├── plan.mjs              # Milestone planning & topological dependency sequencing
│   ├── implement.mjs         # Milestone loop (implementer turn, coordinator audit, reviewer round, supervisor gate)
│   ├── review.mjs            # Multi-lens adversarial review harness (Shared-Review-Harness)
│   ├── common.mjs            # SDK helpers and role system prompt resolution
│   └── ui/                   # Custom SolidJS task progress indicator components
│       ├── index.tsx         # Exports TopBarIndicator and ProgressPopup
│       ├── TopBarIndicator.tsx # Compact status indicator mounted in top breadcrumb bar
│       ├── ProgressPopup.tsx   # Expanded detail modal mounted on user demand
│       └── types.ts          # Strongly typed custom state interface
├── dist/
│   └── ui.js                 # Compiled standalone ESM bundle served to WebUI
├── node_modules/             # @agent-harbor/sdk, @agent-harbor/workflow-sdk, solid-js
└── (checked-out ah-lib/)     # workflows/, review-agents/, roles/, guides/, specs/
```

### The AI Development Guide Spelled Out as Code

The source files under `src/` implement the [AI Development Guide](../../ah-lib/guides/AI-Development-Guide.md) directly as modular, richly commented TypeScript/JavaScript code:

1. **Understand Patterns**: The Manager agent reads `src/` to learn how to drive Agent Harbor using `@agent-harbor/workflow-sdk`.
2. **Execute or Augment**: The Manager can execute the default workflow immediately (`npm start`) or modify specific modules (e.g. customizing reviewer lenses or supervisor decision thresholds) before launching.

### Custom SolidJS Progress Indicator Components (`src/ui/`)

Workflows running under `--loop=program` can provide bespoke visual representations of their custom execution topology ([`specs/UI-Introspection-and-Steering-Broker.md`](../UI-Introspection-and-Steering-Broker.md) §5):

1. **TopBarIndicator (`src/ui/TopBarIndicator.tsx`)**: Mounted into the compact indicator slot in the WebUI's top breadcrumb bar. Renders custom stage chips, micro progress meters, or live test counters.
2. **ProgressPopup (`src/ui/ProgressPopup.tsx`)**: Mounted inside the expanded modal when the operator clicks the top-bar indicator. Renders custom DAG visualizers, stage-by-stage status cards, and interactive controls.
3. **Reactive State Channel**: The workflow script calls `workflow.setIndicatorState(data)` in `@agent-harbor/workflow-sdk`, which streams updates over SSE (`/api/v1/ui/stream`) directly into the SolidJS component's reactive `props.state()` signal accessor without full page reloads.

---

## 7. Runs That Stay on the Loop Driver

`ah implement` runs on the **Generalized Workflow Engine** (`ah exec implement` / `ah-lib/workflows/implement.ts`), with two exceptions ([`specs/CLI/ai-workflow.md`](../CLI/ai-workflow.md)). Each names behavior the engine has no equivalent for, and both run `packages/loop-driver/`:

- **`--milestone-strategy backlog`**, also when `auto` picks it because the first selected milestone has `:complexity: large`: the curated-backlog sub-agent loop.
- **`--mode transparent`**: `ah` copies the driver into `.ah/workspace-driver/`, so that it can be edited for the run.

`--loop agentic` is affected by neither: it launches a supervising agent and never uses the loop driver.

These ways to change a run do not move it to the loop driver by themselves:

- Programmatic inspection and modification: `--loop=program`.
- Workflow and prompt customization: `--ah-lib-overlay`.

---

## 8. Automated Testing Architecture

Per [**`docs/contributors/Designing-Automated-Tests.md`**](../../docs/contributors/Designing-Automated-Tests.md):

- **Only the LLM server is mocked.**
- Filesystem operations, compiler builds, process launches, and sandbox mountings run for REAL.
- End-to-end integration tests execute through [`crates/llm-api-proxy`](../../crates/llm-api-proxy), asserting that real agent binaries (Claude Code, Codex, OpenCode) receive static system prompts via CLI flags, fall back to `<system_instructions>` when unsupported, and successfully read materialized `ah-lib` guides.

---

## 9. Cross-Reference Table

| Topic                                  | Primary Governing Specification                                                                              |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| **File Inventory & Asset Catalog**     | [`specs/ah-lib/ah-lib-file-inventory.md`](ah-lib-file-inventory.md)                                          |
| **System Prompt Delivery & Config**    | [`specs/Configuration.md`](../Configuration.md#prompts-section)                                              |
| **Add-on Tools, MCPs, and Extensions** | [`specs/Extensions.md`](../Extensions.md)                                                                    |
| **ah-lib Overlay Chain**               | [`specs/Packaging.md`](../Packaging.md#customization)                                                        |
| **Model Tiers from World Data**        | [`Session-Settings.md`](../Shared-Agent-Configuration/Session-Settings.md#model-and-reasoning-effort)        |
| **Workflow Step Templates**            | [`specs/Workflows.md`](../Workflows.md)                                                                      |
| **Long-Horizon Orchestration & Roles** | [`specs/Long-Horizon-Task-Execution.md`](../Long-Horizon-Task-Execution.md)                                  |
| **Packaging & Distribution**           | [`specs/Packaging.md`](../Packaging.md)                                                                      |
| **Milestone File Schema**              | [`ah-lib/specs/Milestones-Files.md`](../../ah-lib/specs/Milestones-Files.md)                                 |
| **Testing Philosophy**                 | [`docs/contributors/Designing-Automated-Tests.md`](../../docs/contributors/Designing-Automated-Tests.md)     |
| **Implementation Campaign**            | [`milestones/AH-Lib-Prompt-Delivery.milestones.org`](../../milestones/AH-Lib-Prompt-Delivery.milestones.org) |

## Planned Changes: Enabled Practices

☐ Assemble system prompts at session creation from the base full/lite prompt,
the role prompt, and the `[[prompt_fragments]]` of the session's resolved
Extension set, through one assembly function used by every launch path. The
assembled prefix is snapshotted and stable across turns in that session.
Selectable methodology guidance moves out of the base and role prompts into the
practices that own it; mandatory platform and workflow rules remain in the base.

☐ Ship the standard practices as built-in Extensions under
`ah-lib/extensions/<name>/` (`ah-lib://extensions/<name>`): spec-driven
development, feature branches, the agents branch workflow (with its promotion
schedule), reprobuild, and the workspace Coordinator (a persistent-agent part).
Project-specific infrastructure stays in overlays.
See [Enabled Practices](../Enabled-Practices.md) and
[Server-Initiated Workflows](../Server-Initiated-Workflows.md).

## Planned Changes: Graph Templates and Custom Authoring

☐ Ship rigid/smart graph templates, typed builders, operation adapters, and a
custom authoring workspace using program mode's SDK/example preparation. Both
custom graphs and general programs use shared durable operations; scripts remain
opaque graph nodes. See [Graph Workflows](../Graph-Workflows.md).
