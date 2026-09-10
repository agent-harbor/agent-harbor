---
title: Codex CLI — Tool Definitions and Session Format
status: Draft
last_updated: 2026-07-09
---

# Codex CLI

## Session File Format

- **Format**: JSONL (one JSON object per line), called "rollout" format
- **Location**: Written to `~/.codex/sessions/` or specified via `--output-dir`
- **File naming**: `<rollout-id>.jsonl`

### Entry Structure

Each JSONL line is a rollout entry with these fields:

| Field        | Type   | Required | Description                   |
| ------------ | ------ | -------- | ----------------------------- |
| `id`         | string | yes      | Unique entry ID               |
| `session_id` | string | yes      | Rollout/session identifier    |
| `type`       | string | yes      | Entry type (see below)        |
| `timestamp`  | string | yes      | ISO 8601 timestamp            |
| `content`    | object | yes      | Type-specific content payload |

### Entry Types

1. **`message`**: User or assistant text message. Content includes `role` (`"user"` or `"assistant"`) and `content` (text or array of content blocks).
2. **`local_shell_call`**: A shell command execution. Content includes `command` (array of strings), `exit_code`, `stdout`, `stderr`, `timeout`.
3. **`function_call`**: A tool/function invocation. Content includes `name`, `arguments` (JSON string), `output`.
4. **`thinking`**: Model reasoning. Content includes `thinking` text. Codex captures thinking blocks via `CodexContentBlock::Thinking`, unlike Claude Code.

### Content Blocks

Codex uses `CodexContentBlock` enum for assistant message content:

- `Text { text }` — plain text output
- `Thinking { thinking }` — reasoning/chain-of-thought (captured in session)
- `ToolUse { id, name, input }` — tool invocation
- `ToolResult { tool_use_id, content }` — tool output

## Tools

### Shell Execution

- **Entry type**: `local_shell_call`
- **Arguments**: `{ command: string[], timeout?: number }`
- **Result**: `{ exit_code: number, stdout: string, stderr: string }`

Shell commands run in a sandbox (seatbelt on macOS, landlock on Linux). The sandbox policy is controlled by `--approval-mode`:

- `suggest` — user must approve each command
- `auto-edit` — file edits auto-approved, other commands require approval
- `full-auto` — all commands auto-approved within sandbox

### Function Calls

- **Entry type**: `function_call`
- **Arguments**: `{ name: string, arguments: string }` (arguments is JSON-encoded)
- **Result**: `{ output: string }`

Function calls are the generic tool mechanism. The `name` field identifies the tool (e.g., file operations are done through shell commands, not dedicated tools).

## Hooks

Codex does not use stdin/stdout hooks like Claude Code. Instead, hooks are configured via CLI arguments:

- `--notify` — command to run on completion
- `--exec-before` / `--exec-after` — run commands before/after the session

There is no equivalent of Claude Code's `PreToolUse` blocking hooks.

## Session Conversion Notes

- **Thinking blocks**: Codex captures thinking blocks in session files (unlike Claude Code). These should be preserved or mapped to a dedicated thinking event type.
- **Shell-centric tooling**: Codex routes most operations through shell commands rather than dedicated tools. File reads/writes appear as `cat`, `sed`, etc. in `local_shell_call` entries.
- **Sandbox metadata**: The sandbox policy and approval mode are not stored per-entry. They must be inferred from session-level metadata.
- **No UUID threading**: Entries are ordered sequentially by timestamp. There is no parent-child linking like Claude Code's `parentUuid`.
- **Exit code semantics**: `local_shell_call` always includes `exit_code`. Non-zero exit codes do not necessarily indicate failure (e.g., `grep` returning 1 means no matches).

## Remote Sessions (SSH)

**Status: GREEN (native TUI, proxy-driven allowlist).**

Codex routes to the remote host via the M20 proxy-driven per-command allowlist. The
LLM-API MITM proxy extracts codex's declared shell command from the model response
(Responses `function_call`, including streaming `function_call_arguments.delta`
fragments) and inserts it into the server-owned allowlist before the response
reaches the agent; the `LD_PRELOAD` command-trace shim routes only that command to
the remote command-exec daemon, and codex's launch-internal execs run locally. The
real-remote-FS edit is produced deterministically (test
`remote_agent_matrix_codex_native_exec_lands_on_real_remote_fs`).

See [SSH-Remote-Sessions](../SSH-Remote-Sessions.md) and
[Proxy-Driven-Command-Routing](../Proxy-Driven-Command-Routing.md) for the
mechanisms.

## Known Limitations

### Fails at the recording/observability layer (empty command signature)

Codex clears every layer up to and including **remote command execution** — the
`function_call` shell command routes and its edit lands on the real remote
filesystem (proven by `remote_agent_matrix_codex_native_exec_lands_on_real_remote_fs`).
The one layer it does **not** satisfy is **recording/observability**: codex 0.12.0
surfaces only `assistant` events, so the verbatim tool command never reaches Agent
Harbor's translation layer and the recorded **command-action signature is empty**.

Downstream functionality affected:

- **Command-provenance assertions** — any consumer that reads the recorded
  `command_signature` (e.g. a matrix cell asserting it is non-empty) cannot be
  satisfied with codex. The _side effect_ on the remote filesystem is correct and
  deterministic; only the _recorded evidence of which command produced it_ is
  missing.

This is strictly an observability gap, **not** a command-routing failure — routing,
allowlist matching, and remote execution all work. **Resolution** would require
codex to surface its tool command in its event stream (an upstream change).
