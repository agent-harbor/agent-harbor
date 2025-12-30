# Factory Droid (“Droid”) — Competitor Notes

<!-- cspell:ignore Droid droids tbench tbbench tb_rc2 Opus Sonnet Haiku SCIM SSO MCP -->

Sources inspected (fetched `2025-12-30`):

- Terminal-Bench leaderboard (v2.0): <https://www.tbench.ai/leaderboard/terminal-bench/2.0>
  - Top entry at fetch time: Droid + GPT-5.2 = **64.9% ± 2.8** (unverified), Agent Org = Factory, Model Org = OpenAI, Date = 2025-12-24.
- Factory post: <https://factory.ai/news/terminal-bench> (published 2025-09-25; describes Terminal-Bench “core” v0.1.1 era results + agent design)
- OSS docs repo: <https://github.com/Factory-AI/factory> (shallow cloned to `/tmp/factory_repo` @ `551cebf80b7503bc7e080aea6142cfab661ff03c`)
  - Key docs/pages reviewed:
    - `docs/snippets/leaderboards/terminal-bench.mdx`
    - `docs/cli/droid-exec/overview.mdx`
    - `docs/cli/configuration/settings.mdx`
    - `docs/cli/configuration/custom-droids.mdx`
    - `docs/reference/hooks-reference.mdx`
    - `docs/guides/power-user/evaluating-context-compression.mdx`
- GitHub Actions integrations (implementation signals, not Terminal-Bench-specific):
  - <https://github.com/Factory-AI/droid-action> (shallow cloned to `/tmp/droid_action_repo` @ `6ebe3b9b280a6cf2743f39e58524e5fa4dfc4d5c`)
  - <https://github.com/Factory-AI/droid-code-review> (shallow cloned to `/tmp/droid_code_review_repo` @ `3d3c24d5def30e51b3ffb5844fb1c0595a3a974c`)

## What they lead with (product angles)

- **“Agent-native software development platform”** (not just a CLI): works across CLI, web, Slack/Teams, Linear/Jira, mobile (`Factory-AI/factory` README).
- “Droids” as the unit of work; Droid positioned as a general software-development agent.
- **Benchmark leadership** is a key credibility hook:
  - Factory publishes a “#1 on Terminal-Bench” post and keeps a leaderboard view in their docs.
- **Model-agnostic story**: Droid is presented as an agent framework that extracts more performance from a given frontier model than the “lab-native” agents (Factory post).

## Terminal-Bench positioning (what’s proven vs claimed)

### Proven (from Terminal-Bench@2.0 leaderboard)

- Factory’s **Droid is #1** on Terminal-Bench@2.0 at time of fetch:
  - Droid + GPT-5.2: **64.9% ± 2.8** (entry marked **unverified**) (tbench.ai).
- Droid also appears as high-ranked across models on the same leaderboard page (e.g., Opus 4.5 and Gemini 3 Pro entries) (tbench.ai).

### Claimed / explained (from Factory’s 2025-09-25 post)

Factory’s write-up is for an older Terminal-Bench “core” era (they reference `terminal-bench-core==0.1.1`) but contains the most concrete description of _why_ Droid performs well:

- The decisive factor is **agent design**, not just model choice.
- Three big levers:
  1. hierarchical prompting (esp. “system notifications”),
  2. model-specific adaptations,
  3. minimalist tool design to reduce tool-call error rates.

## Orchestration primitives (explicit)

High-signal “how work is structured” primitives visible in public docs:

- **Spec → approve → execute** workflow:
  - “Specification Mode” is a read-only planning phase (Shift+Tab) that produces an implementation plan and blocks edits/commands until approval (`docs/cli/user-guides/specification-mode.mdx`).
  - Auto-run levels (low/medium/high) after plan approval resemble “risk-tiered autonomy” (`docs/cli/user-guides/specification-mode.mdx`, `docs/cli/user-guides/auto-run.mdx`).
- **Headless / automation mode** (`droid exec`):
  - One-shot execution designed for CI/batch; can continue an existing session via `--session-id` (`docs/cli/droid-exec/overview.mdx`).
  - Encourages parallelization via normal shell concurrency patterns (background jobs / xargs) (`docs/cli/droid-exec/overview.mdx`).
- **Subagents (“Custom Droids”)**:
  - Droids defined as Markdown files with model/tool policies; invoked through a **Task tool** (fresh context window per subagent) (`docs/cli/configuration/custom-droids.mdx`).
  - Supports importing Claude Code subagents into this system (`docs/cli/configuration/custom-droids.mdx`).
- **Hooks as deterministic lifecycle automation**:
  - PreToolUse/PostToolUse/UserPromptSubmit/Stop/SubagentStop/PreCompact/SessionStart/SessionEnd hooks allow enforced behaviors and guardrails (`docs/reference/hooks-reference.mdx`).
