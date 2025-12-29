# Tembo Docs (“What is Tembo?” + core features) — Competitive notes vs Agent Harbor

<!-- cspell:ignore Tembo tembo SDLC cursorrules windsurfrules clinerules -->

Sources (Tembo docs):

- Welcome: <https://docs.tembo.io/welcome>
- Sandbox: <https://docs.tembo.io/features/sandbox-environment>
- Pull requests: <https://docs.tembo.io/features/pull-requests>
- Feedback loop: <https://docs.tembo.io/features/feedback-loop>
- Rule files: <https://docs.tembo.io/features/rule-files>
- Hooks: <https://docs.tembo.io/features/hooks>
- MCP servers: <https://docs.tembo.io/features/mcp-servers>
- Automations: <https://docs.tembo.io/features/automations>
- Prompting guide: <https://docs.tembo.io/prompting-guide>

This note summarizes Tembo’s product primitives as described in their docs, then maps them to Agent Harbor (AH).

## What Tembo is (docs-first)

Tembo positions itself as a “delegate work to any coding agent” system that:

- runs coding agents (Claude Code, Codex, Cursor, etc.) autonomously in an isolated sandbox,
- creates pull requests when work is done,
- iterates based on PR/MR comments (tagging `@tembo`),
- triggers work from integrations (Sentry, GitHub/GitLab, Linear/Jira, Slack, DB metrics),
- supports automations (scheduled/event triggers),
- supports rule files + hooks + MCP servers as primary extensibility mechanisms.

This is an **agentic SDLC automation platform** centered on “PRs as the unit of work + feedback”.

## Core product primitives (what’s notable)

### 1) “Detect → execute in sandbox → PR → feedback loop”

Tembo describes a standard loop:

1. **Detection**: issues via integrations (e.g., Sentry errors, database metrics) or manual assignment (Linear/Jira, dashboard tasks).
2. **Execution**: analyze the repo using a configured coding agent inside a sandbox.
3. **Pull request**: create PR/MR with context about the problem and solution.
4. **Feedback loop**: reviewer comments mentioning `@tembo` trigger further iterations (each iteration is treated as a separate task and consumes credits).

### 2) PR workflow details (small but high-leverage)

Tembo documents several “make PRs fit the team” mechanics:

- **PR template support**: reads standard template locations (e.g. `.github/pull_request_template.md`) and structures descriptions accordingly.
- **AI-generated commit messages**: derived from diff + issue context, updated as feedback arrives.
- **Signed commits** (GitHub): commits created via GitHub App show as “Verified”.
- Multi-repo selection:
  - explicit selection in dashboard tasks,
  - Linear prompts for choosing one or multiple repos,
  - Jira limitation noted (multi-repo not yet supported).

### 3) Sandbox environment: opinionated “known tooling” + optional isolation level

Tembo’s sandbox doc calls out:

- **Toolchain manifest**: enumerated pre-installed runtimes/tools (node/bun/pnpm, python/pipx, ruby/bundler/rubocop, erlang/elixir, go, rustup; plus `curl`, `lsof`, `strace`, etc.).
- Sandbox types:
  - **Docker (default)**: fast startup, general-purpose.
  - **QEMU**: VM-level isolation; “system-level access” and “custom kernels” for deeper tasks.
- **Nix flake dev shell** support:
  - detects `flake.nix` at repo root,
  - expects `devShells.x86_64-linux.default`,
  - runs commands inside `nix develop` for reproducible task execution.

### 4) Rule files: compatibility-first, “pick the first known file”

Tembo supports multiple common “instruction file” names (for compatibility with other agent tools) and uses the **first file found**:

- `tembo.md` (recommended), `AGENTS.md`, `CLAUDE.md`, `.cursorrules`, `.windsurfrules`, `.clinerules`, `.rules`, `AGENT.md`, `.github/copilot-instructions.md`, etc.

Their example rule file resembles a condensed “project README for agents”: setup commands, style rules, testing requirements, architecture principles, workflow rules.

