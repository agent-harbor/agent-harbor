---
title: Shared Agent Configuration — Subagents
status: proposed
last_updated: 2026-12-06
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
`mcp:<server>:<tool>`. Each launcher maps them to the agent's tool names
(Claude Code `Read`/`Grep`+`Glob`/`Edit`+`NotebookEdit`/`Write`/`Bash`/`WebFetch`/`WebSearch`/`Agent`/`Skill`,
Gemini CLI `read_file`/`grep_search`+`glob`+`list_directory`/`replace`/`write_file`/`run_shell_command`/…,
OpenCode `read`/`grep`+`glob`/`edit`/`write`/`bash`/`webfetch`/`websearch`/`task`/`skill`/`todowrite`,
Antigravity `read_file`/`edit_file`/`write_file`/`run_command`, and so on). The
same vocabulary is used by [Permissions.md](Permissions.md) and the hook
`matcher` in [Hooks.md](Hooks.md). The names and their parser are the
configuration validator's (`ah_config_types::agent_config::validate`); the
mapping is defined once, in `ah-agents`
(`crates/ah-agents/src/agent_config/tools.rs`), with one mapping per agent.
For each agent and neutral tool the mapping gives either the native names
(the first is the one the agent's configuration spells, such as a hook
matcher; Codex's hooks report its `exec_command` as `Bash`) or an explicit
unsupported with its reason: **unnamed**, when the agent may have such a tool
but no native name is recorded, or **absent**, when a recorded tool list of
the agent lacks it (Claude Code 2.1.322 sends no todo tool). It also gives
the agent's permission keys where they group tools (OpenCode's `edit` key
covers its `write` tool), MCP tool spellings where recorded (Claude Code
`mcp__<server>` and `mcp__<server>__<tool>`), the reverse mapping from a
native name to the neutral tool, and what a single read-only switch removes.
Names come from model requests and hook payloads recorded on installed
agents (the SAC-M4 measurements, `crates/ah-agents/tests/fixtures/agent-hooks/`
and `agent-requests/<agent>/<version>/tools.json`); a name nobody recorded is
never guessed.

### Never wider

