---
title: Shared Agent Configuration — Subagents
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode -->

# Custom subagents

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3.

A **subagent** is a named helper the main agent can delegate to, with its own
prompt, tool set and model. Claude Code, Codex, Gemini CLI, Qwen Code, Copilot
CLI, Cursor, OpenCode, Grok Build and Antigravity all define them as a
Markdown (or TOML) file whose body is the system prompt.

## Keys

`agent-config.subagents.<name>` (name rules as for commands, without `:`):

| Key                             | Type                                   | Meaning                                                                                                                                        |
| ------------------------------- | -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `description`                   | string                                 | When the main agent should delegate to it. Required.                                                                                           |
| `prompt` / `prompt-file`        | file-reference string / file reference | The subagent's system prompt. Exactly one.                                                                                                     |
| `tools`                         | array of neutral tool names            | The tools it may use. Absent: the main agent's tools.                                                                                          |
| `disallowed-tools`              | array of neutral tool names            | Removed from `tools`.                                                                                                                          |
| `read-only`                     | bool, default `false`                  | Shorthand for `disallowed-tools = ["edit", "write", "shell"]`; the only tool control some agents have (Cursor `readonly`).                     |
| `model`                         | string, default `inherit`              | `inherit`, a tier (`fast`, `balanced`, `strongest`) or an exact model ([Session-Settings.md](Session-Settings.md#model-and-reasoning-effort)). |
| `effort`                        | effort level                           | As `agent-config.effort`.                                                                                                                      |
| `max-turns`                     | integer                                | A turn limit, where the agent has one.                                                                                                         |
| `skills`                        | array of skill names                   | Skills preloaded for it.                                                                                                                       |
| `mcp-servers`                   | array of server names                  | MCP servers it may use (from `agent-config.mcp-servers` or an enabled Extension).                                                              |
| `agents`, `enabled`, `required` | as for commands                        |                                                                                                                                                |

### Neutral tool names

`read`, `search` (glob and grep), `edit`, `write`, `shell`, `web-fetch`,
`web-search`, `subagent`, `skill`, `todo`, and `mcp:<server>` or
`mcp:<server>:<tool>`. Each launcher maps them to the agent's tool names (Claude
Code `Read`/`Glob`/`Grep`/`Edit`/`Write`/`Bash`/`WebFetch`/`WebSearch`/`Agent`,
Antigravity `read_file`/`edit_file`/`write_file`/`run_command`, OpenCode
`read`/`edit`/`shell`/`subagent`, and so on). The same vocabulary is used by
[Permissions.md](Permissions.md) and the hook `matcher` in [Hooks.md](Hooks.md),
and is defined once, in `ah-agents`, with one mapping per agent.

A tool list an agent cannot express (Cursor has only `readonly`; Kimi ignores
`model`) is delivered as the nearest restriction that is **no wider** than the
request, and reported `partial` with what was lost; when even that is wider,
the subagent is `unsupported` for that agent.

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record.

| Agent                           | Native form                                                                                                                                              | Notes                                                     |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| Claude Code                     | `--agents '<json>'` (session-private), fields `description`, `prompt`, `tools`, `disallowedTools`, `model`, `effort`, `maxTurns`, `skills`, `mcpServers` | aliases `sonnet`/`opus`/`haiku`/`fable`/`inherit`         |
| Codex CLI                       | `$CODEX_HOME/agents/<name>.toml`: `name`, `description`, `developer_instructions`, `model`, `model_reasoning_effort`                                     | no per-agent tool list: `tools` → `partial` unless absent |
| Gemini CLI                      | `agents/<name>.md` in the session's `.gemini/`: `tools`, `mcpServers`, `model`, `max_turns`                                                              |                                                           |
| Qwen Code                       | `agents/<name>.md` in the session's `.qwen/`: `tools`, `disallowedTools`, `model`, `approvalMode`                                                        |                                                           |
| Copilot CLI                     | `$COPILOT_HOME/agents/<name>.agent.md`: `description`, `tools`, `model`, `reasoningEffort`, `mcp-servers`                                                |                                                           |
| Cursor CLI                      | `.cursor/agents/<name>.md` (delivery rule 3; the CLI reads only the project directory): `model`, `readonly`                                              | tools → `readonly` only                                   |
| OpenCode                        | `agents/<name>.md` in the session's config dir, `mode: subagent`, `permissions`                                                                          | tools become permission rules                             |
| Grok Build                      | `--agents '<json>'`                                                                                                                                      |                                                           |
| Antigravity CLI                 | `config/agents/<name>.md` in the session's `~/.gemini/`: `tools`, `model` (`flash`/`pro`/`inherit`), `skills`, `mcpServers`                              |                                                           |
| Muse                            | `--agents '<json>'`; `unverified`                                                                                                                        |                                                           |
| Amp, Goose, ZCode, MiniMax Code | `unsupported` (Amp: plugin code only; Goose: recipes; ZCode: none documented; MiniMax: undocumented)                                                     |                                                           |
