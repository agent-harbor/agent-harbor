# Agentic Coding Frontier (late 2025) — Synthesis for Agent Harbor

<!-- cspell:ignore permissioning Permissioning oneline writeups numman Numman steveyegge danb ampcode humanlayer Codebuff codebuff Capy Scrapybara capy addy osmani ericw -->

Date: 2025-12-29

## Scope

This memo synthesizes:

- **Agentic coding UX / workflow posts** summarized in `research/*-vs-agent-harbor*.md`.
- **Competitor notes** in `competitors/*.md`.
- **Agent Harbor product intent** from `README.md` and specs in `specs/Public/`.
- A light read of **recent** `origin/main` commit themes (not a full historical archaeology).

The goal is to answer:

1. What are the current **frontier ideas** (what’s actually moving performance/reliability)?
2. Which of these ideas are **adoptable** in Agent Harbor (fit the thesis + implementable)?
3. Which ideas are **out of scope / strategically misaligned** for Agent Harbor?

## Executive Summary (what’s frontier)

The “frontier” in agentic coding is increasingly **harness + substrate + verification**, not raw model cleverness.

High-signal patterns repeated across posts/competitors:

- **Verifiers become the product**: tests/linters/e2e/perf checks are the reward signal and the trust signal.
- **Durable workflow memory beats chat history**: checklists, ledgers, status files, and artifact indexes living on disk.
- **Context engineering is mostly systems design**: store full tool results outside the prompt; keep compact pointers; use on-demand retrieval.
- **Multi-agent ≠ vibes**: specialization + constrained output schemas + explicit handoffs outperform “one giant agent”.
- **Operator UX is the moat**: time-travel/forking, diff-first review, traces, and permissioning determine whether long runs are usable.

Agent Harbor’s existing thesis (sandbox + snapshots + time-travel + multi-OS + auditability) is strongly aligned with these trends.

## Agent Harbor Signals from `origin/main` (recent commits)

These are weak signals (just commit messages), but consistent with the research themes:

- Heavy investment in **terminal multiplexer compatibility + integration tests** (`ah-mux/*` for iTerm2/WezTerm/Tilix/tmux) → reinforces that operator UX and multi-agent layout control are a priority.
- Ongoing polish of the **TUI dashboard loop/layout** (refresh/clear behavior, layout creation) → aligns with the “operator UX is the moat” frontier.
- Continuous **repo hygiene and automation** (Cargo workspace organization guidelines, `cargo-sort` in pre-commit) → aligns with “agents need predictable structure + automation gates”.

(See `git --no-pager log --oneline --max-count=40 origin/main` in this checkout.)

## Source Map (high-leverage notes)

### Posts / writeups

- Long-running harness + initializer/checklist: `research/2025-12-24-anthropic-effective-harnesses-for-long-running-agents-vs-agent-harbor.short.md`
- Domain/workflow memory: `competitors/anthropic-domain-memory-agentic-coding.md`
- Tool-library scaling + programmatic tool calling: `research/2025-12-24-anthropic-advanced-tool-use-vs-agent-harbor.short.md`
- Context compression evaluation + artifact index: `research/2025-12-22-factory-ai-evaluating-context-compression-vs-agent-harbor.short.md`
- Continuity ledger: `research/2025-12-22-numman-continuity-ledger-vs-agent-harbor.short.md`
- Task DAG (“Beads”): `research/2025-12-22-steveyegge-beads-vs-agent-harbor.short.md`
- Call-stack/flame-graph context model: `research/2025-12-23-danb-call-stack-context-for-agents-vs-agent-harbor.short.md`
- Agentic code review UX: `research/2025-12-22-ampcode-agentic-code-review-vs-agent-harbor.short.md`
- “Agent-owned module / agent-legible codebase” thought: `research/2025-12-22-ampcode-codebase-by-an-agent-for-an-agent-vs-agent-harbor.short.md`
- Model/harness tuning pitfalls: `competitors/cursor-codex-harness.md` and `research/2025-12-22-piebald-claude-code-system-prompts-vs-agent-harbor.short.md`
- Safety framing: `research/2025-12-22-openai-model-spec-2025-12-18-vs-agent-harbor.short.md`

### Competitors

- OpenCode (permissioning + doom loop + fork/revert + plugins + OpenAPI): `competitors/opencode.md`
- HumanLayer (approval gating + keyboard-first ops + diff viewer): `competitors/humanlayer.md`
- Codebuff (best-of-n patches + evals + traces): `competitors/codebuff.md` and `research/2025-12-22-codebuff-harness-vs-agent-harbor.short.md`
- Capy/Scrapybara (cloud VM “jams” + computer-use infra): `competitors/capy.md`
- Orchids (checkpointing + “AI IDE” + app integrations): `competitors/orchids.md`

