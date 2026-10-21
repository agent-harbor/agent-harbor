# Codex Session File Format Specification

## Overview

Codex stores session data in two distinct file formats:

1. **Rollout Files** (`.jsonl`) - Core conversation persistence for resuming sessions
2. **Session Log Files** (`.jsonl`) - Detailed UI interaction logs

Both formats use JSON Lines (JSONL) format where each line is a valid JSON object.

## 1. Rollout Files (Core Session Persistence)

### Rollout File Location and Naming

```
~/.codex/sessions/YYYY/MM/DD/rollout-YYYY-MM-DDThh-mm-ss-<uuid>.jsonl
```

- Stored in date-organized subdirectories under `~/.codex/sessions/`
- Filename includes timestamp and conversation UUID
- Used for session resumption and conversation replay

### Rollout File Structure

Each line in a rollout file is a JSON object with this structure:

```json
{
  "timestamp": "2025-08-10T03:12:26.519Z",
  "type": "session_meta",
  "payload": { ... }
}
```

### Data Types

#### RolloutLine (Root Structure)

```rust
pub struct RolloutLine {
    pub timestamp: String,  // ISO 8601 timestamp with milliseconds
    #[serde(flatten)]
    pub item: RolloutItem,  // The actual data (flattened into root object)
}
```

#### RolloutItem (Content Types)

Rollout files contain these types of items:

##### 1. SessionMeta (Session Metadata)

**Purpose**: Stores session initialization information
**Frequency**: First line of every rollout file

```json
{
  "timestamp": "2025-08-10T03:12:26.519Z",
  "type": "session_meta",
  "payload": {
    "id": "8f7c4ac2-6141-42da-b4d5-7032a8e8df3b",
    "timestamp": "2025-08-10T03:12:26.519Z",
    "cwd": "/Users/user/projects/my-app",
    "originator": "codex-cli",
    "cli_version": "0.162.1",
    "source": "cli",
    "instructions": null,
    "git": {
      "commit_hash": "abc123...",
      "branch": "main",
      "repository_url": "https://github.com/user/repo.git"
    }
  }
}
```

**Fields** (directly under `payload`; Codex's `SessionMetaLine` flattens its
`SessionMeta` into the payload):

- `id`: UUID of the thread. `codex resume <id>` takes it, and the rollout's
  file name must end in it.
- `timestamp`: When the session was created
- `cwd`: Working directory path. An interactive `codex resume` from another
  directory asks which directory to use.
- `originator`: Component that created the session
- `cli_version`: Version of Codex CLI
- `source`: Where the thread was started (`cli`, `vscode`, `exec`, ...); the
  `codex resume` picker lists interactive sources by default
- `instructions`: Optional initial instructions
- `git`: Git repository information (optional)

