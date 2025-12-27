# HumanLayer / CodeLayer (`humanlayer/humanlayer`) — Competitor Notes

<!-- cspell:ignore HumanLayer humanlayer CodeLayer codelayer hlyr Baseten -->

Source inspected: `https://github.com/humanlayer/humanlayer` (commit `02f3bb203604061e80bd32858583ba6c7191d606`, cloned `2025-12-13`).

## What “orchestration layer” means (in current OSS)

In this implementation, “orchestration” is primarily a **local daemon (`hld/`) + APIs** that manage Claude Code sessions, plus a **desktop UI (`humanlayer-wui/`)** that drives it.

It is not just a UI that launches terminals; the daemon actively:

- Owns **session lifecycle** (create/launch, continue/fork, interrupt, status tracking) via REST/JSON-RPC (`hld/session/manager.go`, `hld/api/openapi.yaml`).
- Owns **approval gating** by injecting an MCP “permission prompt tool” into every Claude Code session, turning tool calls into approvals stored/served by the daemon (`hld/session/manager.go`, `hlyr/src/mcp.ts`).
- Owns **persistence & observability** (session metadata + event streams consumed by the UI) (`humanlayer-wui/docs/ARCHITECTURE.md`).

It does _not_ appear to be a “manager agent” that auto-decomposes tasks across multiple model workers; “multi-session” exists, but coordination is user-driven.

## “Superhuman for Claude Code” (features implemented)

### Keyboard-first UX

- Command palette + dense hotkey map for session list/detail workflows (approve/deny, fork view, model changes, etc.) (`humanlayer-wui/src/components/HotkeyPanel.tsx`).

### Tool-call visualization (diffs)

- Inline diff viewer for edit-like tool calls (e.g. `Edit`), including “split vs unified” modes (`humanlayer-wui/src/components/internal/ConversationStream/EventContent/EditToolCallContent.tsx`).

### Sub-agent / Task grouping

- Groups Task sub-events using `parentToolUseId` and auto-expands groups that contain pending approvals (`humanlayer-wui/src/components/internal/SessionDetail/hooks/useTaskGrouping.ts`).

### Fork + draft workflows

- API supports “continue or fork” sessions (`hld/api/openapi.yaml`).
- UI can create “draft” sessions and launch later (`humanlayer-wui/src/components/internal/SessionsEmptyState.tsx`).

### Speed knobs

- “Auto-accept edits” + “dangerously skip permissions” modes exist as explicit switches (`humanlayer-wui/src/components/HotkeyPanel.tsx`, `hlyr/src/commands/launch.ts`).

## “Advanced Context Engineering” (specific implementation tricks)

### Auto-injected approvals MCP (per session)

- The daemon injects a `codelayer` MCP server into every session and sets `permission_prompt_tool` to `mcp__codelayer__request_permission` (`hld/session/manager.go`).
- The MCP server (`humanlayer mcp claude_approvals`) creates an approval in the daemon and polls until approve/deny (`hlyr/src/mcp.ts`).

### Prompt/agent pack distribution (`.claude/`)

- `humanlayer claude init` installs a standardized `.claude/commands` + `.claude/agents` pack into any repo, and configures “always thinking” + token budget env (`hlyr/src/commands/claude/init.ts`).
- Their command templates encode a repeatable “read files fully → spawn specialized research agents → plan → implement → verify” workflow (see `.claude/commands/create_plan.md` and `.claude/commands/implement_plan.md` in their repo).

### Long-lived “thoughts” memory system (searchable)

- Notes live in a separate git repo and are linked into the code repo; a hard-linked `thoughts/searchable/` tree exists explicitly for search/AI tools (`hlyr/THOUGHTS.md`).

### UI context insertion surfaces

- Slash-command picker wired to daemon’s slash-command discovery (`humanlayer-wui/src/components/internal/SessionDetail/components/SlashCommandList.tsx`, `hld/api/openapi.yaml`).
- Fuzzy mention list that searches files _and_ discovers available agents from `.claude/agents` (`humanlayer-wui/src/components/internal/SessionDetail/components/FuzzyFileMentionList.tsx`, `hld/api/openapi.yaml`).

## Notable “provider hack” (proxy)

They can run Claude Code while routing Anthropic-format requests through a local proxy that translates to OpenAI chat completions and forwards to OpenRouter/Baseten/custom proxies:

- Daemon sets `ANTHROPIC_BASE_URL` to `/anthropic_proxy/{session_id}` when proxy is enabled (`hld/session/manager.go`).
- Proxy handler selects OpenRouter/Baseten/custom based on env/session config and injects auth (`hld/api/handlers/proxy.go`).

## Claims vs what’s visible in OSS snapshot

- README claims “remote cloud workers”, but I didn’t find OSS code that implements remote workers; what’s present is multi-session + isolated dev/stable daemon environments (`README.md`, `DEVELOPMENT.md`).
- Docs mention a `humanlayer tui` command, but it’s not implemented in `hlyr/src/index.ts` in this snapshot (possible doc drift or removed component).