### Tooling (OSS/free)

- Verifiers + review plumbing + spec/test tools survey: `research/2025-12-29-open-source-agentic-review-spec-test-tools.md`

### Agent Harbor specs (fit check)

- Time-travel + snapshots: `specs/Public/Agent-Time-Travel.md`
- Long-horizon orchestration + anti-halting + review agents: `specs/Public/Long-Horizon-Task-Execution.md`
- Status files as durable work memory: `specs/Public/Status-Files.md`
- REST + SSE as integration surface: `specs/Public/REST-Service/API.md`
- Command execution tracing (deep observability): `specs/Public/Command-Execution-Tracing.md`
- Code review agents rubric: `specs/Public/Code-Review-Agents/Code-Review-Agents-Overview.md`

## Frontier Ideas (primitives) and What They Enable

This section is the “conceptual map”: primitives that keep showing up because they change outcomes.

### 1) Durable “workflow memory” on disk (initializer + checklist)

**Primitive:** A first-run initializer creates structured artifacts (definition of done + progress log + checklist), then subsequent runs read/update those artifacts and change only 1–2 items at a time.

- Evidence:
  - `competitors/anthropic-domain-memory-agentic-coding.md`
  - `research/2025-12-24-anthropic-effective-harnesses-for-long-running-agents-vs-agent-harbor.short.md`
  - `research/2025-12-22-addy-osmani-my-llm-coding-workflow-going-into-2026-vs-agent-harbor.short.md`

**Why it’s frontier:** It treats “memory” as a reproducible system, not a model feature. It survives compaction and provider changes.

**What it enables:** Hour-long/day-long work with fewer resets and less drift; clean handoffs between agents.

### 2) Continuity ledger / compaction-safe “current state”

**Primitive:** One canonical short file (e.g., `CONTINUITY.md`) kept up to date every turn: goal, constraints, done/now/next, key outcomes, and explicit `UNCONFIRMED` gaps.

- Evidence: `research/2025-12-22-numman-continuity-ledger-vs-agent-harbor.short.md`

**Why it’s frontier:** It solves the “amnesiac agent” problem without needing infinite context.

**What it enables:** Low-friction resumption across compaction, different models, or restarted sessions.

### 3) Artifact index separate from narrative summary

**Primitive:** Store an explicit machine-usable trail: files read/modified, commands executed, tests run, outcomes, and links to logs.

- Evidence: `research/2025-12-22-factory-ai-evaluating-context-compression-vs-agent-harbor.short.md`

**Why it’s frontier:** Summaries are lossy and subjective; artifact indices are actionable and checkable.

**What it enables:** Reliable continuation after context pruning; trustworthy audits; easier review.

### 4) Tool-library scaling: on-demand tool discovery + deferred loading

**Primitive:** Don’t bind 50–500 tools into the prompt. Provide a searchable catalog and load tools only when needed.

- Evidence: `research/2025-12-24-anthropic-advanced-tool-use-vs-agent-harbor.short.md`

**Why it’s frontier:** Tool schema bloat is now a dominant failure mode for large harnesses.

**What it enables:** Large ecosystems (MCP/skills/plugins) without collapsing agent performance.

### 5) Programmatic tool calling (PTC) and “intermediates stay off-context”

**Primitive:** Run small programs inside the sandbox to orchestrate multi-step tool pipelines; keep large intermediate outputs in files.

- Evidence: `research/2025-12-24-anthropic-advanced-tool-use-vs-agent-harbor.short.md`

**Why it’s frontier:** It reduces token churn and makes multi-step workflows cheaper + more reliable.

**What it enables:** Faster loops, fewer inference round trips, deterministic pipelines.

### 6) Permissioning as a policy language (not a binary toggle)

**Primitive:** Per-command rules (globs), pipeline-aware parsing, session-scoped “accept always”, explicit external-dir gating.

- Evidence: `competitors/opencode.md`

**Why it’s frontier:** A human can’t babysit every tool call, but “YOLO all the time” is not shippable.

**What it enables:** Safe autonomy with predictable operator workload.

### 7) Doom-loop detection and anti-halting as mechanical triggers

**Primitive:** Detect repeated identical tool calls (or repeated failure patterns) and force a strategy change / require user input.

- Evidence: `competitors/opencode.md` (doom-loop gating)

**Why it’s frontier:** “Please don’t loop” doesn’t work; agents need guardrails that trip deterministically.

**What it enables:** Stable long runs without burning hours on the same failure.

### 8) Dedicated review phase + review UX (file ordering, per-file summaries)

