# OpenCode (`opencode.ai`) — Competitor Notes

<!-- cspell:ignore opencode opncd zed sst anoma ly bunfig xdg -->

Sources inspected (fetched `2025-12-28`):

- Product site: https://opencode.ai/
- Docs index: https://opencode.ai/docs/
- Key docs pages:
  - Rules / `AGENTS.md`: https://opencode.ai/docs/rules
  - Permissions: https://opencode.ai/docs/permissions
  - Agents: https://opencode.ai/docs/agents
  - Tools: https://opencode.ai/docs/tools
  - Server (OpenAPI): https://opencode.ai/docs/server
  - ACP support: https://opencode.ai/docs/acp
  - MCP servers: https://opencode.ai/docs/mcp-servers
  - Plugins: https://opencode.ai/docs/plugins
  - Enterprise: https://opencode.ai/docs/enterprise
  - Share: https://opencode.ai/docs/share
  - Troubleshooting (storage locations): https://opencode.ai/docs/troubleshooting
  - Zen (their optional gateway): https://opencode.ai/docs/zen
- Open-source repo: https://github.com/sst/opencode (shallow cloned to `/tmp/opencode_repo` @ `d6db6ff198c4513ca5511ae49b03d4277bc21718`)

## What they lead with (product angles)

- **“Open source AI coding agent”** usable in **terminal, desktop app, or IDE** (`opencode.ai`, README).
- **Provider-agnostic**: “free models included or connect any model”, supports **75+ providers via Models.dev**; includes “login with Claude Pro/Max account” marketing (`opencode.ai`, docs).
- **LSP enabled**: “automatically loads the right LSPs for the LLM” (`opencode.ai`).
- **Multi-session**: run multiple agents in parallel on the same project (`opencode.ai`).
- **Share links**: public URL per session (opt-in/disableable) (`opencode.ai`, `docs/share`).
- **Privacy-first** positioning: “does not store any of your code or context data” (except share) (`opencode.ai`, `docs/enterprise`).

## Core workflow primitives (UX + harness)

- **Primary agents + subagents**
  - Built-in primaries: **Build** (full access), **Plan** (restricted / ask-by-default) (`docs/agents`, README).
  - Built-in subagents: **General** (multi-step research), **Explore** (fast codebase exploration) (`docs/agents`).
  - UI supports **child sessions** and navigation between parent/children with keybinds (`docs/agents`).
- **Session lifecycle control**
  - Sessions can be **forked at a message**, **aborted**, **reverted** (message or part), **summarized/compacted**, and **diffed** via server API (`docs/server`, `docs/tui`).
  - Local storage includes project/session/message data (see storage section) (`docs/troubleshooting`).
- **TUI ergonomics**
  - File mentions via `@` (fuzzy path lookup inserts file content).
  - Shell command prefix `!` (adds output as tool result).
  - Slash commands like `/compact`, `/undo`, `/redo`, `/share`, `/unshare`, `/export` (`docs/tui`).

## Permission model (notable safety rails)

- Central config `permission` supports `allow` / `ask` / `deny` for:
  - `edit`, `bash`, `skill`, `webfetch`, `doom_loop`, `external_directory` (`docs/permissions`).
- **Per-command bash policy**: `permission.bash` can be a rule map with **glob wildcards**; supports a `*` catch-all override (`docs/permissions`).
- “Accept always” is **session-scoped**, and applies to a normalized command prefix (`git log` ⇒ `git log *`) (`docs/permissions`).
- Pipelines are parsed with tree-sitter; “accept always” applies per command segment (`docs/permissions`).
- **Doom-loop detector**: if the same tool is called **3× with identical args**, it triggers `doom_loop` gating (`docs/permissions`).
- **External directory gating**: prompts when file ops hit paths outside the working directory (`docs/permissions`).

## Extensibility (where they’re building ecosystem gravity)

- **Rules/instructions as code**
  - `AGENTS.md` is the primary “rules file”; supports global `~/.config/opencode/AGENTS.md` + project root traversal; merges global+local (`docs/rules`).
  - `instructions` field in `opencode.json` supports file paths + glob patterns (including Cursor rules files) (`docs/rules`, `docs/config`).
  - `/init` scans project and generates `AGENTS.md` (“Analyze app and create `AGENTS.md`” also appears as server API) (`docs/rules`, `docs/server`).
- **Plugins**
  - JS/TS modules in `.opencode/plugin` (project) or `~/.config/opencode/plugin` (global) with hooks over events like `session.compacted`, `session.diff`, `tool.execute.before/after`, etc. (`docs/plugins`).
  - Plugins run with Bun shell `$` plus an SDK client (`docs/plugins`).
