# Agent Harbor Standard Library (`ah-lib`) — Maintenance Guide

This document is the authoritative guide for AI coding agents tasked with maintaining, extending, or refactoring assets within `ah-lib/`.

## Architectural Overview

`ah-lib` contains two distinct categories of assets that ship with Agent Harbor:

```
ah-lib/
├── AH-lite-system-prompt.md     # Appended extra system prompt for target agents
├── AH-full-system-prompt.md     # Full replacement system prompt for bare agents
├── workflows/                   # [Category 1] Orchestration prompt templates
│   ├── spec-refinement/        # Step templates for `ah spec refine`
│   ├── milestone-execution/    # Step templates for `ah implement`
│   ├── design/                 # Step templates for `ah design`
│   ├── issue-hunting/          # Hunt, check, confirm and campaign templates for issue hunting
│   └── fragments/              # Reusable template components
├── review-agents/               # [Category 1] 12 Reviewer prompts + Shared-Review-Harness
├── agents/                      # [Category 1] Agent role specs & Manager decision prompts
│   └── manager/                # Situational decision templates
├── loops/                       # [Category 1] TypeScript loop drivers (compiled to dist/)
├── skills/                      # [Category 2] Operational & tool-use skills (Desktop-Automation, etc.)
├── guides/                      # [Category 2] Methodological guides (Spec-Driven Dev, AI Dev, Testing)
├── specs/                       # [Category 2] Format specifications (Milestones-Files, Feature-Catalog)
├── templates/                   # Reusable document templates (Rollout-Roadmap, etc.)
└── tests/                       # TypeScript integration and unit tests
```

### Category 1: Harbor Behavior & Orchestration Prompt Templates

These assets govern how Agent Harbor's workflow commands (`ah spec`, `ah plan`, `ah implement`, `ah design`, `ah review`) interact with LLMs and drive autonomous execution.

- **Prompt Templates (`workflows/`, `review-agents/`, `agents/manager/`)**:
  - **Whole-file templates**: The entire file is the prompt, populated with uppercase `{{PLACEHOLDER}}` substitutions.
  - **Driver playbooks**: Markdown documents with a fenced code block under `## Prompt`, using `${variable}` substitutions.
  - **Placeholder Invariant**: Dropping an expected placeholder is a hard runtime failure in `@agent-harbor/workflow-sdk` (`unresolvedPlaceholders()`). Never remove an established placeholder when editing a template.
- **Loop Drivers (`loops/`)**:
  - Implements the 4 outer-loop modes: `rigid`, `smart`, `agentic`, and `program`.
  - Built on `@agent-harbor/workflow-sdk` and `@agent-harbor/sdk`.
  - Emits `@run-script` and `@launch-supervisor` directives back to `ah exec`.

### Category 2: Task Skills & Implementation Guidance

These assets are consumed directly by AI agents working on software implementation tasks.

- **Skills (`skills/`)**:
  - Operational instructions and tool-use guidelines for specific capabilities (e.g. `Desktop-Automation.md`, `Figma-Wireframing.md`).
  - `Session-Search.md`: finding earlier sessions on the hub with `ah search --sessions` (the query language, what the hub serves today, the JSON forms and exit statuses), reading the matched passage and continuing a found session.
  - Injected into agent configurations via `ah start --use-<skill>`.
  - A skill whose subject needs more than one page keeps a single entry file (`skills/<Name>.md`, with the `name`/`description` front matter) that routes to topic pages in a sibling directory. Links stay inside `ah-lib/` so the skill works wherever ah-lib is shipped:
    - `Agentic-Development-With-Agent-Harbor.md`: The only entry point for driving `ah` from an agent — the core loop, the rules that are expensive to break, and a topic map. Each topic (phase workflows, sessions, forking and fan-out, notifications, confirmed issues, observing runs, liveness and failure modes, remote executors, cleanup) has exactly one page under `skills/agentic-development/`.