**Primitive:** Treat review as a first-class harness stage; present diffs in an order that reduces cognitive load; produce actionable findings.

- Evidence: `research/2025-12-22-ampcode-agentic-code-review-vs-agent-harbor.short.md`

**Why it’s frontier:** As generation scales, review is the bottleneck; a “review agent + UI” is now a product surface.

**What it enables:** Smaller human bottleneck; safer merges; more autonomy.

### 9) Task DAG / call-stack context (flame graph) instead of linear chat

**Primitive:** Model work as nested subtasks with explicit “return values” and archive completed frames.

- Evidence:
  - `research/2025-12-23-danb-call-stack-context-for-agents-vs-agent-harbor.short.md`
  - `research/2025-12-22-steveyegge-beads-vs-agent-harbor.short.md`

**Why it’s frontier:** Linear transcripts are a bad abstraction for multi-day work.

**What it enables:** Debuggable long runs; compartmentalized context; clearer progress.

### 10) Evals as the engineering flywheel (interactive + multi-turn)

**Primitive:** Benchmark what agents actually do: multi-turn “commit reconstruction”, probe-based memory regression, and capstone acceptance tests.

- Evidence:
  - `research/2025-12-22-codebuff-harness-vs-agent-harbor.short.md` (commit reconstruction)
  - `competitors/app-bench.md` (capstone tasks)
  - `research/2025-12-22-factory-ai-evaluating-context-compression-vs-agent-harbor.short.md` (probes)

**Why it’s frontier:** “Benchmarks are easy to game” and models shift; harness performance needs continuous measurement.

**What it enables:** Model-agnostic product iteration; predictable improvements; model/harness selection by data.

## Mapping: What Agent Harbor Can Use (and Why)

This section is the adopt/avoid decision framework, grounded in AH’s thesis.

### Agent Harbor’s thesis (as implied by README + specs)

Agent Harbor is positioned as:

- A **sandboxed execution + orchestration substrate** for coding agents.
- With **fast workspace provisioning** via CoW snapshots / AgentFS.
- With **time-travel/forking** as the core UX for steering.
- With **auditability** (recording, tracing, artifacts).
- With a path to **multi-OS parallel validation**.

(See `README.md`, `specs/Public/Agent-Time-Travel.md`, `specs/Public/REST-Service/API.md`.)

### Adoptable now (fits thesis, incremental)

These are “safe bets” because they layer on top of existing AH primitives.

1. **Ship harness templates for long-running work**
   - Bundle initializer + checklist + progress log patterns.
   - Make the template compatible with `.status.org` milestones where possible.
   - Evidence: Anthropic domain memory + long-running harness notes.

2. **Make a continuity ledger a first-class AH artifact**
   - Create and pin a `CONTINUITY.md` (or similar) per task workspace.
   - UI affordance: show it alongside timeline + allow quick edits.
   - Evidence: Numman continuity ledger.

3. **Auto-generate and maintain an artifact index**
   - Use command tracing + recorder to fill: commands/tests, exit codes, log paths, files touched.
   - Store it in `.ah/artifacts/index.json` (or similar) inside each task workspace.
   - Evidence: Factory.ai (artifact trail weakness) + AH tracing spec.

4. **Review-first workflow with specialized review agents**
   - AH already has review agent specs; the UX should make them visible and “part of the loop”.
   - Add “review order” suggestion (changed files ranked by risk).
   - Evidence: Amp agentic review + `specs/Public/Code-Review-Agents/*`.

5. **Permissioning improvements and doom-loop detector**
   - Steal the pattern: per-command allow/ask/deny rules + pipeline parsing; repeated tool call detector.
   - Evidence: OpenCode permissioning/doom-loop.

6. **Tool discovery / deferred loading patterns**
   - Avoid binding huge MCP schemas by default; search tools and bind small sets.
   - Evidence: Anthropic Advanced Tool Use.

7. **Treat harness prompts/tool metadata as code (versioned + model-specific)**
   - Maintain modular prompt components (system + tools + subagents + reminders) with explicit token budgets.
   - Allow per-agent/per-model variants when evals show differences (tool naming, post-edit lint triggers, continuity artifacts).
   - Evidence: `research/2025-12-22-piebald-claude-code-system-prompts-vs-agent-harbor.short.md`, `competitors/cursor-codex-harness.md`.

### Adoptable but “bigger bets” (needs design + cost controls)

1. **High-fan-out orchestration (team lead + specialists)**
   - Adopt the idea, but pair with explicit budgets, caps, and “fan-out cost meters”.
   - Evidence: oh-my-opencode role fanout pattern.

