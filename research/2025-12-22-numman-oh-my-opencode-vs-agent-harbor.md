# Numman Ali on “Oh My OpenCode” (oh-my-opencode) — Implications for Agent Harbor

<!-- cspell:ignore nummanali Numman yeongyu frankensteined webfetch multiedit -->

Sources:

- Tweet: <https://x.com/nummanali/status/2001433890716598782>
- Project: <https://github.com/code-yeongyu/oh-my-opencode>
- OpenCode plugin API (context): <https://opencode.ai/docs/plugins/>

Fetch date: 2025-12-29

Repo snapshot:

- `code-yeongyu/oh-my-opencode` cloned to `/tmp/oh-my-opencode_repo` @ `2bdab59f2230eeeed6a2ce3e6d3518c5bf6740e3`
- Package version: `2.7.2` (`package.json`)

This note summarizes the tweet’s claims and the underlying oh-my-opencode project (post-first), then maps them to Agent Harbor (AH): safe long-horizon autonomy, time-travel/rollback, and verification-first engineering.

## Agent Harbor context (relevant anchors)

- **Secure YOLO mode for hours**: long-running autonomous loops should be safe-by-default and recoverable (sandbox + audit + rollback/time-travel).
- **Anti-halting**: prevent “agent stops halfway” as a harness failure mode, not a user problem.
- **Artifacts as the product**: diffs, logs, traces, TODO/state, and verifier outputs should be first-class.
- **Verification-first**: tests/linters/benchmarks are the operational spec.

## What the tweet is claiming (post-first)

Numman's tweet is an enthusiastic field report: a plugin called “Oh My OpenCode” (aka `oh-my-opencode`) is “better than Claude Code and Codex CLI for complex problems”, because it “frankensteined” the best ideas from major coding harnesses into OpenCode.

Highlights called out explicitly in the tweet:

- **Multi-model orchestration** (named roles like oracle/librarian/explore/front-end/doc writer/multimodal).
- **Smart auto-compaction with handover notes** (to survive context limits).
- **Subagent messaging queued to parent** (reducing multi-agent chaos).
- **Advanced LSP support** (beyond OpenCode defaults).
- **Full configurability** of agents and tools.
- **Safe execution controlled by tool permissions**.
- A strong caution: this can spawn “100s of agents” quickly, so **tokens burn fast**; you need **good git hygiene + protective validations + CI/CD**.

The tweet frames this as a convergence on what “effective autonomous coding agents” need in practice: orchestration + safety + context management + strong tooling.

## What oh-my-opencode actually is (deep dive)

oh-my-opencode is an OpenCode plugin that packages a fairly comprehensive “agent harness layer”:

### Evidence map (tweet → code)

This plugin is not “just prompts”; it uses OpenCode’s plugin API (events + tools) plus direct access to OpenCode’s on-disk storage.

- **Multi-model orchestration + roles** → built-in agent configs in `src/agents/*` and agent registration/merging in `src/index.ts`.
- **Smart auto-compaction + real handover notes** → `src/hooks/preemptive-compaction/*` + `src/hooks/compaction-context-injector/*` + `src/hooks/anthropic-auto-compact/*`.
- **Subagent messages queued to parent** → background sessions + parent notification in `src/features/background-agent/manager.ts` + `src/tools/background-task/*` + `src/tools/call-omo-agent/*`.
- **Advanced LSP support** → 11 LSP tools registered in `src/tools/index.ts` (implemented under `src/tools/lsp/*`).
- **Configurability** → schema + config merging in `src/config/*` and `loadPluginConfig()` in `src/index.ts`.
- **Safety controlled by permissions** → agent tool allow/deny in `src/agents/*` and plugin-wide permission defaults + per-agent overrides in `src/index.ts`.

### 1) Team-lead + specialists (multi-agent, multi-model)

The README positions a primary orchestrator agent (named “Sisyphus”) that delegates to specialist agents (oracle/librarian/explore/etc.) and supports background execution.

What’s notable is that specialization isn’t just prompt flavor; it’s tied to:

- **task type** (architecture, search, docs, UI, multimodal extraction),
- **tool access** (LSP/AST tools, web search, code search),
- and operational hooks (resume, recovery, truncation).

**Implementation detail:** Sisyphus isn’t “just another agent”; the plugin can make it the default agent via config mutation:

- If enabled, `src/index.ts` sets `config.default_agent = "Sisyphus"` (comment references OpenCode PR `#5843`).
- Built-in agents choose different default models:
  - Sisyphus: `anthropic/claude-opus-4-5` (`src/agents/sisyphus.ts`)
  - Oracle: `openai/gpt-5.2` (`src/agents/oracle.ts`)
  - Explore: `opencode/grok-code` (`src/agents/explore.ts`)
  - Frontend/UI: `google/gemini-3-pro-preview` (`src/agents/frontend-ui-ux-engineer.ts`)
  - Multimodal: Gemini Flash (`src/agents/multimodal-looker.ts`)