Current Codex (0.162.1) records further fields here (for example
`session_id`, `model_provider`, `base_instructions`). A header that nests the
fields under `payload.meta` is not read: `codex` reports such a rollout as
empty (observed 2026-10-18 with `codex app-server`'s `thread/read`).

##### 2. ResponseItem (Conversation Content)

**Purpose**: Stores all conversation messages, tool calls, and responses
**Frequency**: Multiple times throughout session

```json
{
  "timestamp": "2025-08-10T03:12:27.123Z",
  "type": "response_item",
  "payload": {
    "type": "message",
    "role": "user",
    "content": [
      {
        "type": "input_text",
        "text": "Hello, can you help me with this code?"
      }
    ]
  }
}
```

The `response_item` lines are the history `codex` replays to the model on
resume. Lines of a type it does not know (for example a top-level
`"type": "message"`) are skipped without an error. Assistant text is
`output_text`; user and developer text is `input_text`. Next to the response
items, `codex` records `event_msg` lines (`user_message`, `agent_message`,
`agent_reasoning`, ...), from which it builds the turns it shows and the
preview it lists a thread by.

**ResponseItem Variants**:

###### Message

```json
{
  "type": "message",
  "role": "user|assistant|system",
  "content": [
    {
      "type": "text",
      "text": "..."
    }
  ]
}
```

###### LocalShellCall (Command Execution)

```json
{
  "type": "local_shell_call",
  "call_id": "call_abc123",
  "status": "in_progress|completed|failed",
  "action": {
    "command": "ls -la",
    "cwd": "/path/to/dir",
    "env": { "KEY": "value" }
  }
}
```

###### FunctionCall (Tool Usage)

```json
{
  "type": "function_call",
  "name": "read_file",
  "arguments": "{\"path\": \"file.txt\"}",
  "call_id": "call_xyz789"
}
```

###### Reasoning (AI Thought Process)

```json
{
  "type": "reasoning",
  "summary": [
    {
      "type": "reasoning_text",
      "text": "I need to analyze this code..."
    }
  ],
  "content": [...]
}
```

##### 3. EventMsg (Protocol Events)

**Purpose**: Records protocol-level events during conversation
**Frequency**: Throughout session as events occur

```json
{
  "timestamp": "2025-08-10T03:12:28.456Z",
  "type": "agent_message",
  "payload": {
    "message": "I'll help you analyze this code.",
    "id": "msg_123"
  }
}
```

**Common EventMsg Types**:

- `session_configured`: Session initialization
- `agent_message`: AI responses
- `user_message`: User inputs
- `exec_command_begin|end`: Command execution
- `task_started|complete`: Task lifecycle
- `token_count`: Usage statistics

##### 4. CompactedItem (Conversation Summarization)

**Purpose**: Summarized conversation content for context management
**Frequency**: When conversations are compacted to save tokens

```json
{
  "timestamp": "2025-08-10T03:15:30.789Z",
  "type": "compacted",
  "payload": {
    "message": "Previous discussion summarized: User asked about code analysis, assistant provided detailed review..."
  }
}
```

##### 5. TurnContextItem (Turn Metadata)

**Purpose**: Context information for each conversational turn
**Frequency**: At the start of each turn

```json
{
  "timestamp": "2025-08-10T03:12:26.520Z",
  "type": "turn_context",
  "payload": {
    "cwd": "/Users/user/projects/my-app",
    "approval_policy": "on_failure",
    "sandbox_policy": "workspace_write",
    "model": "gpt-5",
    "effort": "medium",
    "summary": "concise"
  }
}
```

### Legacy rollouts (before Codex 0.32)

The `RolloutLine` envelope above (`timestamp` + `type` + `payload`) was
introduced by [openai/codex#3380](https://github.com/openai/codex/pull/3380)
("Introduce rollout items", 2025-09-09), first released in `rust-v0.32.0`.
The Rust CLI wrote a different JSONL shape from its first rollout recorder
([openai/codex#845](https://github.com/openai/codex/pull/845), May 2025) up to
that change. Such files carry no `cli_version`, so the version they were
written by is not recorded. Agent Harbor reads them
(`crates/ah-agents/src/session_watchers/codex.rs`,
`parse_legacy_untyped_line` and `is_legacy_bare_response_item`).

**Location.** `~/.codex/sessions/rollout-<YYYY-MM-DDThh-mm-ss>-<uuid>.jsonl`
until [openai/codex#1596](https://github.com/openai/codex/pull/1596)
(2025-07-17) and `~/.codex/sessions/YYYY/MM/DD/rollout-…-<uuid>.jsonl` after
it. The file name was the same in both layouts.

**Line 1: the session header** (`SessionMeta`, later `SessionMetaWithGit`
in `codex-rs/core/src/rollout.rs`). It has no `type` key:

```json
{
  "id": "0b0e2f8e-1111-4111-8111-00000000c0de",
  "timestamp": "2025-07-01T10:00:00.000Z",
  "instructions": null,
  "git": {
    "commit_hash": "…",
    "branch": "main",
    "repository_url": "https://…"
  }
}
```

- `id` is the conversation UUID, the same one as at the end of the file name.
- `instructions` holds the session's instructions as Codex had them configured, or `null`.
- `git` came in with [openai/codex#1598](https://github.com/openai/codex/pull/1598)
  (2025-07-24). It is omitted when the cwd is not a repository, and each
  field inside it is optional.
- **The header has no working directory.** Builds that inject terminal
  context record it in the bare user `message` that Codex added at the start
  of the session (the second or third item): `<environment_context>` with
  `<cwd>`, `<approval_policy>`, `<sandbox_mode>`, `<network_access>` and
  `<shell>`. Agent Harbor drops that message, as it does in current rollouts
  (it is terminal metadata, not user input), and does not yet take the cwd
  from it. So a converted legacy session records no cwd, and the operator
  supplies one (R4: `--cwd`).
- `timestamp` is formatted with a literal `Z`. Since
  [openai/codex#922](https://github.com/openai/codex/pull/922) (2025-05-13),
  though, the value has been taken from the **local** clock
  (`OffsetDateTime::now_local`). It can be off by the host's UTC offset, and
  the file does not record that offset. Agent Harbor uses it as written, as
  the `SessionHeader` event's time.

**State snapshots.** The recorder appended
`{"record_type": "state", ...SessionStateSnapshot}` after each turn. In May
to July 2025 builds the snapshot was `previous_response_id`; after that it
was an empty struct, so the line is just `{"record_type":"state"}`. These
lines are Responses-API resume bookkeeping and hold no conversation. Codex's
own resume skipped them, and Agent Harbor projects them to no event: the
audit counts them as `no-event`, signature `record_type=state`.

**Every other line is a bare `ResponseItem`**
(`codex-rs/protocol/src/models.rs`, before 2025-08-22 in
`codex-rs/core/src/models.rs`). It is tagged by its own `type`, with no
envelope and no per-line timestamp. Only the items that
`is_persisted_response_item` accepted were written:

| `type`                                         | fields                                                                                                                                            | converted to                                                                                                                                                                                                                                                           |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `message`                                      | `role` (`user`/`assistant`), `content[]` of `input_text`/`output_text`/`input_image` (`text`, `image_url`), `id` (older builds only)              | `UserMessage` / `AgentMessage`, as for `response_item/message`                                                                                                                                                                                                         |
| `reasoning`                                    | `id`, `summary[]` of `summary_text`, `content` (`null`, or `reasoning_text`/`text`), `encrypted_content`                                          | thinking `AgentMessage` from `content` or `summary`. An item with only `encrypted_content` (opaque, server-encrypted) has no text and produces no event. Reasoning was persisted only from [openai/codex#1641](https://github.com/openai/codex/pull/1641) (2025-07-23) |
| `function_call`                                | `name`, `arguments` (a JSON string), `call_id`, `id`                                                                                              | `ToolUse`                                                                                                                                                                                                                                                              |
| `function_call_output`                         | `call_id`, `output`: always a **plain string**, because `FunctionCallOutputPayload` serialized only its `content`                                 | `ToolResult`, paired by `call_id`                                                                                                                                                                                                                                      |
| `local_shell_call`                             | `call_id`, `status` (`completed`/`in_progress`/`incomplete`), `action: {type: "exec", command: [argv], timeout_ms, working_directory, env, user}` | `Bash` `ToolUse`. The argv is shell-quoted into `command` and `working_directory` becomes `cwd`. Its result arrives as a `function_call_output`                                                                                                                        |
| `custom_tool_call` / `custom_tool_call_output` | `call_id`, `name`, `input`, `status` / `call_id`, `output` (string)                                                                               | freeform tools such as `apply_patch` ([openai/codex#2576](https://github.com/openai/codex/pull/2576), 2025-08-22). Projected like their `response_item` forms                                                                                                          |

`web_search_call` and `other` were not persisted. Agent Harbor still accepts a
bare `web_search_call`, so that such a file is not refused.

Before the Rust CLI, the TypeScript `codex-cli` (April–May 2025) saved
sessions as one JSON document, `rollout-<date>-<id>.json`, of the form
`{"session": {"id", "timestamp", "instructions"}, "items": [...]}`. Agent
Harbor does not read that format, and no audited host has such a file.

## 2. Session Log Files (UI Interaction Logs)

### Session Log File Location and Naming

```
~/.codex/logs/session-YYYYMMDDTHHMMSSZ.jsonl
```

- Optional detailed logging (enabled via `CODEX_TUI_RECORD_SESSION=1`)
- Captures all UI interactions and events
- Used for debugging and session analysis

### Session Log File Structure

Each line is a JSON object with this structure:

```json
{
  "ts": "2025-08-10T03:12:26.500Z",
  "dir": "to_tui|from_tui|meta",
  "kind": "event_type",
  "payload": { ... }
}
```

### Session Log Event Types

#### Meta Events

```json
// Session start
{
  "ts": "2025-08-10T03:12:26.500Z",
  "dir": "meta",
  "kind": "session_start",
  "cwd": "/Users/user/projects",
  "model": "gpt-5",
  "model_provider_id": "openai"
}

// Session end
{
  "ts": "2025-08-10T03:48:49.927Z",
  "dir": "meta",
  "kind": "session_end"
}
```

#### UI Events (to_tui)

```json
// Codex protocol events
{
  "ts": "2025-08-10T03:12:26.519Z",
  "dir": "to_tui",
  "kind": "codex_event",
  "payload": { "id": "0", "msg": { "type": "agent_message", ... } }
}

// History insertions
{
  "ts": "2025-08-10T03:12:26.520Z",
  "dir": "to_tui",
  "kind": "insert_history",
  "lines": 9
}

// App events
{
  "ts": "2025-08-10T03:12:26.500Z",
  "dir": "to_tui",
  "kind": "app_event",
  "variant": "RequestRedraw"
}

// Key events
{
  "ts": "2025-08-10T03:12:28.561Z",
  "dir": "to_tui",
  "kind": "key_event",
  "event": "KeyEvent { code: Char('h'), modifiers: KeyModifiers(0x0), kind: Press, state: KeyEventState(0x0) }"
}
```

#### User Actions (from_tui)

```json
// User operations
{
  "ts": "2025-08-10T03:12:30.123Z",
  "dir": "from_tui",
  "kind": "op",
  "payload": {
    "type": "send_message",
    "content": "Please analyze this file"
  }
}
```

## 3. Data Persistence Implementation

### RolloutRecorder

The `RolloutRecorder` manages conversation persistence:

```rust
pub struct RolloutRecorder {
    tx: Sender<RolloutCmd>,        // Async command channel
    rollout_path: PathBuf,         // File path
}
```

**Key Methods**:

- `new()`: Creates new recorder or resumes existing
- `record_items()`: Queues items for writing
- `flush()`: Ensures all writes are committed
- `shutdown()`: Cleans up resources

**Async Architecture**:

- Uses Tokio channels for non-blocking I/O
- Dedicated writer task handles file operations
- Bounded channel prevents memory issues

### SessionLogger

The `SessionLogger` handles UI event logging:

```rust
struct SessionLogger {
    file: OnceCell<Mutex<File>>,  // Thread-safe file access
}
```

**Key Features**:

- Optional logging (environment variable controlled)
- Thread-safe file operations
- Structured JSON logging
- Automatic timestamp generation

## 4. File Format Evolution

### Version Compatibility

- Files are forward-compatible within major versions
- New event types can be added without breaking old parsers
- Unknown event types are safely ignored

### Migration Strategy

- Old files remain readable
- New features add new event types
- Breaking changes require version bumps

## 5. Usage Examples

### Inspecting Rollout Files

```bash
# Pretty print with jq
jq -C . ~/.codex/sessions/2025/08/10/rollout-2025-08-10T03-12-26-8f7c4ac2.jsonl

# View with fx
fx ~/.codex/sessions/2025/08/10/rollout-2025-08-10T03-12-26-8f7c4ac2.jsonl
```

### Analyzing Session Logs

```bash
# Count events by type
jq -r '.kind' ~/.codex/logs/session-20250810T031226Z.jsonl | sort | uniq -c

# Find all user messages
jq 'select(.dir == "from_tui" and .kind == "op" and .payload.type == "send_message")' ~/.codex/logs/session-*.jsonl
```

### Programmatic Access

```rust
// Load conversation history
let history = RolloutRecorder::get_rollout_history(&path)?;

// List available conversations
let page = RolloutRecorder::list_conversations(&codex_home, 10, None)?;
```

## 6. Security Considerations

### File Permissions

- Session files created with restrictive permissions (0o600 on Unix)
- Contains potentially sensitive conversation data
- Should be encrypted for sensitive deployments

### Data Sanitization

- Command outputs may contain sensitive information
- File paths may reveal project structure
- Consider data classification for enterprise use

## 7. Performance Characteristics

### Storage Efficiency

- JSONL format is compact and streamable
- No redundant metadata per line
- Efficient for large conversation histories

### I/O Patterns

- Append-only writes for reliability
- Async I/O prevents UI blocking
- Buffered writes with explicit flushing

### Memory Usage

- Bounded async channels prevent memory leaks
- Lazy initialization of loggers
- Efficient serialization of complex objects
