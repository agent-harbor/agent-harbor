# Factory Droid (“Droid”) — Competitor Notes

<!-- cspell:ignore AIRS Droid OTEL Prisma droids jsonl rewinds tbench tbbench tb_rc2 Opus Sonnet Haiku SCIM SSO MCP -->

Sources inspected (fetched `2025-12-30`):

- Terminal-Bench leaderboard (v2.0): <https://www.tbench.ai/leaderboard/terminal-bench/2.0>
  - Top entry at fetch time: Droid + GPT-5.2 = **64.9% ± 2.8** (unverified), Agent Org = Factory, Model Org = OpenAI, Date = 2025-12-24.
- Factory post: <https://factory.ai/news/terminal-bench> (published 2025-09-25; describes Terminal-Bench “core” v0.1.1 era results + agent design)
- OSS docs repo: <https://github.com/Factory-AI/factory> (shallow cloned to `/tmp/factory_repo` @ `551cebf80b7503bc7e080aea6142cfab661ff03c`)
  - Key docs/pages reviewed:
    - `docs/snippets/leaderboards/terminal-bench.mdx`
    - `docs/cli/droid-exec/overview.mdx`
    - `docs/cli/configuration/settings.mdx`
    - `docs/cli/configuration/custom-slash-commands.mdx`
    - `docs/cli/configuration/custom-droids.mdx`
    - `docs/cli/account/droid-shield.mdx`
    - `docs/cli/account/droid-shield-plus.mdx`
    - `docs/changelog/cli-updates.mdx`
    - `docs/reference/cli-reference.mdx`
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

### System-notification injection (what’s actually documented)

Factory’s Terminal-Bench post describes “system notifications” as a core lever, but does not publish the concrete trigger logic. Public docs do expose several _real_ injection mechanisms that look like the same underlying primitive:

- **Custom slash commands → system notification**:
  - Markdown custom commands render into a **system notification** that “seeds droid’s next turn” (`docs/cli/configuration/custom-slash-commands.mdx`).
  - This is an explicit, user-triggered “prompt injection” surface intended for reliability (“next turn immediately sees the prompt”).
- **Hooks → deterministic context injection**:
  - `UserPromptSubmit` and `SessionStart` hooks can inject stdout directly into the model context (`docs/reference/hooks-reference.mdx`).
  - `SessionStart` includes a `source` label (`startup`, `resume`, `clear`, `compact`), which is a concrete trigger taxonomy for “inject the right reminder at the right moment” (`docs/reference/hooks-reference.mdx`).
- **Tool-call recovery injection via hooks**:
  - `PreToolUse` exit code 2 blocks the tool call and feeds stderr back to Droid to recover automatically (`docs/reference/hooks-reference.mdx`).
  - `PostToolUse` can emit a `decision: "block"` + `reason` that automatically prompts Droid after tool execution (`docs/reference/hooks-reference.mdx`).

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

### Resume / recovery semantics (what’s documented)

Concrete “continuation” and “time travel” primitives visible in public docs/changelog:

- **Session continuation is first-class**:
  - `droid exec` returns a `session_id` in structured output and supports continuing an existing session via `--session-id` (`docs/cli/droid-exec/overview.mdx`, `docs/reference/cli-reference.mdx`).
  - `droid exec` supports streaming JSONL output (`tool_call` / `tool_result`) and a multi-turn JSON-RPC mode, which makes it practical to persist run artifacts outside the model context (`docs/cli/droid-exec/overview.mdx`).
- **Interactive session navigation**:
  - `/sessions` lists and selects prior sessions; can “continue work from where you left off” and open in web UI when cloud sync is enabled (`docs/reference/cli-reference.mdx`, `docs/cli/getting-started/video-walkthrough.mdx`).
  - Sessions are “stored per directory” and loading a session switches to the correct working directory; `/sessions` filters to current directory + favorites (`docs/changelog/cli-updates.mdx`).
- **Rewind / fork workflow**:
  - Changelog calls out an improved `/rewind` command and later a “rewind and fork from previous points in conversation sessions” workflow (`docs/changelog/cli-updates.mdx`).
- **Background processes with persisted state**:
  - CLI added background process management (list/kill/cleanup) with “persistent process state tracking” (`docs/changelog/cli-updates.mdx`).
- **Hook stability as a security/recovery feature**:
  - Hooks are snapshotted at startup and do not hot-reload without explicit review in `/hooks`, preventing mid-session tampering and reducing “state drift” within a run (`docs/reference/hooks-reference.mdx`).

### Other techniques (publicly documented)

- **Droid Shield**: blocks `git commit`/`git push` (when run through Droid) if secret patterns are detected; uses pattern matching + randomness validation (`docs/cli/account/droid-shield.mdx`).
- **Droid Shield Plus** (enterprise): scans every prompt for prompt injection + DLP + malicious code; also AI-based commit scanning via Prisma AIRS (`docs/cli/account/droid-shield-plus.mdx`).
- **Long-run UX + stability improvements** (changelog highlights):
  - prompt-cache warmup while you type, execute-tool output streaming, and more retries in exec mode (`docs/changelog/cli-updates.mdx`).
  - truncation of large MCP tool results to avoid context overflow and explicit “output transforms before compaction/caching” fixes (`docs/changelog/cli-updates.mdx`).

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
