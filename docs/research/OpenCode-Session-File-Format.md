# OpenCode Session File Format Specification

## Overview

OpenCode stores session data for conversation resumption. The format is less documented than Claude Code or Codex, but session export produces JSON output that can be used for analysis and manipulation.

**Note:** This specification is based on observed behavior and help documentation as of OpenCode v0.6.3. The internal format is not officially documented and may change between versions.

## Session Storage Location

OpenCode uses platform-specific configuration directories:

| Platform | Location                                            |
| -------- | --------------------------------------------------- |
| Linux    | `~/.config/opencode/` or `~/.local/share/opencode/` |
| macOS    | `~/Library/Application Support/opencode/`           |
| Windows  | `%APPDATA%\opencode\` or `%LOCALAPPDATA%\opencode\` |

## Log Files

OpenCode stores per-run log files under the data directory:

```
~/.local/share/opencode/log/YYYY-MM-DDTHHMMSS.log
```

- Log files are named with ISO 8601 timestamps
- Example: `2025-09-09T233616.log`
- Contains debugging information and execution traces

## Session Export Format

Sessions can be exported via the `opencode export` command:

```bash
# Export all sessions
opencode export

# Export specific session by ID
opencode export <sessionID>
```

The exported format is JSON with the following structure (based on documentation and source analysis):

```json
{
  "session_id": "abc123-def456-ghi789",
  "created_at": "2025-09-09T23:36:16.000Z",
  "updated_at": "2025-09-10T00:15:32.000Z",
  "model": "openai/gpt-4",
  "messages": [
    {
      "role": "user",
      "content": "Create a file 'experiment.tmp' with one line",
      "timestamp": "2025-09-09T23:36:20.000Z"
    },
    {
      "role": "assistant",
      "content": "I'll create the file for you.",
      "timestamp": "2025-09-09T23:36:22.000Z",
      "tool_calls": [
        {
          "id": "call_abc123",
          "type": "function",
          "function": {
            "name": "write_file",
            "arguments": "{\"path\": \"experiment.tmp\", \"content\": \"Hello World\"}"
          }
        }
      ]
    },
    {
      "role": "tool",
      "tool_call_id": "call_abc123",
      "content": "File created successfully"
    }
  ],
  "metadata": {
    "cwd": "/home/user/projects",
    "agent": "default",
    "provider": "openai"
  }
}
```

## Session Continuation Commands

```bash
# Continue the last session
opencode --continue

# Resume a specific session by ID
opencode --session <session-id>

# List available sessions
opencode sessions list

# Export session data
opencode export [sessionID]
```

## ACP Mode Session Handling

When running in ACP mode (`opencode acp`), session data flows through the ACP protocol:

### Session Events

OpenCode implements the ACP protocol with the following session-related events:

| ACP Method       | Description                                                    |
| ---------------- | -------------------------------------------------------------- |
| `session/new`    | Creates a new session, returns session_id and available models |
| `session/load`   | Loads an existing session with history replay                  |
| `session/prompt` | Sends user message, receives streaming response                |
| `session/cancel` | Aborts current operation                                       |

### SessionUpdate Events

During ACP sessions, OpenCode streams updates via `sessionUpdate` notifications:

- `agent_message_chunk` - Assistant response text chunks
- `agent_thought_chunk` - Thinking/reasoning blocks
- `tool_call` - Tool invocation with status (Pending → InProgress → Completed/Failed)
- `tool_call_update` - Tool execution progress and results
- `plan` - Todo list / plan entries

## Session File Format (Internal)

Based on source code analysis (`vendor/opencode/packages/opencode/src/`), sessions are persisted internally with this structure:

```typescript
interface Session {
  id: string;
  createdAt: Date;
  updatedAt: Date;
  model: string;
  messages: Message[];
  metadata: SessionMetadata;
}

interface Message {
  role: 'user' | 'assistant' | 'system' | 'tool';
  content: string | ContentBlock[];
  timestamp: Date;
  tool_calls?: ToolCall[];
  tool_call_id?: string;
}