- **Optional background process primitive**:
  - `allowBackgroundProcesses` gate for starting long-lived processes (experimental) (`docs/cli/configuration/settings.mdx`).

## Reliability primitives (explicit)

### Harness-level reliability (anti-halting + guardrails)

- **Stop hooks can block termination** and force continuation with a reason; includes a `stop_hook_active` flag to prevent infinite “stop-hook loops” (`docs/reference/hooks-reference.mdx`).
- **Idle notification trigger**: notifications can fire when prompt input is idle for 60s (“Droid is waiting for your input”), which can be used as an anti-stall signal (`docs/reference/hooks-reference.mdx`).
- **Permission/risk tiers** (esp. in `droid exec`):
  - default read-only mode; explicit opt-in for file edits + command execution; unsafe bypass only for sandboxed runs (`docs/cli/droid-exec/overview.mdx`).
  - command allowlist/denylist as persistent policy (`docs/cli/configuration/settings.mdx`).

### Prompting + tool reliability (Factory Terminal-Bench post)

- **Three-tier “prompting hierarchy”**:
  1. tool descriptions,
  2. system prompts,
  3. _system notifications_ (contextually injected guidance).
  - Motivation: agentic models exhibit recency bias over long runs; injected notifications re-surface low-level operational constraints at the right time.
- **Model-specific adaptations**:
  - explicit claim that different models require different edit/path scaffolding (e.g., FIND_AND_REPLACE vs diff; relative vs absolute paths), so they use modular components with per-model adaptations.
- **Minimalist tools**:
  - claim: complex tool schemas increase error rates and cascade into task failures; reducing tool call errors yields multiplicative gains in end-to-end success.

### Environment awareness + speed as reliability

Factory claims timeouts are tight and speed is a major determinant of success:

- **Session bootstrapping with system information** presented as “shell output” to avoid redundant exploration commands (Factory post).
- **Runtime-aware tool feedback**: inject tool runtime when above thresholds so the model avoids repeating slow ops (Factory post).
- **Short default timeouts** to fail fast and replan rather than hang; agent opts into longer timeouts when it knows they’re needed (Factory post).
- **Performance-oriented tools** (example: grep implemented via `rg`) (Factory post).

### Compaction / memory (context survivability)

- Factory publishes an evaluation of compaction strategies and argues the key KPI is **tokens per task**, not tokens per request; they report structured “anchored iterative summarization” outperforming OpenAI `/responses/compact` and Anthropic SDK compression (Factory post + `docs/guides/power-user/evaluating-context-compression.mdx`).
- Importantly, they report **artifact trail** is weak for all compression methods, implying “summary-only memory” is insufficient and agents need explicit artifact/state tracking (Factory post + `docs/guides/power-user/evaluating-context-compression.mdx`).
- `PreCompact` hooks provide a programmable interception point before compaction (e.g., “dump key artifacts to disk before compressing”) (`docs/reference/hooks-reference.mdx`).

## Tech stack angles (what’s visible publicly)

- Factory’s public OSS repo (`Factory-AI/factory`) is primarily docs; the Droid core runtime is not open-sourced in these sources.
- Rich “agent OS” feature surface is still visible via documentation:
  - hooks lifecycle with JSON I/O contracts,
  - subagent definitions,
  - session syncing toggle (`cloudSessionSync`) (suggests a persisted session model beyond a local-only CLI) (`docs/cli/configuration/settings.mdx`).
- GitHub Action implementations show “Droid Exec sessions” used as automation substrate in CI, with MCP tools pre-registered for GitHub APIs (`Factory-AI/droid-action`).

## Agent Harbor learnings (actionable)

- **System notifications as a harness primitive**: treat recency bias as a reliability bug; inject guidance at “known failure moments” (after tool failures, before long ops, before stopping).
- **Model-specific tool scaffolding is not optional** at frontier performance levels: per-model edit/path conventions need adaptation layers.
- **Hooks are a high-leverage safety + reliability surface**: deterministic enforcement beats “please remember” prompt text.
- **Speed is a first-class eval axis**: runtime-aware feedback and fail-fast timeouts look like practical benchmark wins.
- **Compaction needs artifact state tracking**: Factory’s own evaluation says summary-only approaches lose the artifact trail; make artifact indexes and raw logs first-class.

## Open questions / follow-ups

- Terminal-Bench@2.0 entries for Droid are marked “unverified” at time of fetch: what is the verification process, and what evidence is required?
- What is Droid’s actual tool set + schema in Terminal-Bench@2.0 runs (beyond the qualitative “minimal tools” claim)?
- How are “system notifications” triggered in practice (rules, heuristics, classifier, or scripted injection points)?
- What is the persistence boundary for sessions (local transcripts vs cloud-synced state), and how does it interact with compaction and recovery?
