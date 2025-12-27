# Codebuff (`codebuff`) — Competitor Notes

<!-- cspell:ignore Codebuff codebuff manicode OpenTUI opentui Contentlayer PostHog posthog -->

Sources inspected (fetched `2025-12-13`):

- Tweet announcing “new Codebuff” + install hint (`https://x.com/jahooma/status/1992004558323884292`)
- NPM package metadata (`https://registry.npmjs.org/codebuff/latest`)
- GitHub repo `CodebuffAI/codebuff` (shallow clone to `/tmp/codebuff_repo`)

## What they lead with

- **“Most performant coding agent”** relaunch messaging (tweet).
- **Benchmark/competition framing**: “Codebuff beats Claude Code … on our evals across 175+ coding tasks” (repo `README.md`).
- **Multi-agent orchestration**: file explorer → planner → editor → reviewer (repo `README.md`).
- **Customization**: user-defined agents + “agents are the new MCP” framing; published agent store concept (repo `README.md`, `knowledge.md`).
- **Model choice**: “any model on OpenRouter” + multiple providers (repo `README.md`, `knowledge.md`).

## Tech stack angles (how it’s built / how it runs)

### Distribution & runtime model

- **Two-layer CLI delivery**:
  - `npm install -g codebuff` installs a small Node wrapper (`cli/release/*` packaged as the public `codebuff` NPM artifact).
  - First run auto-downloads a **platform-specific native binary** from `https://codebuff.com/api/releases/download/{version}/codebuff-{os}-{arch}.tar.gz` and stores it under `~/.config/manicode/` (repo `cli/release/index.js`).
  - Wrapper checks NPM for latest version, **auto-updates** by downloading a new binary, and performs a basic `--version` smoke test before swapping binaries (repo `cli/release/index.js`).

- **Binary is built with Bun**:
  - `bun build --compile` produces the standalone executable (repo `cli/scripts/build-binary.ts`).

### Local tools + remote orchestration

- **Client/server split** (core product architecture):
  - SDK/CLI sends prompts + selected context to a **Codebuff web API**.
  - Agent runtime streams responses back.
  - **Tool execution happens locally** via the SDK (file reads/edits, terminal commands, search, etc.) to satisfy tool calls (repo `knowledge.md`).

### Agent system implementation

- **Agents are first-class programmable objects**:
  - LLM-based agents defined by prompts in `.agents/`.
  - Programmatic agents as JS/TS generator functions (`handleSteps`) that can implement control-flow and spawn subagents (repo `README.md`, `knowledge.md`).
  - Programmatic agent code runs in a **QuickJS sandbox** (repo `knowledge.md`).

- **Tooling surface** (examples from docs):
  - Tools include `read_files`, `write_file`, `str_replace`, `run_terminal_command`, `code_search`, `spawn_agents`, etc. (repo `knowledge.md`).

### UI stack (CLI)

- CLI is a **terminal UI** built on:
  - **React** + `@opentui/*` (OpenTUI) and Yoga layout for terminal rendering (repo `cli/package.json`).
  - Image handling (`terminal-image`, `jimp`) and logging (`pino`) (repo `cli/package.json`).

### Web/app stack (hosted product)

The repo contains a hosted web app (store/docs/auth/billing) with:

- **Next.js** (`next@14.x`) + React 18 (repo `web/package.json`).
- **Auth**: `next-auth` + Drizzle adapter (repo `web/package.json`).
- **DB**: Postgres (`pg`) (repo `web/package.json`, `knowledge.md` mentions dev DB via Docker).
- **Payments**: Stripe (`stripe` server SDK + `@stripe/stripe-js`) (repo `web/package.json`).
- **Docs/content**: MDX + Contentlayer (repo `web/package.json`).
- **Telemetry**: PostHog (`posthog-js`, and `posthog-node` elsewhere in repo) (repo `.env.example`, `common/src/analytics.ts`).

### “Under the hood” parsing / evaluation infrastructure

- **Code parsing/analysis** shows up in dependencies:
  - Tree-sitter + WASM bindings (`web-tree-sitter`, `@vscode/tree-sitter-wasm`) (repo `sdk/package.json`).
- **Evals are a product story**:
  - “Git commit reconstruction” evaluation harness: reimplement real OSS commits over multiple turns; judged by Gemini 2.5 Pro with multiple judges and median scoring (repo `evals/README.md`).

## Open questions (not resolved from current sources)

- Where the hosted “agent runtime” actually runs (infrastructure details), and what data retention/privacy guarantees look like by default.
- What the default model routing/blending logic is (beyond “multiple providers / OpenRouter”).
- The permission model for local tool execution (prompting/approvals vs “dangerously run” modes).
