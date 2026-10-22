# Goose Session File Format Specification

## Overview

Goose stores session data in JSONL (JSON Lines) format files. Each session file contains a header line with metadata followed by alternating user/assistant message entries.

**Note:** This specification is based on observed behavior as of Goose v1.6.0. The internal format is not officially documented and may change between versions.

> [!IMPORTANT]
> The header and tool-block examples further down ("Header Line", "Tool
> Request", "Tool Response", "Complete Example") are the shape Agent Harbor's
> own early fixtures wrote, not what Goose writes. Goose's real records are in
> [Legacy JSONL sessions](#legacy-jsonl-sessions) below, checked against the
> Goose source; the reader accepts both. Goose 1.10 and later keep sessions in
> `sessions.db` instead (see `crates/ah-agents/src/session_watchers/goose.rs`).

## Legacy JSONL sessions

Goose 1.0 to 1.9 wrote one `sessions/<YYYYMMDD_HHMMSS>.jsonl` per session
(`crates/goose/src/session/storage.rs`, e.g. tag
[`v1.7.0`](https://github.com/block/goose/blob/v1.7.0/crates/goose/src/session/storage.rs)).
FSA2m class M8 found one on a Mac whose header and tool request the reader
rejected.

**First line: `SessionMetadata`.** `working_dir`, `description`,
`schedule_id` (or null), `message_count`, and the token counters
`total_tokens`, `input_tokens`, `output_tokens`, `accumulated_total_tokens`,
`accumulated_input_tokens`, `accumulated_output_tokens` (integers or null),
plus `extension_data` in later 1.x. It has **no session id, model, provider or
creation time**: the session id is the file stem (`20250625_135230`). The
reader makes the header the session's `SessionHeader` with that id, the
`working_dir` as its working directory, and every field as its metadata.
Goose itself reads a first line that does not parse as metadata as a message,
and so does the reader when the line has `role` and `content`.

**Every other line: a `Message`** (`crates/goose/src/conversation/message.rs`):
`{"role": "user"|"assistant", "created": <epoch seconds>, "content": [...]}`
(an `id` in later 1.x). `content` holds `MessageContent` blocks, tagged by
`type`, serialized exactly as a `sessions.db` row's `content_json` holds them:

| `type`         | Fields                                                                                | Converts to                                                               |
| -------------- | ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- |
| `text`         | `text`                                                                                | user or agent message, by `role`                                          |
| `toolRequest`  | `id`, `toolCall`: `{"status":"success","value":{"name","arguments"}}`                 | tool use                                                                  |
| `toolRequest`  | `id`, `toolCall`: `{"status":"error","error":"..."}` (Goose could not parse the call) | tool use named `unknown`, `{"error": ...}` as its arguments               |
| `toolResponse` | `id`, `toolResult`: `{"status":"success","value":[<MCP Content>...]}` (1.x)           | tool result: text items' text; an image or audio item as `[image <mime>]` |
| `toolResponse` | `id`, `toolResult`: `{"status":"success","value":{"content":[...],"isError":bool}}`   | the same, failed when `isError`                                           |
| `toolResponse` | `id`, `toolResult`: `{"status":"error","error":"..."}`                                | failed tool result with the error                                         |
| `thinking`     | `thinking`, `signature`                                                               | thinking message                                                          |
| others         | `image`, `redactedThinking`, `toolConfirmationRequest`, `frontendToolRequest`, ...    | nothing (the audit reports a line of only these as `no-event`)            |

The `{"status", "value"|"error"}` envelope is Goose's `tool_result_serde`
(`crates/goose/src/conversation/tool_result_serde.rs`). A line yields one event
per block, in order (a text and a tool request in one assistant message are
an agent message and a tool use). A user message's `toolResponse` is a tool
result, not a prompt. An image's base64 `data` never reaches the event text
or the index; the raw record keeps it.

**Imported copies.** When Goose 1.10+ creates `sessions.db`, it imports every
legacy file into it under its stem as the session id and leaves the file in
place (`SessionStorage::import_legacy`,
[`session_manager.rs` at v1.10.0](https://github.com/block/goose/blob/v1.10.0/crates/goose/src/session/session_manager.rs)).
It imports only when it creates the store, one `messages` row per
message line, with the line's `role` and `created` as the row's `role` and
`created_timestamp` (`replace_conversation`; `load_session` in
[`legacy.rs`](https://github.com/block/goose/blob/v1.10.0/crates/goose/src/session/legacy.rs)
skips a line that does not parse). The store's copy is the one Goose 1.10+
resumes and appends to, so `ah session-file audit` (and an import) reads the
store's session and counts a legacy file as `duplicate-copy` when the
`sessions.db` beside it holds a session of the file's stem with a row of the
same role and creation time for every message of the file
(`GooseSessionWatcher::sqlite_store_holds_legacy_session`). A file holding a
message the store does not (a Goose 1.9 or older kept writing to it after the
import, or Goose's import skipped a line) stays a session of its own, so
nothing it holds is left unread.

## Session File Location and Naming

```
~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
```

- Stored in `~/.local/share/goose/sessions/` directory
- Filename is timestamp-based: `YYYYMMDD_HHMMSS.jsonl`
- Example: `20250625_135230.jsonl`

## File Structure

Each session file is JSONL format where:

- **Line 1**: Session metadata header
- **Lines 2+**: Conversation entries (alternating user/assistant messages with tool use)

### Header Line (Line 1)

The first line contains session-level metadata:

```json
{
  "working_dir": "/Users/user/projects/my-app",
  "description": "Session started at 2025-06-25 13:52:30",
  "message_count": 12,
  "total_tokens": 4523,
  "model": "claude-3-5-sonnet-20241022",
  "provider": "anthropic",
  "session_id": "abc123-def456",
  "created": 1719324750.123
}
```

**Fields:**

| Field           | Type    | Description                                  |
| --------------- | ------- | -------------------------------------------- |
| `working_dir`   | string  | Absolute path to working directory           |
| `description`   | string  | Human-readable session description           |
| `message_count` | integer | Total number of messages in session          |
| `total_tokens`  | integer | Total tokens used in session                 |
| `model`         | string  | LLM model identifier                         |
| `provider`      | string  | LLM provider (anthropic, openai, etc.)       |
| `session_id`    | string  | Unique session identifier                    |
| `created`       | float   | Unix timestamp (seconds) of session creation |

### Message Entries (Lines 2+)

Each subsequent line is a message entry:

```json
{
  "role": "user|assistant",
  "content": [...],
  "created": 1719324751.456
}
```

**Fields:**

| Field     | Type   | Description                        |
| --------- | ------ | ---------------------------------- |
| `role`    | string | Either `"user"` or `"assistant"`   |
| `content` | array  | Array of content parts             |
| `created` | float  | Unix timestamp of message creation |

### Content Parts

The `content` array contains typed content parts. Observed types:

#### Text Content

```json
{
  "type": "text",
  "text": "Hello, can you help me with this code?"
}
```

#### Tool Request (from assistant)

```json
{
  "type": "toolRequest",
  "id": "tool_call_abc123",
  "tool_name": "developer__shell",
  "arguments": {
    "command": "ls -la"
  }
}
```

#### Tool Response (following tool request)

```json
{
  "type": "toolResponse",
  "id": "tool_call_abc123",
  "tool_name": "developer__shell",
  "content": "total 42\ndrwxr-xr-x  5 user staff  160 Jun 25 13:52 .\ndrwxr-xr-x 10 user staff  320 Jun 25 13:50 ..\n-rw-r--r--  1 user staff  234 Jun 25 13:52 main.py"
}
```

### Common Tool Names

| Tool Name                | Description                     |
| ------------------------ | ------------------------------- |
| `developer__shell`       | Execute shell commands          |
| `developer__text_editor` | File read/write/edit operations |
| `developer__browser`     | Web browsing capabilities       |

## Complete Example

```json
{"working_dir":"/Users/user/projects/my-app","description":"Code review session","message_count":4,"total_tokens":1234,"model":"claude-3-5-sonnet","provider":"anthropic","session_id":"sess-123","created":1719324750.0}
{"role":"user","content":[{"type":"text","text":"List files in the current directory"}],"created":1719324751.0}
{"role":"assistant","content":[{"type":"text","text":"I'll list the files in the current directory for you."},{"type":"toolRequest","id":"tc_001","tool_name":"developer__shell","arguments":{"command":"ls -la"}}],"created":1719324752.0}
{"role":"assistant","content":[{"type":"toolResponse","id":"tc_001","tool_name":"developer__shell","content":"total 8\ndrwxr-xr-x 3 user staff 96 Jun 25 13:52 .\n-rw-r--r-- 1 user staff 42 Jun 25 13:52 main.py"}],"created":1719324753.0}
{"role":"assistant","content":[{"type":"text","text":"The directory contains:\n- `main.py` - A Python file (42 bytes)"}],"created":1719324754.0}
```

## Session Continuation

### Resume Commands

```bash
# Resume the most recent session
goose session --resume

# Resume a named session
goose session --name <session-name>

# List available sessions
goose session list

# Export session to Markdown
goose session export [session-id]
```

### Session Trimming for Forking

To fork a session at a specific point:

1. **Backup the original file**
2. **Truncate at the desired message boundary**
3. **Update the header's `message_count`**
4. **Resume with `--resume` or `--name`**

**Trimming Algorithm:**

```python
def trim_goose_session(file_path: Path, up_to_message: int) -> Path:
    """
    Trim a Goose session file to include only messages up to the specified index.

    Args:
        file_path: Path to the session JSONL file
        up_to_message: Number of message lines to keep (after header)

    Returns:
        Path to the trimmed file
    """
    with file_path.open('r') as f:
        lines = f.readlines()

    # Line 0 is header, lines 1+ are messages
    header = json.loads(lines[0])
    messages = lines[1:up_to_message + 1]

    # Update header with new message count
    header['message_count'] = len(messages)

    # Write trimmed file
    trimmed_path = file_path.with_suffix('.trimmed.jsonl')
    with trimmed_path.open('w') as f:
        f.write(json.dumps(header) + '\n')
        for msg in messages:
            f.write(msg)

    return trimmed_path
```

## Agent Harbor Integration

### Mapping Observed Events to Goose Session Format

```rust
impl AgentSessionWriter for GooseSessionWriter {
    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Result<SessionFileContent> {
        let mut lines = Vec::new();

        // Generate header
        let header = GooseHeader {
            working_dir: session_metadata.cwd.to_string_lossy().to_string(),
            description: format!("Session started at {}", session_metadata.started_at),
            message_count: 0, // Will be updated
            total_tokens: session_metadata.total_tokens.unwrap_or(0),
            model: session_metadata.model.clone(),
            provider: session_metadata.provider.clone(),
            session_id: session_metadata.session_id.clone(),
            created: session_metadata.started_at.timestamp() as f64,
        };
        lines.push(serde_json::to_string(&header)?);

        // Generate message entries
        let mut current_role: Option<&str> = None;
        let mut current_content: Vec<GooseContent> = Vec::new();
        let mut current_ts: f64 = header.created;

        for event in timeline.events.iter().take(up_to_event_index + 1) {
            match &event.kind {
                ObservedEventKind::AgentMessage { content, .. } => {
                    // Flush previous if switching roles
                    if current_role == Some("user") && !current_content.is_empty() {
                        lines.push(self.create_message("user", &current_content, current_ts)?);
                        current_content.clear();
                    }
                    current_role = Some("assistant");
                    current_content.push(GooseContent::Text {
                        r#type: "text".to_string(),
                        text: content.clone(),
                    });
                    current_ts = event.started_at.timestamp() as f64;
                }
                ObservedEventKind::ToolExecution { tool_name, args, result, .. } => {
                    // Tool request
                    let goose_tool_name = self.map_tool_name(tool_name);
                    let tool_id = format!("tc_{}", event.id);
                    current_content.push(GooseContent::ToolRequest {
                        r#type: "toolRequest".to_string(),
                        id: tool_id.clone(),
                        tool_name: goose_tool_name.clone(),
                        arguments: args.clone(),
                    });

                    // Flush the request
                    if !current_content.is_empty() {
                        lines.push(self.create_message("assistant", &current_content, current_ts)?);
                        current_content.clear();
                    }

                    // Tool response as separate message
                    let response_content = vec![GooseContent::ToolResponse {
                        r#type: "toolResponse".to_string(),
                        id: tool_id,
                        tool_name: goose_tool_name,
                        content: self.format_tool_result(result),
                    }];
                    lines.push(self.create_message("assistant", &response_content,
                        event.completed_at.map(|t| t.timestamp() as f64).unwrap_or(current_ts))?);
                }
                // Handle other event types...
            }
        }

        // Flush remaining content
        if !current_content.is_empty() {
            if let Some(role) = current_role {
                lines.push(self.create_message(role, &current_content, current_ts)?);
            }
        }

        // Update message count in header
        let mut header_obj: serde_json::Value = serde_json::from_str(&lines[0])?;
        header_obj["message_count"] = serde_json::Value::Number((lines.len() - 1).into());
        lines[0] = serde_json::to_string(&header_obj)?;

        Ok(SessionFileContent {
            bytes: lines.join("\n").into_bytes(),
            mime_type: "application/x-jsonlines",
            checksum: compute_checksum(&lines),
        })
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        PathBuf::from("~/.local/share/goose/sessions")
    }

    fn file_extension(&self) -> &'static str {
        "jsonl"
    }
}
```

### Tool Name Mapping

| Agent Harbor Tool     | Goose Tool                            |
| --------------------- | ------------------------------------- |
| `Bash` / `runCmd`     | `developer__shell`                    |
| `Read` / `readFile`   | `developer__text_editor` (read mode)  |
| `Write` / `writeFile` | `developer__text_editor` (write mode) |
| `Edit` / `editFile`   | `developer__text_editor` (edit mode)  |
| `WebFetch`            | `developer__browser`                  |

## Limitations and Considerations

### No Checkpoint Support

Goose does not support filesystem checkpoints. Session files only preserve conversation state. File system state must be managed externally (via Agent Harbor's FsSnapshot providers).

### No Per-Step Hooks

Goose does not provide hooks for executing commands after each tool invocation. Extension mechanisms exist but don't provide fine-grained step boundaries.

### Message Count Accuracy

The `message_count` header field should be updated when trimming sessions. Incorrect counts may cause issues with session loading.

### Tool Response Handling

Tool responses appear as separate message entries (with role `"assistant"`) rather than being embedded in the tool request message. This differs from other agents like Claude Code.

## Experimental Findings

Based on session file experiments (2025-09-10):

- **Storage location confirmed**: `~/.local/share/goose/sessions/`
- **Naming format confirmed**: `YYYYMMDD_HHMMSS.jsonl`
- **Header line structure confirmed**: Contains `working_dir`, `description`, `message_count`, `total_tokens`
- **Content structure confirmed**: Uses `toolRequest` and `toolResponse` types
- **Tool names confirmed**: `developer__shell`, `developer__text_editor`
- **Timestamps**: Unix epoch seconds in `created` field
- **Trim test successful**: Mid-session trim + resume worked correctly

## References

- [Goose Integration Notes](../../specs/3rd-Party-Agents/Goose.md)
- [Session Forking Implementation Details](../../specs/3rd-Party-Agents/Session-Forking-Implementation-Details.md)
- [Agent Time-Travel](../../specs/Agent-Time-Travel.md)