- **Guides (`guides/`)**:
  - Architectural, testing, and engineering methodology:
    - `Spec-Driven-Development.md`: Spec vs milestone separation, Karpathy wiki layout, glossary files, repository layout docs, and greppable milestone IDs.
    - `AI-Development-Guide.md`: Core testing principles, over-investing in test harnesses, and the `ah` CLI command interface.
    - `Authoring-Prose-For-Agents.md`: Token efficiency, associative density, and unambiguous vocabulary.
    - `Content-Authoring-Guide.md`: Universal engineering guide for user-facing documentation (Diátaxis + progressive disclosure), READMEs, technical marketing copy (Claim–Mechanism–Proof), CLI `--help`, `/llms.txt` & `/llms-full.txt` agent discovery, anti-AI-slop rules, and blind agent verification.
    - `Spec-Review-Loop.md`: The repeatable loop for reviewing specifications with the strongest online reasoners — cluster, pack from the latest text, review, extract, confirm, improve the spec to the ideal design, record the implementation gap, review again from a clean state — with the mechanics that cost runs and the records that make campaign statistics possible.
    - `Testing-Architecture.md`: Integration test architecture and mock policies.
    - `Recording-Issues.md`: Where a defect found while doing other work goes — search before filing, ground the expectation in a spec, do not duplicate a plan, and closing an issue is deleting its file.
    - `Provisional-Issues.md`: The lifecycle of a finding recorded from reading rather than measured — filed `provisional` after an independent check, confirmed by an adversarial test that makes the claimed failure happen, and fixed against that same test, which stays as the regression test. Covers findings with no behaviour to test, keeping filing behind confirmation, third-party projects and hosted trackers.
    - `Configuring-Issue-Filing.md`: Making a workspace's issue-filing process persistent — the supported backends, inferring a proposal from workspace evidence, and writing a house guide pointed at by path. Cited by `ah agent issue new`'s unconfigured error.
    - `Acquiring-Compute.md`: The situations and options to weigh when a fleet is short of compute, and the workspace-specific compute acquisition document (template `templates/Compute-Acquisition.md`) that names the measurements and the agentic and human procedures an acquisition review follows.
    - `AWS-Account-Adoption.md`: For the operator of a team adopting Agent Harbor's AWS launches: reading the account contract (its cleanup layers, the requirements the operator acts on, what `ah` enforces and what the account provides), setting up the account with the reference Terraform module or by hand, choosing a credential source and the `[cloud.aws.*]` parameters, running `ah cloud aws doctor` (identities, live vs recorded, `--canary`, exit codes, the launch gate and its one-launch override), `audit` and `reap`, and the known limits.
    - `Fleet-Economics-For-Managers.md`: For the fleet manager, the agent-facing summary of the Fleet Balance framework (the specs stay authoritative): the objective (develop projects as fast as possible), the operator's decisions as the ultimate bottleneck, the levers that reduce steering (detailed specs, well-defined issues with verification criteria, codified policies, autonomy), the acquisition chain (inference within the workspace's budget policy, compute to use it, a backlog of well-specified work), the end state (the operator binds and the reasonable remedies are exhausted), and how to read the balance and remedies and decide.
    - `Away-Hours-Work.md`: For the fleet manager, when compute or inference went unused while the operator was away (the `operator.away_work` remedy): reading the evidence, the questions to settle with the operator, the building blocks (the `fleet.away_spare` condition and trigger bindings on it, scheduled tasks, issue fixing, confirmation and hunting campaigns, budget guards), stopping on return, the morning report, tailoring to the fleet, and the policy document (template `templates/Away-Hours-Policy.md`) written to `.ah/manager/away-hours.md`.
    - `Issue-Hunting-Triggers.md`: For the fleet manager, when ready work runs short (the `backlog.hunt` remedy or the `fleet.backlog_low` alert after a period of plenty): deciding whether hunting is the answer, what to ask the operator, the building blocks (trigger bindings, scheduled tasks, `ah fleet hunt`), worked examples (hunt when ready work falls below a level, at night while the operator is away, on quota about to reset, confirmation first), guards, and the record in `.ah/manager/issue-hunting.md`. Agent Harbor never starts a hunt on its own.
- **Specifications (`specs/`)**:
  - Formal machine-parseable format specifications (e.g. `Milestones-Files.md`, `Feature-Catalog.md`).

---

## Maintenance Guidelines & Rules

1. **Universal & Project-Agnostic**:
   - All assets committed to `ah-lib/` must remain completely generic and project-agnostic.
   - Project-specific conventions, proprietary tooling, or company policies must **never** be hardcoded into unconditional prompts or guidance. They belong in project-local overlays (`.ah/ah-lib-overlay/`), which the person running ah names with `--ah-lib-overlay` or in their user configuration; a repository's own configuration does not choose the overlay ([Configuration](../specs/Configuration.md#ah-lib-section)).
   - Selectable methodology lives in the built-in [practices](../specs/Enabled-Practices.md) under `extensions/`, not in the system or role prompts: `spec-driven-development` (enabled by default) carries the spec-first guidance, and the opt-in `feature-branches`, `agents-branch-workflow` and `reprobuild` carry branching and build-tool guidance. The system prompts keep only what every session needs, including the milestone closure gate. Repository-specific settings remain overlays.

2. **System Prompts vs. Standard Library**:
   - `AH-lite-system-prompt.md` is designed to be **appended** as extra instructions to an existing agent (Claude Code, Codex, etc.).
   - `AH-full-system-prompt.md` is designed to **fully replace** the system prompt for bare LLM sessions.
   - Both live at the root of `ah-lib/` outside the `skills/` and `guides/` folders.

3. **Compilation & Packaging**:
   - `crates/ah-lib-loader` uses `rust-embed` to compile `ah-lib/` into the `ah` binary.
   - TypeScript workflows in `workflows/*.ts` and `loops/*.ts` compile to `ah-lib/dist/`.
   - When modifying TypeScript files in `ah-lib`, always run the compilation task:
     ```bash
     just build-loop-driver
     ```

4. **Testing Changes**:
   - Run the TypeScript test suite:
     ```bash
     yarn --cwd ah-lib test
     # or
     npx vitest run ah-lib/tests
     ```
   - Run the Rust linter against updated format specs:
     ```bash
     cargo test -p ah-cli -- test_lint_
     ```
