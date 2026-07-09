---
title: OpenCode — Tool Definitions and Session Format
status: Draft
last_updated: 2026-07-09
---

# OpenCode

## Session File Format

OpenCode has two format versions with different storage strategies.

### Version 1.0.x (Single JSON File)

- **Format**: Single JSON file containing the entire session
- **Location**: `~/.local/share/opencode/sessions/<session-id>.json`
- **Structure**: Top-level object with `id`, `title`, `created_at`, `updated_at`, and `messages` array

### Version 1.1.x (Multi-File)

- **Format**: Separate files for session metadata and messages
- **Location**: `~/.local/share/opencode/sessions/<session-id>/`
  - `session.json` — session metadata
  - `messages.jsonl` — one message per line

### Message Structure

Messages follow the OpenAI chat completions format:

| Field          | Type   | Required | Description                                             |
| -------------- | ------ | -------- | ------------------------------------------------------- |
| `id`           | string | yes      | Message ID                                              |
| `role`         | string | yes      | `"user"`, `"assistant"`, or `"tool"`                    |
| `content`      | string | yes      | Text content                                            |
| `tool_calls`   | array  | no       | Present on assistant messages that invoke tools         |
| `tool_call_id` | string | no       | Present on tool-role messages, references the tool call |
| `created_at`   | string | yes      | ISO 8601 timestamp                                      |

### Tool Call Structure (OpenAI format)

Tool calls in assistant messages use the OpenAI `tool_calls` array format:

```json
{
  "tool_calls": [
    {
      "id": "call_abc123",
      "type": "function",
      "function": {
        "name": "shell",
        "arguments": "{\"command\": \"ls -la\"}"
      }
    }
  ]
}
```

Tool results appear as separate messages with `role: "tool"` and a matching `tool_call_id`.

## Tools

### shell

- **Name**: `shell`
- **Arguments**: `{ command: string, timeout?: number }`
- **Result**: `{ stdout: string, stderr: string, exit_code: number }` (as text content)

### read_file

- **Name**: `read_file`
- **Arguments**: `{ path: string, offset?: number, limit?: number }`
- **Result**: File content as text

### write_file

- **Name**: `write_file`
- **Arguments**: `{ path: string, content: string }`
- **Result**: Confirmation message

### edit_file

- **Name**: `edit_file`
- **Arguments**: `{ path: string, old_text: string, new_text: string }`
- **Result**: Confirmation with diff summary

### glob

- **Name**: `glob`
- **Arguments**: `{ pattern: string, path?: string }`
- **Result**: List of matching file paths

### grep

- **Name**: `grep`
- **Arguments**: `{ pattern: string, path?: string, include?: string }`
- **Result**: Matching lines with file paths and line numbers

## ACP Support

OpenCode natively supports ACP (Agent Control Protocol). When running in ACP mode, it acts as an ACP server and delegates tool execution to the ACP client (Agent Harbor). In this mode, session files may not be written locally since tool execution happens on the client side.

## Session Conversion Notes

- **Format version detection**: Check for the presence of `messages` array (1.0.x) vs. `messages.jsonl` file (1.1.x) to determine format version.
- **OpenAI tool_calls format**: Tool invocations use the OpenAI `tool_calls` array on assistant messages, not Anthropic's `tool_use` content blocks. Conversion requires restructuring.
- **Tool result correlation**: Tool results are separate `role: "tool"` messages linked by `tool_call_id`. This maps to Claude Code's `tool_result` content blocks.
- **No thinking blocks**: OpenCode does not capture model reasoning in session files.
- **Sequential ordering**: Messages are ordered by `created_at` timestamp. No parent-child linking.
- **Tool name mapping**: `shell` maps to `Bash`, `read_file` to `Read`, `write_file` to `Write`, `edit_file` to `Edit`.

## Remote Sessions (SSH)

**Status: BLOCKED at the runtime-compatibility layer on the current test host — not
an Agent Harbor routing issue.**

OpenCode is ACP-capable, so its remote-session routing would follow the same ACP
tool-call path as the other ACP agents (Claude Code, Goose, Qwen). See
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md).

## Known Limitations

### Fails at the runtime-compatibility layer (host CPU baseline)

The integration stack begins with **runtime compatibility** — the agent binary must
run on the host at all — before any of **shim injection → provider MITM → command
routing → remote execution → ACP session** can be exercised. OpenCode fails at this
lowest layer: on the current test host the local `opencode` binary **SIGILLs**
because the host CPU lacks the instruction-set baseline (**AVX2**) the shipped build
requires. The agent never starts, so **no higher layer is reachable** — this is not
a command-routing defect; the routing machinery is simply never engaged.

**Resolution:** run on a host whose CPU provides the required features (or use an
`opencode` build compiled for this CPU baseline). There is no Agent-Harbor-side fix.