interface ToolCall {
  id: string;
  type: 'function';
  function: {
    name: string;
    arguments: string; // JSON string
  };
}

interface SessionMetadata {
  cwd: string;
  agent: string;
  provider: string;
  model?: string;
}
```

### Tool parts

The interface above predates OpenCode's current storage. OpenCode 1.1.x
writes one JSON file per message part (`storage/part/<messageID>/prt_*.json`),
and current OpenCode keeps the same part JSON in the `data` column of the
`part` table of `opencode.db`. A tool call is one part of `type: "tool"`
that OpenCode rewrites in place as the call runs
([`message-v2.ts`](https://github.com/sst/opencode/blob/dev/packages/opencode/src/session/message-v2.ts)):

```json
{
  "type": "tool",
  "tool": "bash",
  "callID": "call_…",
  "state": {
    "status": "completed",
    "input": { "command": "ls" },
    "output": "…",
    "title": "",
    "metadata": {},
    "time": { "start": 0, "end": 0 }
  }
}
```

`state.status` moves from `pending` to `running` and then to `completed` or
`error`. Every state keeps `input`; only `completed` has `output`, and
`error` holds the failure message in `error` instead.

Agent Harbor's reader (`session_watchers/opencode.rs`), for both layouts,
emits the call (`ToolUse`) when the part runs and the result (`ToolResult`)
when it completes or fails, once each, and both when it first sees the part
already finished, which a one-shot read always does. Both carry the
part's `callID` as their tool ID, so the conversion pairs them. Until FSA2
round C the reader named the result `<tool>:<callID>`, so no result paired
with its call and every tool output was lost from a conversion; the import
audit reported them as `orphan-tool-result` (80 on one host), and a round
trip through Agent Harbor's own OpenCode writer reproduced it. The 1.1.x
watcher also remembered a part as seen once its call was emitted, so a live
watcher never delivered the result of a call it had seen running.

## Agent Harbor Integration

### Mapping Observed Events to OpenCode Session Format

```rust
impl AgentSessionWriter for OpenCodeSessionWriter {
    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Result<SessionFileContent> {
        let mut messages = Vec::new();

        for event in timeline.events.iter().take(up_to_event_index + 1) {
            match &event.kind {
                ObservedEventKind::AgentMessage { content, is_thinking } => {
                    if !*is_thinking {
                        messages.push(OpenCodeMessage {
                            role: "assistant".to_string(),
                            content: content.clone(),
                            timestamp: event.started_at,
                            tool_calls: None,
                            tool_call_id: None,
                        });
                    }
                }
                ObservedEventKind::ToolExecution { tool_name, args, result, .. } => {
                    // Assistant message with tool call
                    let tool_call = OpenCodeToolCall {
                        id: format!("call_{}", event.id),
                        r#type: "function".to_string(),
                        function: OpenCodeFunction {
                            name: tool_name.clone(),
                            arguments: serde_json::to_string(args)?,
                        },
                    };

                    messages.push(OpenCodeMessage {
                        role: "assistant".to_string(),
                        content: String::new(),
                        timestamp: event.started_at,
                        tool_calls: Some(vec![tool_call.clone()]),
                        tool_call_id: None,
                    });

                    // Tool result message
                    messages.push(OpenCodeMessage {
                        role: "tool".to_string(),
                        content: self.format_tool_result(result),
                        timestamp: event.completed_at.unwrap_or(event.started_at),
                        tool_calls: None,
                        tool_call_id: Some(tool_call.id),
                    });
                }
                // Handle other event types...
            }
        }

        let session = OpenCodeSession {
            session_id: session_metadata.session_id.clone(),
            created_at: session_metadata.started_at,
            updated_at: timeline.events.last()
                .map(|e| e.completed_at.unwrap_or(e.started_at))
                .unwrap_or(session_metadata.started_at),
            model: session_metadata.model.clone(),
            messages,
            metadata: OpenCodeMetadata {
                cwd: session_metadata.cwd.to_string_lossy().to_string(),
                agent: "default".to_string(),
                provider: session_metadata.provider.clone(),
            },
        };

        Ok(SessionFileContent {
            bytes: serde_json::to_vec_pretty(&session)?,
            mime_type: "application/json",
            checksum: compute_checksum(&session),
        })
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // OpenCode doesn't have standardized session storage
        // Export and import through CLI commands
        PathBuf::from("~/.local/share/opencode/sessions")
    }

