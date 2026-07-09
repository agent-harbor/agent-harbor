---
title: Goose — Tool Definitions and Session Format
status: Draft
last_updated: 2026-07-09
---

# Goose

## Session File Format

- **Format**: JSONL (one JSON object per line)
- **Location**: `~/.local/share/goose/sessions/<session-id>.jsonl`
- **Header line**: The first line is a metadata header containing session-level info (`session_id`, `provider`, `model`, `created_at`)

### Entry Structure

Each subsequent JSONL line is a message entry:

| Field     | Type   | Required | Description                            |
| --------- | ------ | -------- | -------------------------------------- |
| `role`    | string | yes      | `"user"`, `"assistant"`, or `"system"` |
| `content` | array  | yes      | Array of content blocks                |
| `created` | number | yes      | Unix timestamp (seconds)               |

### Content Block Types

Goose uses typed content blocks within the `content` array:

- **`text`**: `{ type: "text", text: "..." }`
- **`toolRequest`**: `{ type: "toolRequest", id: "...", name: "...", input: {...} }`
- **`toolResponse`**: `{ type: "toolResponse", id: "...", toolRequestId: "...", output: [...] }`

Tool responses contain an `output` array of content blocks (usually `text` blocks with the result).

### Tool Request/Response Threading

Tool requests and responses are correlated by ID:

- `toolRequest` blocks appear in assistant messages and carry an `id` and tool `name`
- `toolResponse` blocks appear in user messages and reference the request via `toolRequestId`

## Tools

### developer\_\_shell

- **Name**: `developer__shell`
- **Arguments**: `{ command: string, cwd?: string }`
- **Result**: Text content with stdout/stderr output

### developer\_\_text_editor

- **Name**: `developer__text_editor`
- **Arguments**: `{ command: string, path: string, ... }`
- **Sub-commands** (via `command` field):
  - `view` — read file: `{ command: "view", path: "...", view_range?: [start, end] }`
  - `create` — create new file: `{ command: "create", path: "...", file_text: "..." }`
  - `str_replace` — edit file: `{ command: "str_replace", path: "...", old_str: "...", new_str: "..." }`
  - `insert` — insert at line: `{ command: "insert", path: "...", insert_line: number, new_str: "..." }`

### developer\_\_list_directory

- **Name**: `developer__list_directory`
- **Arguments**: `{ path: string }`
- **Result**: Directory listing as text

## Extensions

Goose supports extensions (plugins) that add additional tools. Extensions are configured in `~/.config/goose/profiles.yaml`. Built-in extensions include `developer` (the tools above) and others like `web_search`, `memory`, etc. Custom MCP servers can be added as extensions.

## ACP Support

Goose natively supports ACP. When running as an ACP server, it delegates tool execution to the ACP client. In ACP mode, the session JSONL may still be written locally but tool results come from the client.

## Session Conversion Notes

- **Header line**: The first JSONL line is metadata, not a message. Must be skipped or handled separately when parsing messages.
- **Content block format**: Uses `toolRequest`/`toolResponse` blocks, distinct from both Anthropic (`tool_use`/`tool_result`) and OpenAI (`tool_calls`/`role: "tool"`) formats.
- **Composite text editor**: `developer__text_editor` combines read, write, and edit operations via a `command` sub-field. Must be decomposed into separate Read/Write/Edit operations during conversion.
- **Unix timestamps**: Uses numeric Unix timestamps (`created` field), not ISO 8601 strings.
- **No thinking blocks**: Goose does not capture model reasoning in session files.
- **Tool name mapping**: `developer__shell` maps to `Bash`, `developer__text_editor` (view) to `Read`, (create) to `Write`, (str_replace) to `Edit`.
- **Extension tools**: Sessions may contain tool calls to extension-provided tools with arbitrary names. These need fallback handling during conversion.

## Remote Sessions (SSH)

**Status: GREEN over ACP.**

Goose runs as an ACP server; Agent Harbor executes its tool calls and forwards the
terminal command / filesystem write to the remote command-exec daemon over SSH. The
marker lands on the real remote filesystem
(`remote_agent_matrix_goose_real_agent_over_ssh`). See
[SSH-Remote-Sessions](../SSH-Remote-Sessions.md).

## Known Limitations

**None.** Goose clears every ACP-path layer — session/auth, command routing, remote
execution, and recording.