### 2) Anti-halting as a built-in mechanism

They explicitly ship a “Todo Continuation Enforcer”: the harness nudges the agent to keep going until TODOs are done, i.e. “kills the chronic LLM habit of quitting halfway”.

**Implementation detail:** on `session.idle`, if there are incomplete todos, it starts a short countdown and injects a continuation prompt back into the session.

- Hook: `src/hooks/todo-continuation-enforcer.ts`
- Guardrails include:
  - only runs for “main session” (unless a known subagent session),
  - skips if background tasks are still running,
  - skips if the last message’s tool permissions disallow writing,
  - skips in plan-mode agents.

This is the key distinction between “agents are flaky” vs “the harness makes flakiness survivable”.

### 3) Background agents + “queue results to parent”

The tweet’s “subagent messages queued to parent” is implemented using **multiple OpenCode sessions per task**.

- Background sessions are created with `parentID`, then run via `session.promptAsync()` (`src/features/background-agent/manager.ts`).
- Completion detection is event-driven (`session.idle`) plus periodic polling (`session.status()` + `session.messages()`).
- Parent notification is implemented as an injected message back into the parent session (same agent/model when possible).
- Public surface area:
  - `background_task` / `background_output` / `background_cancel` tools (`src/tools/background-task/*`)
  - `call_omo_agent` tool for “explore/librarian” (sync or async) (`src/tools/call-omo-agent/*`)

### 3) IDE-grade semantic tooling for agents (LSP + AST-grep)

The project’s philosophy is: humans get IDE superpowers; agents should too. It exposes a set of LSP-driven tools (hover/definition/references/rename/code actions/diagnostics) plus AST-grep search/replace.

This is aimed at:

- reducing token waste vs “grep + guess”,
- making refactors more reliable (rename/code actions),
- and catching errors earlier (diagnostics).

**Implementation detail:** the plugin registers a tool suite intended to make the agent behave more like an IDE user:

- LSP tools: `lsp_hover`, `lsp_goto_definition`, `lsp_find_references`, `lsp_document_symbols`, `lsp_workspace_symbols`, `lsp_diagnostics`, `lsp_servers`, `lsp_prepare_rename`, `lsp_rename`, `lsp_code_actions`, `lsp_code_action_resolve` (`src/tools/index.ts`).
- AST-grep tools: `ast_grep_search`, `ast_grep_replace` (`src/tools/index.ts`, `src/tools/ast-grep/*`).

### 4) Context management: truncation + monitoring + auto-compact + recovery

oh-my-opencode includes multiple “session hygiene” features:

- **Context Window Monitor**: prompts/behavior changes when context utilization is high.
- **Grep/Tool Output truncation**: cap or truncate huge outputs to preserve headroom.
- **Anthropic Auto Compact**: auto summarize/compact on token-limit events (Claude-specific in their naming).
- **Session Recovery**: recover from missing tool outputs, empty messages, and “thinking block” failures; optionally auto-resume.

The underlying idea is consistent: context failure is expected, and the harness should recover without manual babysitting.

**Implementation detail:** there are two distinct compaction modes:

- **Preemptive compaction** (before overflow): watches token usage, triggers `session.summarize()` once a threshold is crossed, then resumes with “Continue” (`src/hooks/preemptive-compaction/*`).
- **Error-triggered compaction** (after overflow): parses Anthropic token limit errors and attempts recovery via truncation + compaction (`src/hooks/anthropic-auto-compact/*`).

The “real handover notes” part is made explicit by injecting summary requirements before compaction:

- `src/hooks/compaction-context-injector/index.ts` injects a prompt requiring summary sections: user requests, final goal, work completed, remaining tasks, must-not-do.

The “recovery” story also includes direct repair of certain malformed sessions:

- `src/hooks/session-recovery/*` detects errors like missing tool results / thinking-block ordering and patches messages (API + filesystem fallback).

### 5) Trust boundary + safety posture via permissions

The plugin supports per-agent permission controls (edit/bash/webfetch/external-directory/etc.) and “ask/allow/deny” gating.

This is the right primitive for safe-by-default autonomy, but it’s still a “harness-level” control (as opposed to stronger OS-level sandboxing).

**Implementation detail:** the plugin also sets permissive defaults (useful but risky):

- In `src/index.ts`, it sets `config.permission.webfetch = "allow"` and `config.permission.external_directory = "allow"`.
- Many specialist agents are configured with constrained tool access (ex: explore disables write/edit; multimodal-looker disables read and avoids recursion).

### 6) Compatibility + interoperability as growth strategy

They invest heavily in a Claude Code compatibility layer:

- loads commands/skills/agents/hooks/MCP configs from Claude-style locations,
- stores session TODOs and transcripts in Claude-compatible formats,
- aims to reduce switching costs and “setup friction”.