    fn file_extension(&self) -> &'static str {
        "json"
    }
}
```

### Tool Name Mapping

| Agent Harbor Tool     | OpenCode Tool        |
| --------------------- | -------------------- |
| `Bash` / `runCmd`     | `shell` or `execute` |
| `Read` / `readFile`   | `read_file`          |
| `Write` / `writeFile` | `write_file`         |
| `Edit` / `editFile`   | `edit_file`          |
| `Grep`                | `search`             |
| `Glob`                | `find`               |

## Session Trimming for Forking

To fork an OpenCode session at a specific point:

1. **Export the session** using `opencode export <session-id>`
2. **Trim the messages array** to the desired point
3. **Update timestamps** in the session metadata
4. **Import or use the modified session** (method depends on OpenCode version)

**Trimming Algorithm:**

```python
import json
from datetime import datetime

def trim_opencode_session(session_path: str, up_to_message: int) -> dict:
    """
    Trim an OpenCode session JSON to include only messages up to the specified index.

    Args:
        session_path: Path to the exported session JSON file
        up_to_message: Number of messages to keep

    Returns:
        Trimmed session dictionary
    """
    with open(session_path, 'r') as f:
        session = json.load(f)

    # Trim messages
    session['messages'] = session['messages'][:up_to_message]

    # Update timestamp
    if session['messages']:
        last_msg = session['messages'][-1]
        session['updated_at'] = last_msg.get('timestamp', session['updated_at'])

    return session
```

## Limitations and Considerations

### Limited Session Format Documentation

OpenCode's internal session format is not officially documented. The export format may differ from the internal storage format.

### No Native Checkpoint Support

OpenCode does not support filesystem checkpoints. Session files only preserve conversation state.

### Session Continuation Behavior

- `--continue` resumes the last session
- `--session <id>` resumes a specific session
- Session data appears to be stored in the application's data directory

### ACP Mode Differences

When running in ACP mode, session handling is done through the ACP protocol rather than internal storage. This provides:

- Streaming event updates
- Standard session lifecycle (new/load/prompt/cancel)
- Compatibility with Agent Harbor's event capture

## Experimental Findings

Based on session file experiments (2025-09-10):

- **Storage not yet observed**: Fresh installation showed no sessions in expected locations
- **Log files confirmed**: `~/.local/share/opencode/log/` with timestamped log files
- **Export command**: `opencode export` reports "No sessions found" on fresh installations
- **Session creation**: Requires running actual sessions first to populate storage

### Recommended Procedure for Session File Discovery

1. Start OpenCode with a prompt:

   ```bash
   opencode --prompt "Create a file 'experiment.tmp' with one line, then print it."
   ```

2. Interact with a follow-up:

   ```
   "Append a second line and show the file again."
   ```

3. After activity, export the session:

   ```bash
   opencode export
   # or
   opencode export <sessionID>
   ```

4. Analyze the exported JSON structure

5. Attempt trimming and resume to validate fork behavior

## References

- [OpenCode Integration Notes](../../specs/3rd-Party-Agents/OpenCode.md)
- [Session Forking Implementation Details](../../specs/3rd-Party-Agents/Session-Forking-Implementation-Details.md)
- [Agent Time-Travel](../../specs/Agent-Time-Travel.md)
- OpenCode Source: `vendor/opencode/packages/opencode/src/`
