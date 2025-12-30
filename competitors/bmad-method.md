# BMad Method / BMad Core (`bmad-method`) — Competitor Notes

<!-- cspell:ignore BMAD BMad bmad kayvan docusaurus pbkdf2 sha256 -->

Sources inspected (fetched `2025-12-30`):

- Repo: <https://github.com/bmad-code-org/BMAD-METHOD> (shallow cloned to `/tmp/bmad_method_repo` @ `484990de5033fa906be6d3e490bdb5f4e7e63127`)
- Docs entrypoint: `docs/index.md`
- Key docs/files reviewed:
  - `README.md`, `CHANGELOG.md`
  - `docs/modules/core/document-sharding-guide.md`, `docs/modules/core/core-tasks.md`, `docs/modules/core/party-mode.md`
  - `docs/modules/bmm-bmad-method/quick-start.md`, `docs/modules/bmm-bmad-method/index.md`
  - `src/core/tasks/workflow.xml`, `src/core/tasks/validate-workflow.xml`, `src/core/tasks/review-adversarial-general.xml`
  - `src/modules/bmm/workflows/workflow-status/init/instructions.md`, `src/modules/bmm/workflows/workflow-status/workflow.yaml`
  - `src/modules/bmm/workflows/1-analysis/create-product-brief/workflow.md` (step-file architecture)
  - `src/core/module.yaml`, `src/modules/bmm/module.yaml`

## What they lead with (product angles)

- “AI-driven agile development” with a **team of specialized agents** (PM/Architect/Dev/UX/Test/SM/etc.) plus guided workflows across phases (repo README).
- **Scale-adaptive planning tracks**:
  - Quick Flow (minimal planning),
  - BMad Method (PRD + UX + Architecture),
  - Enterprise Method (adds governance/security/DevOps/testing) (repo README; `docs/modules/bmm-bmad-method/quick-start.md`).
- A modular “platform” built on **BMad Core** (Collaboration Optimized Reflection Engine) with a “Builder” module to create/share custom content (repo README; `docs/modules/bmb-bmad-builder/custom-content.md`).
- **Durable, file-based artifacts** and mechanisms to keep long workflows “on the rails”: workflow status file, step files, document sharding, validation checks (docs + source).

## Core workflow primitives (UX + harness)

### Installer → `_bmad/` project substrate

- Install via `npx bmad-method@alpha install` (v6) and it creates a project-local `_bmad/` folder plus an output directory (default `_bmad-output/`) (repo README; `docs/installing-bmad.md`).
- Module config includes explicit paths for:
  - `planning_artifacts` (phase 1–3),
  - `implementation_artifacts` (phase 4),
  - `project_knowledge` (long-lived docs/references) (`src/modules/bmm/module.yaml`).

### Workflow “OS” (structured execution engine)

The most distinctive primitive is an explicit **workflow execution engine** that treats workflows as structured programs (`src/core/tasks/workflow.xml`):

- Strict mandates: read complete workflow files, execute every step in order, never skip, and save at every `template-output` checkpoint.
- Interactive gating: at `template-output`, the engine saves output, shows content, and asks the user to continue (or enter YOLO mode); supports invoking other workflows/tasks.
- Built-in protocol `discover_inputs`: a “smart retrieval” system that detects whole docs vs sharded docs and supports load strategies (`FULL_LOAD`, `SELECTIVE_LOAD`, `INDEX_GUIDED`).

### Step-file architecture for long workflows

Some workflows are implemented as **micro-step files** with “just-in-time loading” (`src/modules/bmm/workflows/1-analysis/create-product-brief/workflow.md`):

- Only the current step file is loaded; future steps are forbidden to load until directed.
- State tracking in output frontmatter (e.g., `stepsCompleted`) to support resumption and prevent skipping.
- Append-only document building and “halt at menus until user chooses Continue”.

### Status-file router (“what should I do now?”)

- `workflow-init` scans the project for existing artifacts/codebase state, chooses track (or recommends), then creates a durable status file (default `bmm-workflow-status.yaml`) that subsequent `workflow-status` calls use as a router (`src/modules/bmm/workflows/workflow-status/init/instructions.md`; `src/modules/bmm/workflows/workflow-status/workflow.yaml`).