2. **Best-of-N patch generation and ranking**
   - Useful when correctness matters and verifiers are slow/noisy.
   - Needs: ranking heuristics, diff UX, and compute controls.
   - Evidence: Codebuff “best-of-n editor”.

3. **Task DAG / call-stack UI layer**
   - Likely high payoff for long-horizon debugging.
   - Needs: a state model for tasks/subtasks + UI.
   - Evidence: danB + Beads.

4. **IDE-grade tooling packs (LSP, AST-grep) as optional accelerators**
   - AH can ship these as Nix/devcontainer images or per-task packages.
   - Evidence: oh-my-opencode (LSP + AST-grep).

5. **Capstone eval harnesses (App-Bench style) with hidden tests**
   - Strong for measuring “ship a working app/feature” capability.
   - Needs: acceptance test infrastructure and secrets provisioning.
   - Evidence: App-Bench note.

## Mapping: What Agent Harbor Probably Should NOT Do (or “can’t”)

“Can’t” here usually means “strategically misaligned” or “too coupled to proprietary surfaces”, not physically impossible.

1. **Become a full AI IDE / prompt-to-app builder as the core product**
   - Products like Orchids optimize for UI manipulation, one-click deploy, and integrated app scaffolding.
   - AH’s moat is substrate (sandboxing/snapshots/recording/multi-OS), not being yet another IDE.
   - AH can still integrate with IDEs (ACP) and provide UIs, but shouldn’t chase “builder features” as the headline.

2. **Make screen+voice “computer use” the primary interface**
   - It’s high-risk (privacy/security) and not needed to win core coding tasks.
   - Better: keep browser automation/E2E as a tool, not universal desktop control.

3. **Rely on “black box” cloud runtimes that require uploading code/context by default**
   - This conflicts with privacy-first/on-prem positioning and reduces auditability.
   - AH can support remote executors, but should preserve the “you control the environment” invariant.

4. **Compete at the model-training layer (RL envs, fine-tuning) as a product**
   - Training/evals can be complementary, but shipping a “Mechanize-style RL factory” is a different company.
   - Better: provide evaluation hooks and reproducible environments that upstream trainers can use.

5. **Over-index on static prompt rules like “save tokens”**
   - Evidence: harness instructions can backfire (Cursor/Codex harness note).
   - AH should prefer targeted context management (artifact pointers, tool search) over vague austerity prompts.

## Concrete Backlog Candidates (phrased as hypotheses)

These are phrased to be spec/testable: “If we add X, we enable Y; measure by Z”.

1. If AH ships a `long-run` task template (initializer + checklist + progress log), agents will complete more milestones without drift; **measure**: interventions/session and % milestones passing verifiers.

2. If AH automatically maintains an artifact index (`files touched`, `commands/tests run`, `log paths`, `exit codes`), continuation after compaction will be more reliable; **measure**: probe-based continuation score and rerun/retry rate.

3. If AH adds doom-loop detection (same tool call args repeated N times), time wasted on loops will drop; **measure**: loop incidents per 100 sessions and median time-to-green.

4. If AH implements per-command permission rules (globs + pipeline parsing), operator approval burden drops without increasing incidents; **measure**: approvals/hour and number of “unsafe action” blocks.

5. If AH implements “review mode” (diff pre-scan + file ordering + per-file summary) and runs code review agents by default at milestone boundaries, quality regressions drop; **measure**: post-merge bug rate and number of review-blocking findings caught before merge.

6. If AH supports deferred tool loading + tool search, MCP-heavy workflows stay performant; **measure**: tool-selection accuracy and prompt token footprint for large tool sets.

7. If AH offers an optional “best-of-N patch” mode for risky refactors, false-positive merges drop; **measure**: verifier pass rate on first try vs baseline and incremental cost.

8. If AH exposes a task-stack model (nested subtasks with “return values”), long-horizon tasks become debuggable; **measure**: time-to-diagnose a stuck session and operator satisfaction.

9. If AH adds a “commit reconstruction” eval track and tracks tokens-per-task, harness improvements become measurable; **measure**: score over time and variance across models.

10. If AH provides curated “agent-friendly repo hygiene” guidance (avoid unforced renames; store rename maps; prefer predictable layouts), agent thrash drops; **measure**: tool-call count to implement a change and number of failed attempts.

## Open Questions (worth resolving)

- What is the minimal **on-disk schema** for continuity + artifact indexes that works across agents/providers?
- Where should AH draw the line between “tool discovery” (searching tools) vs “plugin ecosystems” (executing arbitrary code)?
- How should AH expose **cost controls** (fan-out budgets, per-agent caps) without making the UX heavy?
- What is the default **security posture** for long-running tasks when agents can install dependencies and run arbitrary commands?