This is a clear product strategy: win by being the drop-in “better harness” while staying open/extensible.

**Implementation detail:** the compatibility layer is fairly literal:

- Loads Claude-style commands/agents/skills/MCP and plugins from `~/.claude/*` (`src/features/claude-code-*-loader/*`).
- Discovers “installed Claude plugins” via `~/.claude/plugins/installed_plugins.json` + `.claude-plugin/plugin.json` manifests (`src/features/claude-code-plugin-loader/loader.ts`).
- Implements Claude hook equivalents (PreToolUse/PostToolUse/UserPromptSubmit/Stop/etc.) (`src/hooks/claude-code-hooks/*`).

### 7) Rules injection as a harness primitive

This is a subtle but high-leverage idea: the harness automatically injects relevant “rules files” into tool outputs when the agent touches files.

- `src/hooks/rules-injector/index.ts` tracks read/write/edit/multiedit (including batched tool calls) and appends matching rule content to the tool output.
- It deduplicates by realpath/content-hash, uses a context-aware truncation helper, and clears state on `session.compacted`.

### 8) Multimodal extraction as a separate session

The plugin has a `look_at` tool that creates a child session, attaches a file (image/pdf/etc), and uses a dedicated multimodal agent to extract the requested information (`src/tools/look-at/tools.ts`).

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### Alignment (same problems, similar conclusions)

- **Anti-halting is mandatory** for real-world agent loops. oh-my-opencode ships it explicitly (TODO continuation + auto-resume).
- **Context is a reliability limiter**. They treat truncation/compaction/monitoring/recovery as core.
- **Specialization + delegation** reduces context pressure and makes long tasks tractable.
- **Permission gating** is necessary when agents can run commands.
- **Artifacts matter**: transcripts + TODO state improve debuggability and continuity.

### Gaps (where AH is still a different product class)

- oh-my-opencode is a powerful harness _inside_ a developer tool (OpenCode), but it doesn’t try to be the underlying execution substrate.
- **AH differentiation** is the substrate: sandboxed execution, time-travel/rollback semantics, multi-OS verification, and long-horizon reproducibility.
  - A harness can gate tools; a substrate can enforce isolation, snapshotting, and deterministic replay across runs.

### Opportunities for AH (ideas to adopt or reinforce)

- **Make “anti-halting” concrete**: TODO continuation + structured “resume plan” artifacts should be built-in and tied to snapshots/time-travel.
- **Give agents semantic tools**: treat LSP/AST refactors as first-class verifiers/transformers (safer than regex edits).
- **Engineer context as a system**: enforce headroom budgets; truncate noisy outputs; auto-compact with _structured_ handover notes; integrate recovery.
- **Model/role orchestration**: support “team topology” as a product surface (cheap explorer, deep reviewer, UI specialist) with explicit contracts and cost budgets.
- **Compatibility layers**: reduce adoption friction by being interoperable with existing rule/skill ecosystems where safe.

Additional new AH-relevant learnings from this deeper inspection:

- “Subagent messages queued to parent” is really “multi-session + notify on completion”. In AH terms: a first-class _job graph_ with backpressure and cheap status.
- Their compaction handover template is closer to a **structured continuation contract** than a generic summary. AH should keep compaction/handoff structured.
- Auto-injecting rule files on “file touched” is a strong low-friction alternative to requiring the user to manually paste instructions.

## Competitive read (is this competing with Agent Harbor?)

It’s adjacent and partially overlapping:

- Competes in the **agent harness UX** layer (how agents are orchestrated; what tools they have; how sessions survive).
- AH’s moat is deeper if we execute: **secure autonomy + time-travel + multi-OS verification + reproducibility** (substrate + orchestration).

Practically, oh-my-opencode is a strong signal of where users find immediate value: “battery-included harness” features that make long runs survivable.

## Practical takeaways for AH roadmap

- Treat “agent stopped halfway”, “tool output too big”, and “context blew up” as first-class failure modes with automatic recovery paths.
- Ship semantic code tooling (LSP/AST) as core harness capabilities, not optional integrations.
- Put cost controls next to parallelism (spawn limits, budgets, and verifier-driven early stopping) to avoid “token burn” traps.
- Preserve durable artifacts (TODOs, run transcripts, verifier outputs) and attach them to snapshots so time-travel is actionable, not just storage.

## Failure modes / assumptions (updated)

- **Tight coupling to OpenCode internals**: some features read/write OpenCode’s on-disk message storage for metadata injection (`src/features/hook-message-injector/*`). This is powerful, but may be brittle across upstream storage/schema changes.
- **Safety posture is mixed**: tool permission gating helps, but the plugin also sets permissive defaults (`webfetch`, `external_directory`) and leans on user discipline.
- **Harness complexity**: many hooks interact (compaction, recovery, todo continuation, background tasks). Emergent behavior and hard-to-debug loops are plausible.