### Multi-agent conversation orchestration (“Party Mode”)

- Party mode convenes multiple agents and has a facilitator select 2–3 relevant agents per topic; the roster is read from a manifest in the installed `_bmad` config (docs: `docs/modules/bmm-bmad-method/party-mode.md`, `docs/modules/core/party-mode.md`).

## Orchestration primitives (explicit)

- **Role-specialized agents + workflow menu triggers**: workflows are invoked as commands (e.g., `*workflow-init`, `*prd`), and the user is instructed to run workflows in “fresh chats” to avoid context overload (`docs/modules/bmm-bmad-method/quick-start.md`).
- **Workflow composition**: `workflow.xml` supports `invoke-workflow`, `invoke-task`, and reusable protocols.
- **Custom modules + dependency management**: “Builder” supports packaging/installing standalone modules, add-ons, global modules, custom agents/workflows; installer supports update-safe customizations and dependency handling (`docs/modules/bmb-bmad-builder/custom-content*.md`; repo README).

## Reliability primitives (explicit)

- **Anti-skipping enforcement by spec**: multiple layers (workflow engine + step-file rules) explicitly forbid skipping steps, require full-file reads, and require save/confirm at checkpoints.
- **Document sharding**: split large markdown docs into section files with an index, then load only what’s needed; implemented via `npx @kayvan/markdown-tree-parser explode` and backed by the `discover_inputs` protocol (`docs/modules/core/document-sharding-guide.md`; `src/core/tasks/workflow.xml`; `src/core/tasks/shard-doc.xml`).
- **Validation reports**: `validate-workflow.xml` runs a checklist against a document, marks pass/partial/fail with evidence (quotes + line numbers), writes a report file, and halts for user action.
- **Adversarial review as a separate “cold start” reviewer**: `review-adversarial-general.xml` explicitly suggests running in a separate subagent with no context and requires ≥10 findings.
- **Planning vs implementation artifact segregation**: module config separates phase 1–3 planning artifacts from phase 4 story artifacts, keeping long-lived docs distinct from ephemeral working artifacts (`src/modules/bmm/module.yaml`; `CHANGELOG.md`).

## Tech stack angles (implementation + operational reality)

- Node-based toolchain (Node >= 20) with an installer + content compiler.
- Workflows and agents are represented as YAML/Markdown plus XML “tasks”; the “workflow OS” is embodied in a canonical XML runner (`src/core/tasks/workflow.xml`).
- Bundling for web-based agent environments (ChatGPT/Claude/Gemini) is a first-class distribution mode (repo README; `docs/web-bundles-gemini-gpt-guide.md`).

## Agent Harbor learnings (practical)

- **Treat “workflow execution” as a first-class engine**: BMAD’s `workflow.xml` is a concrete example of preventing the agent from skipping steps by turning the harness into an explicit interpreter (steps, tags, mandatory checkpoints).
- **Step-file architecture is a pragmatic long-horizon reliability trick**: “load only the current step file” is an on-disk substitute for infinite context, and resembles a job graph where each step has an explicit boundary and output contract.
- **Status file as router**: `workflow-status`/`workflow-init` mirrors the “continuity ledger” idea, but with a structured “what next” router plus track selection.
- **Validation and adversarial review are verifiers**: checklist-driven validation reports + cold-start adversarial reviewers are concrete reliability primitives that can be made product surfaces.
- **Document sharding + index-guided retrieval**: a simple file format convention (folder + `index.md`) enables selective loading without sophisticated retrieval infra.

## Open questions / follow-ups

- How well does the “enforcement by instruction” hold up across different agent runtimes (Claude Code vs Cursor vs others), especially under context pressure?
- What automated verifiers exist beyond document validation (tests/lints), and how are they integrated into the workflow engine?
- How does the installer integrate with each IDE/agent tool in practice (what files are emitted under `.claude/`, Cursor rules, etc.)?
- What is the security posture around “web bundles” (what gets embedded; what redaction guidance exists)?
