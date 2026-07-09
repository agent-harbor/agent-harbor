---
title: Claude Code — Tool Definitions and Session Format
status: Draft
last_updated: 2026-07-09
---

# Claude Code

## Session File Format

- **Format**: JSONL (one JSON object per line)
- **Location**: `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
- **Path encoding**: Forward slashes replaced with dashes (e.g., `/home/user/project` becomes `-home-user-project`)

### Entry Structure

Every JSONL entry has these common fields:

| Field             | Type    | Required | Description                                         |
| ----------------- | ------- | -------- | --------------------------------------------------- |
| `uuid`            | string  | yes      | Unique ID for this entry                            |
| `parentUuid`      | string  | yes      | UUID of the parent entry (linked list threading)    |
| `type`            | string  | yes      | `"user"` or `"assistant"`                           |
| `message`         | object  | yes      | The message content (Anthropic Messages API format) |
| `timestamp`       | string  | yes      | ISO 8601 timestamp                                  |
| `sessionId`       | string  | yes      | Session identifier                                  |
| `version`         | string  | yes      | Format version (e.g., `"1"`)                        |
| `cwd`             | string  | yes      | Working directory at time of entry                  |
| `isSidechain`     | boolean | no       | Whether this entry is on a sidechain branch         |
| `userType`        | string  | no       | `"external"`, `"internal"`, or absent               |
| `gitBranch`       | string  | no       | Active git branch                                   |
| `request_id`      | string  | no       | Anthropic API request ID                            |
| `tool_use_result` | object  | no       | Present on tool result entries                      |

### Entry Types

1. **User message** (`type: "user"`): Contains `message.content` array with `text` or `tool_result` blocks.
2. **Assistant message** (`type: "assistant"`): Contains `message.content` array with `text` and/or `tool_use` blocks.
3. **Tool result**: A user-type entry whose `message.content` contains a `tool_result` block referencing a prior `tool_use` by `tool_use_id`.

## Tools

### Read

- **Name**: `Read`
- **Arguments**: `{ file_path: string, offset?: number, limit?: number }`
- **Result**: `{ filePath: string, content: string, numLines: number }`

### Write

- **Name**: `Write`
- **Arguments**: `{ file_path: string, content: string }`
- **Result**: `{ filePath: string, numLines: number }`

### Edit

- **Name**: `Edit`
- **Arguments**: `{ file_path: string, old_string: string, new_string: string, replace_all?: boolean }`
- **Result**: `{ filePath: string, numLines: number }`

### Bash

- **Name**: `Bash`
- **Arguments**: `{ command: string, description?: string, timeout?: number, run_in_background?: boolean }`
- **Result**: `{ stdout: string, stderr: string, exitCode: number }` (as text content)

### Glob

- **Name**: `Glob`
- **Arguments**: `{ pattern: string, path?: string }`
- **Result**: List of matching file paths (as text content)

### Grep

- **Name**: `Grep`
- **Arguments**: `{ pattern: string, path?: string, glob?: string, output_mode?: string, ... }`
- **Result**: Matching lines or file paths (as text content)

### Task (Sub-Agent)

- **Name**: `Task`
- **Arguments**: `{ description: string, prompt: string }`
- **Result**: Sub-agent output text

## Hooks

Claude Code supports 4 hook points configured in `settings.json`:

| Hook           | Trigger                                                    |
| -------------- | ---------------------------------------------------------- |
| `PreToolUse`   | Before a tool executes; can block with `decision: "block"` |
| `PostToolUse`  | After a tool executes                                      |
| `SessionStart` | When a session begins                                      |
| `SessionEnd`   | When a session ends                                        |

Hooks are shell commands that receive JSON on stdin and return JSON on stdout. The `matcher` field filters by tool name (supports regex).

## Sub-Agent Dispatch

Claude Code uses the `Task` tool to spawn sub-agents. The sub-agent runs within the same process with its own context window. The LLM drives sub-agent creation via `tool_use` responses in the assistant message. Sub-agent results appear as `tool_result` entries in the parent session.

## Session Conversion Notes

- **UUID threading**: `parentUuid` creates a linked list. Must be preserved or regenerated on conversion.
- **Thinking blocks**: NOT captured in session files. The `is_thinking` field is always false in the watcher; thinking content is stripped before serialization.
- **Request IDs**: Optional; not all entries have them. Safe to omit on conversion.
- **Sidechain entries**: Entries with `isSidechain: true` represent branched conversation paths. These can be filtered out for linear replay.
- **Tool result correlation**: Tool results reference their `tool_use` by `tool_use_id`. This ID must match exactly.

## Remote Sessions (SSH)

**Status: GREEN over ACP.**

Claude Code runs as an ACP server. It is a **self-exec agent** — a single process
tree issues many execs (its Node runtime, `git`, `ripgrep`, the persistent shell,
and finally the declared tool command). Agent Harbor therefore drives it with a
**per-command allowlist** plus a Claude-specific `PreToolUse` Bash hook: only the
declared tool command matches the allowlist, so the command-trace shim routes just
that command to the remote command-exec daemon while every earlier bootstrap exec
runs locally. (Because the marker that gates shim evaluation must survive across all
of those execs, it is not consumed per-exec — see
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md).) The marker
lands on the real remote filesystem
(`remote_agent_matrix_claude_real_agent_over_ssh`). See
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md).

## Known Limitations

**None.** Claude Code clears every ACP-path layer — session/auth, command routing &
per-command allowlist, remote execution, and recording. Because it is a self-exec
agent, correct routing depends on the marker surviving across its many bootstrap
execs (handled — the marker is not consumed per-exec); if that invariant ever
regressed, the symptom would be the declared tool command running locally instead
of routing.