- **Custom tools**
  - `.opencode/tool/*.ts` (or global) exports tool definitions via `@opencode-ai/plugin` and can call arbitrary scripts (Python example) (`docs/custom-tools`).
- **Skills**
  - `SKILL.md` discovery supports `.opencode/skill/*/SKILL.md` + global + **Claude-compatible** `.claude/skills/*/SKILL.md` paths (`docs/skills`).
  - Skills load on-demand via a `skill` tool; access can be hidden/allowed/asked via permissions (pattern-based) (`docs/skills`, `docs/permissions`).
- **MCP**
  - Local + remote MCP servers; remote supports OAuth (dynamic client registration) and token storage (`docs/mcp-servers`).
  - Explicit warning: MCP tool schemas can bloat context; be selective (`docs/mcp-servers`).
- **ACP**
  - Runs as an ACP subprocess (`opencode acp`) speaking JSON-RPC over stdio for ACP-compatible IDEs (Zed, JetBrains, Neovim adapters) (`docs/acp`).

## Execution model / architecture (relevant to Agent Harbor)

- **Client/server split**:
  - Running `opencode` starts both a TUI client and a local server; `opencode serve` runs headless HTTP server (`docs/server`, README).
  - Server exposes **OpenAPI 3.1** and SSE event streams; SDK is generated from the spec (`docs/server`).
  - TUI can be driven via a `/tui` endpoint (used by IDE plugins) (`docs/server`).
  - `opencode attach` connects a TUI to a remote backend (e.g., `opencode web` on another machine) (`docs/cli`).
- **Local storage paths**:
  - Logs: `~/.local/share/opencode/log/` (macOS/Linux) (`docs/troubleshooting`).
  - Data: `~/.local/share/opencode/` with `auth.json` and `project/*/storage/` session/message data (`docs/troubleshooting`).
  - Provider packages are dynamically installed/cached under `~/.cache/opencode` (`docs/troubleshooting`).
- **Network hardening**:
  - Supports standard proxy env vars + `NODE_EXTRA_CA_CERTS`; warns to bypass proxy for local server (`NO_PROXY=localhost,127.0.0.1`) to prevent loops (`docs/network`).

## Privacy / Enterprise / Pricing

- Core claim: OpenCode doesn’t store code/context; exceptions are **share pages** and Zen gateway usage (provider-dependent) (`docs/enterprise`, `docs/share`, `docs/zen`).
- Enterprise: per-seat, central config + SSO + internal AI gateway; can disable other providers and (future) self-host share pages (`docs/enterprise`).
- Zen: optional pay-as-you-go gateway of “tested/verified” model/provider combos; publishes endpoints and token pricing table (`docs/zen`).

## Agent Harbor learnings (practical)

- **Permissioning should be programmable, not binary**
  - Per-command `bash` rules with wildcards + pipeline-aware parsing + session-scoped “accept always” is a strong operator UX pattern (`docs/permissions`).
- **Anti-halting needs mechanical triggers**
  - Doom-loop detection (same tool call repeated) is a minimal, explicit anti-spin primitive that pairs well with AH’s long-run “secure YOLO” goal (`docs/permissions`).
- **Expose “fork at message” as a first-class timeline action**
  - OpenCode’s session fork/revert/diff endpoints show a pragmatic “time travel light” abstraction at the conversation/message layer (`docs/server`).
  - AH can map these concepts onto filesystem snapshots (stronger) while keeping the UX affordance (“fork here”) consistent.
- **Multi-client protocol matters**
  - OpenAPI + SDK + SSE events + ACP = broad surface area for building UIs and integrations; AH can mirror this pattern for provider-agnostic runners (`docs/server`, `docs/acp`).
- **Ecosystem gravity comes from compatibility**
  - OpenCode’s explicit Claude-compatibility surfaces (`AGENTS.md`, `.claude/skills`) lower switching costs; AH should keep interop a priority (`docs/rules`, `docs/skills`, `docs/ecosystem`).
- **Keep raw tool outputs out of the model context when possible**
  - Their filesystem-first + compaction hooks + pointer-based references matches our “artifacts-first” direction; AH can harden this with snapshots + replay (`docs/tui`, `docs/plugins`, `docs/server`).

## Open questions / follow-ups

- The exact semantics of “multi-session in one project” vs workspace isolation (process/fs boundaries, env separation, and conflict avoidance) aren’t clear from docs.
- How robust is “revert” (purely tool-message rollback vs actual filesystem state restoration) compared to true snapshotting?
- What data is sent to servers for share pages (tool outputs? file contents? diffs?), and what redaction is possible besides disabling share?
