---
title: Shared Agent Configuration — Hooks
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode -->

# Lifecycle hooks

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3. Security-critical ([README § Security](README.md#security)).

A **hook** runs a command when something happens in the agent's session: a
session starts, the user submits a prompt, a tool is about to run or has run,
the agent stops. A hook on a "before" event can block the action. Claude
Code's hook format is the de facto common shape (Qwen, Grok, ZCode, Muse,
MiniMax and Crush accept it, Copilot accepts its event names, Codex and Cursor
copy its decisions), but payloads, event names and decision spellings differ.

A user writes a hook **once** against a neutral payload. Agent Harbor
registers, in each agent's native hook configuration, one entry per hook that
runs `ah agent-hook run <hook-id>`; that shim translates the agent's native
input into the neutral payload, runs the user's command, and translates its
answer back.

## Keys

`[[agent-config.hooks]]` is an array of tables, merged by concatenation across
layers (system first). An `id` is unique within one layer; an entry whose `id`
(explicit or default) is that of a lower layer's entry replaces it whole, in its
place in the order, and an entry of only `id` and `enabled` is a toggle that
removes (`false`) or restores (`true`) it. The default `id` is `h-` and the
FNV-1a hash of the entry. Each entry:

| Key                 | Type                                                                                          | Meaning                                                                                                                                                                                                                         |
| ------------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`                | string                                                                                        | Stable identifier, unique within a layer (a duplicate is a fault of the layer); a higher layer's entry with the same `id` replaces it. Default: a hash of the entry.                                                            |
| `event`             | neutral event name                                                                            | Required. See below.                                                                                                                                                                                                            |
| `matcher`           | neutral tool name or glob over them                                                           | For tool events only (`pre-tool-use`, `post-tool-use`, `post-tool-use-failure`, `permission-request`): which tools (`edit`, `shell`, `mcp:github:*`). A glob outside `mcp:` must match a neutral tool name. Absent: every tool. |
| `command`           | array of strings (argv) or string (run by the [command execution shell](../Configuration.md)) | Required.                                                                                                                                                                                                                       |
| `timeout-secs`      | integer, default `60`                                                                         |                                                                                                                                                                                                                                 |
| `on-failure`        | `allow` \| `block`, default `allow`                                                           | What a crash or timeout of the command means on a blocking event.                                                                                                                                                               |
| `agents`, `enabled` | as for commands                                                                               |                                                                                                                                                                                                                                 |

### Neutral events

`session-start`, `session-end`, `user-prompt-submit`, `pre-tool-use`,
`post-tool-use`, `post-tool-use-failure`, `permission-request`, `stop`,
`subagent-start`, `subagent-stop`, `pre-compact`, `notification`.

### The neutral payload and answer

The command receives on standard input one JSON object:
`{ "event", "agent", "agent_version", "session_id", "cwd", "tool"` (neutral
name, tool events only)`, "tool_native", "input"` (the tool's arguments as the
agent gave them)`, "prompt"` (`user-prompt-submit`)`, "native" }` (the agent's
own payload, unmodified). It may answer on standard output with
`{ "decision": "allow" | "deny" | "ask", "reason", "additional_context" }`;
exit status 2 means `deny` with standard error as the reason, as in every
surveyed agent. An answer an agent cannot express (`ask` on Codex's
`pre-tool-use`) is translated to the stricter decision it can (`deny`) and
the launch report says so.

## Native registration

| Agent           | Where the shim is registered                                                                       | Events not available (reported `unsupported`)                     |
| --------------- | -------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| Claude Code     | `hooks` in the session's `--settings` file                                                         | none                                                              |
| Codex CLI       | `hooks.json` in `$CODEX_HOME`, entry pre-trusted by hash (README § Security)                       | `notification`                                                    |
| Gemini CLI      | `hooks` in the session's `.gemini/settings.json` (`BeforeTool`, `AfterTool`, …)                    | `permission-request`, `subagent-*`, `post-tool-use-failure`       |
| Qwen Code       | `hooks` in the session's `.qwen/settings.json` (Claude names)                                      | none                                                              |
| Copilot CLI     | `$COPILOT_HOME/hooks/agent-harbor.json` (`version: 1`)                                             | none                                                              |
| Cursor CLI      | `hooks.json` in the session's `~/.cursor/`                                                         | `permission-request`                                              |
| OpenCode        | a generated plugin in the session's config dir that calls the shim                                 | measured in the milestone                                         |
| Amp             | a generated TypeScript plugin in the session's `~/.config/amp/plugins/`                            | all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`  |
| Goose           | an Open Plugins `hooks/hooks.json` in the session's `~/.agents/plugins/`                           | `permission-request`, `subagent-*`, `pre-compact`, `notification` |
| Grok Build      | `$GROK_HOME/hooks/agent-harbor.json` (Claude shape)                                                | none known                                                        |
| Antigravity CLI | `config/hooks.json` in the session's `~/.gemini/` (camelCase decisions)                            | all but `session-start`, `pre-tool-use`, `post-tool-use`, `stop`  |
| ZCode           | `hooks.events` in the session's `~/.zcode/cli/config.json`, trusted with `zcode hooks trust grant` | `subagent-*`, `pre-compact`, `notification`, `session-end`        |
| Muse, MiniMax   | `unverified`                                                                                       |                                                                   |

The shim entries are ordered after Agent Harbor's own hooks
([Stackable-Hooks-Coordination-ABI.md](../Stackable-Hooks-Coordination-ABI.md));
a deny from either is a deny.