A subagent's delivered tool set is **never wider** than the one requested:
`tools` (absent: the main agent's tools), less `disallowed-tools`, less
`edit`, `write` and `shell` under `read-only`. Where the agent's form cannot
express the request exactly, the nearest restriction that stays within it is
delivered and reported `partial`, naming each tool lost; when every
restriction the form offers would leave the subagent a tool it did not ask
for, the subagent is `unsupported`, naming those tools. By the form's kind
(recorded in the facet):

- **Allow and deny lists** (Claude Code, Qwen Code): an allow list when
  `tools` is given, else a deny list. A requested tool with no native name is
  lost; a tool to remove that has no native name makes the subagent
  `unsupported`.
- **Allow list** (Gemini CLI, Copilot CLI, Antigravity): the requested tools'
  native names; a tool with no native name, and every MCP tool when the
  request keeps the main agent's MCP tools, is lost.
- **Permission allow list** (OpenCode): every tool denied (`"*": deny`) and
  the requested tools' permission keys allowed. A key shared with a tool the
  request leaves out is not allowed, so `edit` without `write` loses `edit`.
- **A read-only switch** (Cursor's `readonly`): it removes `edit`, `write`,
  `shell` and every MCP tool together, and leaves `read`, `search`, the web
  tools, `todo`, `skill` and `subagent`. It is turned on only when the request
  leaves out nothing beyond what it removes: a `read-only` subagent becomes
  `readonly`, `partial` (its MCP tools are lost), while a subagent asking only
  for `read` and `search` is `unsupported` on Cursor, because `readonly` would
  leave it the web, todo, skill and subagent tools.
- **None** (Codex): only a subagent with the main agent's whole tool set is
  delivered; any restriction makes it `unsupported`.

The optional fields (`model`, `effort`, `max-turns`, `skills`,
`mcp-servers`) follow the facet's record of each in the agent version: a
`supported` field is written; a `partial` one is written and its loss
reported (OpenCode's `steps` is a soft turn limit); any other is left out of
the definition and reported as a `partial` loss. None of them widens the tool
set, and none is written in a spelling the agent ignores or refuses: Gemini
CLI's schema refuses a key it does not list, and its `mcp_servers` takes
inline server definitions, not names; Claude Code's `mcpServers` naming a
configured server neither grants nor removes its tools. A server's tools
reach a subagent through `tools` (`mcp:<server>`).

`model` names a tier or a model: `inherit` (or absent) writes no model, a
tier resolves through `agent-config.model-tiers.<tier>.<agent>` (the
agent's [configuration name](Agent-Specific.md#agent-names) or an alias) and otherwise through ah-lib's world data,
limited to the models the agent version can select
([Session-Settings.md](Session-Settings.md#model-and-reasoning-effort)),
and a tier with no model for the agent is a `partial` loss (the subagent runs
on the session's model). Commands resolve their `model` through the same
resolver. Every configured `model-tiers` value gets a report line:
`delivered` naming the subagents and commands that used it, or `ignored` when
none of the launch uses the tier or it is for another agent; a world-data
tier model gets one only when an item used it.

## Native forms

This table is the design and a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of
the Agent Capability Model, which holds the per-version record. Measured on
2026-12-05 on nixos-ci-bare-003 (each agent with a session-private home and
its model endpoint pointed at a local capture server; the plan's SAC-M4
Implementation Details; `max-turns`, `skills` and `mcp-servers` on
2026-12-06), except where the Facet column says otherwise.

| Agent                           | Native form                                                                                                                                                                              | Facet                                                                                                                                                                                                                                                                                                                                                               |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code                     | `--agents '<json>'` (rule 1, one argument for every subagent), fields `description`, `prompt`, `tools`, `disallowedTools`, `model`, `effort`, `maxTurns`, `skills`; allow and deny lists | supported from 2.1.322: the subagent is sent exactly the listed tools, without the denied ones, on its `model` (aliases `sonnet`/`opus`/`haiku`/`fable`) and `effort`; `maxTurns` stops it at the limit; `skills` puts each skill's text in its first message; `mcpServers` naming a configured server has no effect, so `mcp-servers` is unsupported (use `tools`) |
| Codex CLI                       | `$CODEX_HOME/agents/<name>.toml` in the session's home: `name`, `description`, `developer_instructions`, `model`, `model_reasoning_effort` (`max` → `xhigh`); no tool list               | partial from 0.167.1: listed as a `spawn_agent` role with its model and effort, but `codex exec` offers `spawn_agent` only with `multi_agent_v2`, which the launch does not enable; a restricted subagent is `unsupported` (never wider); `max-turns`, `skills`, `mcp-servers` unverified for that reason                                                           |
| Gemini CLI                      | `agents/<name>.md` in the session's `~/.gemini/`: `name`, `description`, `tools`, `model`, `max_turns`; allow list (the schema refuses any other key)                                    | supported from 0.68.0: listed in `<available_subagents>`, invoked with only the listed tools on its `model`; `max_turns` ends it at the limit; no skills field; `mcp_servers` takes inline definitions, not names, so `mcp-servers` is unsupported                                                                                                                  |
| Qwen Code                       | `agents/<name>.md` in the session's `~/.qwen/`: `name`, `description`, `tools`, `disallowedTools`, `model`; allow and deny lists                                                         | unverified: not installed on the measuring host                                                                                                                                                                                                                                                                                                                     |
| Copilot CLI                     | `$COPILOT_HOME/agents/<name>.agent.md`: `name`, `description`, `tools`, `model`, `reasoningEffort`, `mcp-servers`; allow list                                                            | supported from 1.0.105 (measured in SAC-M8): offered to the model, which delegates to it through `task` (`agent_type: <name>`), and run with exactly the listed tools; `model`, `reasoningEffort` and `mcp-servers` unverified (documented, not measured); no `max-turns` or `skills` field is documented                                                           |
| Cursor CLI                      | `.cursor/agents/<name>.md` (delivery rule 3; the CLI reads only the project directory): `name`, `description`, `model`, `readonly`                                                       | supported from 2026.11.10-731fb78, from the installed build's source (`computeAgentsDirs`; `readonly` refuses shell, write, delete and MCP calls), not from a captured request; tools only through `readonly` (the parser also reads a comma-separated `tools`, whose effect is not measured); `model` unverified; no `max-turns`, `skills` or `mcp-servers` field  |
| OpenCode                        | `agents/<name>.md` in the session's `$XDG_CONFIG_HOME/opencode/`: `description`, `mode: subagent`, `model`, `steps`, `permission: {"*": deny, <key>: allow}`                             | supported from 1.19.5: listed by `task`, invoked with only the allowed tools on its `model`; `steps` is partial (a soft limit: tool calls past it still run); no skills or MCP server field                                                                                                                                                                         |
| Grok Build                      | `--agents '<json>'`                                                                                                                                                                      | unsupported from 1.0.77: the definition is accepted but never offered to the model, whose `spawn_subagent` tool takes no agent type                                                                                                                                                                                                                                 |
| Antigravity CLI                 | `config/agents/<name>.md` in the session's `~/.gemini/`: `name`, `description`, `tools`, `model` (`flash`/`pro`/`inherit`), `skills`, `mcpServers`; allow list                           | unverified: not measured (it needs an HTTPS test backend)                                                                                                                                                                                                                                                                                                           |
| Muse                            | `--agents '<json>'`                                                                                                                                                                      | unverified: the format is undocumented                                                                                                                                                                                                                                                                                                                              |
| Amp, Goose, ZCode, MiniMax Code | none                                                                                                                                                                                     | unsupported (Amp: plugin code only; Goose: recipes; ZCode: none documented; MiniMax: undocumented)                                                                                                                                                                                                                                                                  |

The GUI launchers are `unverified` (SAC-M9 measured only their commands and
rules) and report a subagent with the facet's reason. A command's `subagent` field
([Commands.md](Commands.md#template-language)) runs the command in the named
subagent in Claude Code (`context: fork` with `agent`) and OpenCode (`agent`
with `subtask: true`), and is a `partial` loss elsewhere.