### 5) Hooks: repo-local lifecycle commands + optional “auto-fix”

Hooks are configured via a `.tembo.json` file in repo root:

- `postClone`: run after cloning but before solving (install deps, set up env, migrations, seed data).
- `prePush`: run after edits but before pushing/PR (lint/test/build/security scan).
- `autoFix: true`: if a hook fails, Tembo “analyzes the error output and attempts to fix” before retrying.

This is essentially “user-defined quality gates” integrated into the agent workflow.

### 6) MCP as a first-class extension surface (and Tembo ships its own MCP server)

Tembo documents:

- Built-in MCP servers (Tembo tools, Playwright, Context7, Kernel/cloud browser infra).
- Integration MCP servers that appear after OAuth connections (e.g. GitHub tools, Linear tools).
- **Custom MCP servers** configured in org settings with JSON, supporting `stdio`, `http`, and `sse`.
- A public npm package `@tembo-io/mcp` so Tembo task management tools can be used from other MCP clients (e.g., Claude Desktop).

### 7) Automations: scheduled/event-triggered agents + templates + run history

Tembo frames automations as “the best PRs are the ones you don’t have to think about”:

- triggers:
  - **scheduled** (cron) and **event-driven** (PR opened/merged, Sentry error spike, Slack mention, etc.),
- configuration options:
  - instructions, triggers, MCP servers, agent selection,
- features:
  - templates and run history (success/failure, PRs created, messages posted).

### 8) Prompt contract: objective + context + acceptance criteria + technical details

Their prompting guide pushes a consistent “task spec” shape:

- title/objective,
- context/why,
- acceptance criteria (“how we know it’s done”),
- technical details (files/line numbers, constraints, links to observability).

## Mapping to Agent Harbor

### Overlap (directly related)

Tembo and AH overlap on several primitives:

- **“bring your own coding agent”** (Claude Code/Codex/Cursor/etc.) with model selection.
- **sandboxed execution** with a stable toolchain and controlled network/process boundaries.
- **rule files** as persistent repo-level guidance.
- **hooks** as lifecycle gates (run builds/tests before shipping).
- **MCP servers** as extensibility.
- **multi-repo tasks**.

### Key differences (how Tembo competes / doesn’t compete)

- Tembo is primarily a **cloud PR automation bot** (integrations → tasks → PRs → feedback loop) with dashboard-driven controls.
- AH is primarily a **local-first sandbox + orchestration substrate** (secure “YOLO mode for hours”, time-travel/forking, multi-OS leader/follower testing, deep audit/tracing).

Tembo’s docs do not emphasize “time-travel” or “session forking” semantics; their main correction path is “iterate PR via `@tembo` comments”. AH’s correction path is “rewind + fork timeline + change instructions + rerun”, which can be cheaper than multiple PR iterations when the agent went down a wrong architectural path.

### What AH can learn / steal (actionable)

- **PR/MR comment-driven feedback loop** as a first-class harness channel (explicit mention gating + progress indicators + iterative commits).
- **Compatibility-first instruction discovery** (support multiple common rule-file names and pick-first semantics) to reduce onboarding friction.
- **User-defined lifecycle hooks** in a simple repo-local config format (post-checkout, pre-verify, pre-push) plus an “auto-fix + retry” mode for verifier failures.
- **Nix devshell auto-detection** as a default “make the agent’s environment match the repo” behavior.
- **Ship an AH MCP server** as a reusable package so external MCP clients can create/list tasks, query runs, and attach to sessions.
- **Automation templates + run history** as UX: productize “fix Sentry issues”, “PR review”, “security scan”, etc. without requiring users to invent workflows.

## Competitive read

- Category: `agentic SDLC automation / PR bot + sandbox runner`.
- Strengths: deep integration surface (Sentry/Slack/Linear), PR-native workflow, Nix devshell support, MCP-first extensibility, user-defined hooks/quality gates.
- Likely gaps vs AH: local-first security posture, deep OS-level sandboxing across macOS/Linux, time-travel/forking as a primitive, and multi-OS parallel test orchestration.
