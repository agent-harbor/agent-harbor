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

### Injected user messages

Codex sends the model some context of its own as `user`-role messages, and
persists them like any other `message` item, in both the current
`response_item` form and the legacy bare form. Each is a text item wrapped in
fixed markers. Codex 0.118 lists them as `CONTEXTUAL_USER_FRAGMENTS`
(`codex-rs/core/src/contextual_user_message.rs`):

| fragment                                                   | markers                                                  | when, and what it records                                                                                                                                                                                                                                                                                                                                                                                                             |
| ---------------------------------------------------------- | -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| environment context                                        | `<environment_context>` … `</environment_context>`       | from [openai/codex#2243](https://github.com/openai/codex/pull/2243) (2025-08-14): cwd, shell, sandbox and approval policy, date; its forms are under Legacy rollouts                                                                                                                                                                                                                                                                  |
| user instructions (`AGENTS.md`, the `instructions` config) | `<user_instructions>` … `</user_instructions>`           | until 0.53                                                                                                                                                                                                                                                                                                                                                                                                                            |
| user instructions, later form                              | `# AGENTS.md instructions for <dir>` … `</INSTRUCTIONS>` | from [openai/codex#6010](https://github.com/openai/codex/pull/6010) (0.54; `codex-rs/instructions/src/fragment.rs`, `AGENTS_MD_FRAGMENT`). From 0.118 it is sent with the environment context as two items of one message                                                                                                                                                                                                             |
| user instructions, 0.160 form                              | `# AGENTS.md instructions` … `</INSTRUCTIONS>`           | seen with 0.160 on audited hosts: the same, without the directory                                                                                                                                                                                                                                                                                                                                                                     |
| skill                                                      | `<skill>` … `</skill>`                                   | a skill's name, path and `SKILL.md`, injected when the user names the skill (`SkillInstructions`)                                                                                                                                                                                                                                                                                                                                     |
| user shell command                                         | `<user_shell_command>` … `</user_shell_command>`         | a command the user ran from the composer (`!cmd`): `<command>` then `<result>` with `Exit code:`, `Duration:` and `Output:` lines (`codex-rs/core/src/user_shell_command.rs`)                                                                                                                                                                                                                                                         |
| turn aborted                                               | `<turn_aborted>` … `</turn_aborted>`                     | the marker Codex adds when the user interrupts a turn, with guidance for the model (`codex-rs/core/src/tasks/mod.rs`)                                                                                                                                                                                                                                                                                                                 |
| sub-agent notification                                     | `<subagent_notification>` … `</subagent_notification>`   | a sub-agent's final status, as JSON: `{"agent_path", "status"}` (`agent_id` from [openai/codex#12152](https://github.com/openai/codex/pull/12152), 0.105, until [openai/codex#15313](https://github.com/openai/codex/pull/15313), 0.117), `status` a serialized `AgentStatus`: a string (`shutdown`, `interrupted`, …) or `{"completed": <final message or null>}` / `{"errored": <message>}` (`codex-rs/core/src/session_prefix.rs`) |

Codex never shows any of these as user prompts. Codex 0.31's TUI skipped
messages of kind `EnvironmentContext` and `UserInstructions` when it replayed
a resumed session (`codex-rs/tui/src/chatwidget.rs`,
`on_user_message_event`). Later builds drop every user message that holds a
contextual fragment from the history they rebuild
(`codex-rs/core/src/event_mapping.rs`, `parse_user_message`), though the
model still receives them. Codex's memory pipeline also tells them apart: it
drops the `AGENTS.md` and skill payloads as "prompt scaffolding rather than
conversation content", and keeps the environment context and sub-agent
notifications as execution context
(`is_memory_excluded_contextual_user_fragment`).

A fragment counts only when it is the whole text item, as in Codex's
`ContextualUserFragmentDefinition::matches_text`: outer whitespace is
ignored, and the marker case is ASCII-insensitive. So a prompt that only
mentions a marker stays a prompt. Agent Harbor projects each fragment item
(`InjectedFragment` in `crates/ah-agents/src/session_watchers/codex.rs`) so
that none becomes a `UserMessage`, and nothing that records an event of the
session is dropped:

- **Environment context:** no event. Its cwd supplies the legacy header's
  (below); everything else it holds is in the `turn_context` record too,
  which also projects to no event.
- **User instructions and skills:** no event. They are input to the model,
  the same kind as the `developer`/`system` messages of current rollouts,
  which also project to no event. The AntiGravity reader treats its prompt
  scaffolding the same way. The prompt that named a skill is a message of
  its own and converts as usual.
- **User shell command:** a `ToolUse` (`Bash`, `args: {"command",
"initiator": "user"}`) and its `ToolResult` (the `<result>` body; an error
  when the exit code is not 0), with the tool id
  `user-shell-command-<line offset>-<item>`. The command is a tool execution
  the user started, so it is indexed with the other tool calls and outputs.
  One without `<command>` and `<result>` is carried as an `Unknown` event.
- **Sub-agent notification:** an `AgentMessage` (not thinking) from the
  sub-agent: `Sub-agent <agent> <status>.`, or, when the status carries text,
  `Sub-agent <agent> completed:` / `errored:` and the sub-agent's final
  message or error on the following lines (`shutdown` reads `shut down`,
  other `_` become spaces). The completed status holds the sub-agent's final
  report, the text the parent acts on, so it is indexed and searchable with
  the conversation. It is a message another agent wrote, as an
  `agent_message` response item is (see "Response items"), so it is not the
  user's prompt. A notification whose body is not that JSON, or whose status
  has a form not listed here, is carried as an `Unknown` event with its raw
  record. On m4 there are about 11,300: 11,160 `completed`, 84 `shutdown`
  and 72 `errored`, all with `agent_path`.
- **Turn aborted:** an `Unknown` event that keeps the record (`raw_json`), so
  the import carries it as a raw AHR record (Fleet-Session-Archive Goal 3).
  It has no better semantic event: an interruption is a turn boundary, which
  is how `task_complete` is carried too, and its text is fixed guidance for
  the model, not something either side said.

Codex itself drops the whole message when any item is a fragment. That is
safe for Codex only because it never puts what the user typed in the same
message: the injected context is a message of its own
(`build_initial_context`), and on audited hosts no message mixes the two.
Agent Harbor does not rely on every writer doing that: a text item that is
not a fragment still becomes the message's `UserMessage`, so typed text is
never lost.

`<hook_prompt>` messages, which Codex shows as hook prompts rather than user
prompts, are not handled: no audited rollout holds one, and their text is a
prompt that the user's own hook submitted, so it converts as a user message.

Before these rules, every fragment but the environment context converted as
an ordinary user prompt. On m4 that was about 11,000 sub-agent notifications
and 1,200 instruction messages. From then until FSA2m class M10 the
sub-agent notifications were carried as `Unknown`, so the reports they hold
were not indexed.

### Records that convert to no event

Agent Harbor's reader (`crates/ah-agents/src/session_watchers/codex.rs`)
converts every record that carries conversation. The records below carry
none, and project to no event on purpose. Each has a reason name
(`CodexNoEventReason`), which the import audit (`ah session-file audit`)
appends to the record's signature as `reason=<name>`. So a skip by design
is never mistaken for a lost record.

| Record                                                                                          | Reason                 | Why it converts to nothing                                                                                                                      |
| ----------------------------------------------------------------------------------------------- | ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `turn_context`, `compacted`, `world_state`, `token_usage_record`                                | `runtime-state`        | Model and runtime state, not a turn.                                                                                                            |
| `inter_agent_communication_metadata`                                                            | `inter-agent-metadata` | One boolean about the next record; see below.                                                                                                   |
| `event_msg/user_message` with text                                                              | `user-message-event`   | The UI copy of a prompt that converts from its `response_item`; see below.                                                                      |
| `event_msg/user_message` without text, a message without text                                   | `empty-content`        | An image- or audio-only prompt, or an empty message: no text to convert.                                                                        |
| any other `event_msg` (except `task_complete`, `thread_rolled_back` and `error`)                | `ui-event`             | UI events that mirror response items, and turn and thread bookkeeping; see "Event messages". The three exceptions are kept as `Unknown` events. |
| `response_item` user message whose only fragments are `<environment_context>` blocks            | `environment-context`  | Terminal metadata (cwd, shell, sandbox) that Codex injects, not user input.                                                                     |
| `response_item` user message of other injected context (instructions, a skill, or a mix)        | `injected-context`     | Input to the model, not user input; see "Injected user messages".                                                                               |
| `response_item` message of role `developer` or `system`                                         | `instructions`         | The model's instructions.                                                                                                                       |
| `response_item/additional_tools`                                                                | `instructions`         | Tool definitions added to the model's context.                                                                                                  |
| `response_item/configuration_update`, `compaction` (`compaction_summary`), `context_compaction` | `runtime-state`        | A reasoning-effort change, or the opaque summary a compaction replaces the history with.                                                        |
| `response_item/ghost_snapshot`                                                                  | `ghost-snapshot`       | The harness's undo checkpoint; see "Response items".                                                                                            |
| `response_item` message of another role                                                         | `other-role`           | No such role is known to be written.                                                                                                            |
| `reasoning` with only `encrypted_content`                                                       | `unreadable-reasoning` | Opaque, server-encrypted.                                                                                                                       |
| legacy `{"record_type": "state"}`                                                               | `state-snapshot`       | See "Legacy rollouts".                                                                                                                          |
| `session_meta` without an id, `response_item` without a payload                                 | `incomplete`           | Not enough to convert.                                                                                                                          |

**`inter_agent_communication_metadata`** (fleet: Codex 0.144.1 to 0.162.1).
The shape is
`{"timestamp", "ordinal"?, "type": "inter_agent_communication_metadata",
"payload": {"trigger_turn": bool}}`. `ordinal` is present from 0.156.
Codex's multi-agent mode writes it just before the record that carries a
message between two agents, in the same write
(`Session::record_inter_agent_communication`,
`codex-rs/core/src/session/mod.rs`, persisting
`RolloutItem::InterAgentCommunicationMetadata` and then the item;
`codex-rs/history/src/rollout_payload.rs` has the wire shape).
`trigger_turn` says whether that message started a turn for its recipient
(`NEW_TASK` rather than `MESSAGE`). The message itself is the next record, a
`response_item` with `payload.type=agent_message`: `author`, `recipient` and
`content[]`, which is an `input_text` header plus an `encrypted_content`
body in multi-agent v2 and plain `input_text` otherwise. The metadata
record holds no conversation and no AHR event represents a turn trigger, so
it is deliberately not converted. Codex's own readers skip it too (for
example `rollout_reconstruction.rs`). The `agent_message` item converts to
an assistant message (see "Response items").
Before FSA2 round B (2026-10-21) this record failed to parse. It was the fleet's
only record-level parse failure: about 640 sessions and 55,000 records on
six hosts.

**`event_msg/user_message`** (fleet: Codex 0.128.0 to 0.153.3). Every
release from 0.128.0 to 0.162.1 persists a prompt twice, in this order
(checked at the `rust-v0.128.0`, `0.137.0`, `0.144.1`, `0.153.3` and
`0.162.1` tags):

1. `Session::record_user_prompt_and_emit_turn_item` records the prompt as a
   `response_item` user message (`record_conversation_items`). This is the
   model history that Codex replays on resume.
2. It then emits the `UserMessage` turn item, which is persisted as its
   legacy `event_msg/user_message` (`UserMessageItem::as_legacy_event`).

Prompts injected by hooks (`hook_runtime.rs`) take the same path. The event's
fields are `message` (the prompt's text items, joined), `images`,
`local_images` and `text_elements`. 0.153.3 adds `local_audio`. Optional fields such as `client_id`,
`image_details` and `audio` are written only when set. The prompt converts
from the response item, so converting the event as well would record every
prompt twice. The event is the duplicate. The audit checks the pairing: it
appends `paired=yes` when a converted user prompt came after the previous
`user_message` event, and `paired=no` otherwise, which would be a lost
prompt. Fixtures, one per version shape: `crates/ah-agents/tests/fixtures/codex/user-prompt-0.137.jsonl`
(0.128.0–0.137.0), `user-prompt-0.144.jsonl` (0.142.3–0.144.1, which adds
`internal_chat_message_metadata_passthrough` to the response item) and
`user-prompt-0.153.jsonl` (0.153.3, which adds `id` to the response item and
`local_audio` to the event).

**`response_item` user messages without an event.** The reader returns no
event for a user message in these cases only: every text item that is not
blank is an injected fragment that projects to nothing (see "Injected user
messages"), which is `environment-context` when all of them are the
environment context and `injected-context` otherwise; or the message has no
text (`empty-content`). A prompt with text always converts. The FSA1 audit
found about 9,700 such sessions. Most were Codex `0.0.0` rollouts (a build
from source) of exactly three records: the header, one converted user
message and an unconverted one last. This is the shape of a session that
recorded its initial context but never received a prompt. The unconverted
record is the environment-context block, and the audit's `reason=` confirms
it. The converted one was most likely the injected instructions, which
converted as a prompt before the "Injected user messages" rules; it is now
`injected-context` as well.

Such a rollout therefore holds no conversation at all, and the import reads
it as an empty session (Native-Session-Migration.md R2): its header and the
records of this table are Codex's own, so it is not a file of the wrong
kind, and there is nothing to import. Until FSA8 the import refused it as
having "no conversation events" and reported it `unconvertible`: 1,863
rollouts on one host, all of exactly that shape (`cli_version` 0.0.0,
`source` `unknown`, the `# AGENTS.md instructions` fragment and then the
`<environment_context>` block, 2026-09 and 2026-10). It is now excluded as
`empty`. A rollout with a record of a type Codex is not known to write, or
without its `session_meta`, is still refused, and so is one that holds the
user's input in a record that converts to no event: an `event_msg/user_message`
whose `response_item` is missing (Codex persists the item first,
`record_user_prompt_and_emit_turn_item`), or a prompt of images only
(`CodexSessionWatcher::carries_user_input`).

### Response items

`ResponseItem` (`codex-rs/protocol/src/models.rs`) is the model history, and
`should_persist_response_item` (`codex-rs/rollout/src/policy.rs`) persists
every variant but `compaction_trigger` and `other`. The reader has a decision
for each variant up to Codex 0.163.0. Until FSA2m (class M10, 2026-10-22),
`custom_tool_call`, `custom_tool_call_output`, `agent_message`,
`web_search_call`, `ghost_snapshot` and `tool_search_*` projected only to
`Unknown`. On the three macOS hosts that was about 82,000 freeform tool calls
and as many outputs in 1,200 sessions, 21,400 inter-agent messages in 630
sessions, and about 800 web searches. A conversion lost every one of those
tool calls.

| `payload.type`                                            | fields (Codex 0.163.0)                                                                                     | converted to                                                                                                                                                                                          |
| --------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `message`                                                 | `role`, `content[]`, `phase`, `id`                                                                         | `UserMessage` / `AgentMessage`, or no event (see "Records that convert to no event")                                                                                                                  |
| `reasoning`                                               | `summary[]`, `content`, `encrypted_content`                                                                | thinking `AgentMessage`, or `unreadable-reasoning`                                                                                                                                                    |
| `function_call` / `function_call_output`                  | `name`, `namespace`, `arguments` (a JSON string), `call_id` / `call_id`, `output`                          | `ToolUse` (arguments parsed) / `ToolResult`, paired by `call_id`                                                                                                                                      |
| `custom_tool_call` / `custom_tool_call_output`            | `name`, `namespace`, `input` (free text), `status`, `call_id` / `call_id`, `name`, `output`                | `ToolUse` of the tool `name` with `args: {"input": <input>}` / `ToolResult`, paired by `call_id`; a further output with the same `call_id` (code mode's `exec` notify) is another result of that call |
| `local_shell_call`                                        | `call_id`, `status`, `action` (`command` argv, `working_directory`)                                        | `Bash` `ToolUse`; its result is a `function_call_output`                                                                                                                                              |
| `tool_search_call` / `tool_search_output`                 | `call_id`, `status`, `execution`, `arguments` (`{"query"}`) / `call_id`, `status`, `execution`, `tools[]`  | `tool_search` `ToolUse` with the arguments / `ToolResult` whose text is the `tools` JSON, paired by `call_id`. Without a `call_id` each is carried as `Unknown`                                       |
| `web_search_call`                                         | `status`, `action` (`search` `query`/`queries`, `open_page` `url`, `find_in_page` `url` + `pattern`), `id` | `web_search` `ToolUse` whose arguments are the action, and its `ToolResult` (the status; an error when `failed`), from the one record                                                                 |
| `image_generation_call`                                   | `id`, `status`, `revised_prompt`, `result` (base64 image)                                                  | `image_generation` `ToolUse` with the `revised_prompt`, and its `ToolResult` (the status), from the one record                                                                                        |
| `agent_message`                                           | `author`, `recipient` (agent paths), `content[]` of `input_text` / `encrypted_content`                     | `AgentMessage`: `Message from <author> to <recipient>:` then the text; an encrypted body is `[encrypted message body]`. No content: `empty-content`                                                   |
| `additional_tools`                                        | `role` (`developer`), `tools[]`                                                                            | no event, `instructions`                                                                                                                                                                              |
| `configuration_update`                                    | `reasoning`                                                                                                | no event, `runtime-state`                                                                                                                                                                             |
| `compaction` (`compaction_summary`), `context_compaction` | `encrypted_content`                                                                                        | no event, `runtime-state`                                                                                                                                                                             |
| `ghost_snapshot`                                          | `ghost_commit` (`id`, `parent`, `preexisting_untracked_files`, `preexisting_untracked_dirs`)               | no event, `ghost-snapshot`                                                                                                                                                                            |
| any other                                                 |                                                                                                            | `Unknown`, with its raw record                                                                                                                                                                        |

The decisions behind the less obvious rows:

- **Freeform tools.** `custom_tool_call` is how Codex calls a tool declared
  with free-text input rather than JSON parameters: `apply_patch` from
  [openai/codex#2576](https://github.com/openai/codex/pull/2576) (2025-08-22),
  and the `exec` tool that 0.144.1 declares as a freeform tool. The input is kept
  whole, so the index text (Fleet-Session-Archive.md §4, "tool names and
  inputs") holds the complete patch or script of every call, the same as it
  holds a `function_call`'s arguments; the indexer truncates only the tool
  output, per call. The patch is where a session's edits are, which is what
  a search for a changed identifier must find.
- **Tool output.** `function_call_output.output` and
  `custom_tool_call_output.output` are both `FunctionCallOutputPayload`: a
  string (most records, in every release) or an array of content items
  (the fleet's 0.160.0 `exec` outputs, and a `view_image` output with its
  image). The text items are joined with newlines, as Codex's
  `FunctionCallOutputBody::to_text` does. Images and audio have no text and
  stay in the raw record. `is_error` is `false`: the payload's `success` flag
  is not serialized, so the file does not say.
- **Hosted tools.** The Responses API runs web search and image generation
  itself and returns the finished item, which Codex persists once. The record
  is both the call and its completion, so it produces both events. It records
  no `call_id`, so the tool id is the item's `id` when there is one (`ig_...`)
  or `codex-<tool>-<offset>`. The web search's queries and URLs are its
  arguments, and so are indexed; its results are never persisted (the
  `web_search_end` event repeats the action). The generated image is base64
  and is not text, so the result is the status.
- **Tool search without `call_id`.** Tool search arrived in 0.115
  ([openai/codex#14274](https://github.com/openai/codex/pull/14274)). Codex pairs a tool search with its
  output by `call_id` (`ensure_call_outputs_present`), and a pair without one
  cannot be paired: as a `ToolUse` it would never complete, and as a
  `ToolResult` it would complete nothing. The fleet holds none; such a record
  is carried as `Unknown`.
- **Inter-agent messages.** `agent_message` is a message another agent of the
  thread wrote (a task from the parent, a report from a sub-agent), so it is
  not the user's prompt; Codex's own transcript classes it as assistant text
  (`codex-rs/guardian-context/src/transcript.rs`). In multi-agent v2
  ([openai/codex#26210](https://github.com/openai/codex/pull/26210), 0.138) the body
  is encrypted for the recipient model and only the header
  (`Message Type`, `Task name`, `Sender`) is readable.
- **Ghost snapshots.** From 0.51 ([openai/codex#5618](https://github.com/openai/codex/pull/5618))
  until 0.126 ([openai/codex#19481](https://github.com/openai/codex/pull/19481),
  2026-04-27) Codex committed the worktree to a dangling git commit before
  each turn, for `/undo`. The record names that commit; it holds no
  conversation, and the commit is in the original machine's repository, not
  in the file.

### Event messages

`event_msg` lines are what Codex shows; the history it replays is the
response items. Up to 0.142 Codex persisted a fixed set of events next to
the items, and more of them (`exec_command_end`, `error`, the `collab_*_end`
events) in its extended persistence mode (`should_persist_event_msg`,
`codex-rs/rollout/src/policy.rs`). From 0.143 a thread has a history mode
([openai/codex#29927](https://github.com/openai/codex/pull/29927)): a legacy
thread persists the legacy events, and a paginated one persists
`item_completed` turn items in their place. Every type the macOS
fleet holds is listed here. The reader keeps `task_complete`,
`thread_rolled_back` and `error` as `Unknown` events with their raw record,
and projects every other type to no event, with the reason `ui-event` (or
`user-message-event` / `empty-content` for `user_message`).

| `event_msg` type                                                                                                                                                                          | what carries the same content                                                                                                                              |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `user_message`                                                                                                                                                                            | the `response_item` user message before it (see above)                                                                                                     |
| `agent_message`, `agent_reasoning`, `agent_reasoning_raw_content`                                                                                                                         | the assistant `message` and `reasoning` items                                                                                                              |
| `exec_command_end`, `mcp_tool_call_end`, `patch_apply_end`                                                                                                                                | the `function_call_output` / `custom_tool_call_output` of the call                                                                                         |
| `web_search_end`, `image_generation_end`                                                                                                                                                  | the `web_search_call` / `image_generation_call` item                                                                                                       |
| `collab_agent_spawn_end`, `collab_agent_interaction_end`, `collab_waiting_end`, `collab_close_end`, `collab_resume_end`                                                                   | the multi-agent tool's `function_call` and its output                                                                                                      |
| `sub_agent_activity` (`agent_path`, `agent_thread_id`, `kind`)                                                                                                                            | a sub-agent's lifecycle (`started`, `interacted`, `interrupted`, `completed`). Its messages are `agent_message` items, its conversation is its own rollout |
| `item_completed` (`AgentMessage`, `Reasoning`, `UserMessage`, `CommandExecution`, `FileChange`, `CollabAgentToolCall`, `SubAgentActivity`, `ImageView`, `Extension`, `ContextCompaction`) | the response item the turn item was built from                                                                                                             |
| `context_compacted`                                                                                                                                                                       | the `compacted` record                                                                                                                                     |
| `turn_aborted`                                                                                                                                                                            | the `<turn_aborted>` user-message fragment, carried as `Unknown` (see "Injected user messages")                                                            |
| `task_started`, `token_count`, `thread_settings_applied`                                                                                                                                  | turn, usage and settings bookkeeping, as in `turn_context`                                                                                                 |
| `thread_goal_updated`                                                                                                                                                                     | the goal's state (`objective`, `status`, tokens and time used), rewritten at every update. The objective reaches the model as an injected context message  |

The three kept as `Unknown`, each with a reason the import audit counts it
under as `ignored` (`CodexSessionWatcher::carried_reason`; FSA2 round E):
`task_complete` is `turn-boundary`, `thread_rolled_back` is `rollback` and
`error` is `error-notice`. A `<turn_aborted>` user-message fragment, also
kept as `Unknown`, is `turn-boundary` too. Any other record handed on as
`Unknown` has no reason and is counted as `unknown`.

- `task_complete` ends a turn for the recorder.
- `thread_rolled_back` (`num_turns`): the user rolled the last turns back.
  The rollout is append-only, so those turns stay in the file, and Codex drops
  them when it rebuilds the history. The marker is the only record that says
  they were undone, and no AHR event represents a rollback.
- `error` (`message`, `codex_error_info`): an error Codex showed the user,
  such as a dropped stream or a usage limit, which is often why a turn or the
  session ended. No response item has it. Codex persisted it only in the
  extended mode, and from 0.143 not at all. AHR has no error event to
  convert it to (a session entry is a user or agent message, a tool use or
  result, a header, or `Unknown`), and it is neither side's message, so it
  stays `Unknown` with its raw record.

### Record types the reader does not know

Codex adds rollout record types often: `world_state` in 0.143,
`inter_agent_communication_metadata` in 0.144 and `token_usage_record` in
0.153. A record with the Codex envelope (a string `type` and a `payload`)
whose type the reader does not know is not a parse failure. It is handed on
as one `Unknown` event that keeps its raw line. The audit counts it as
`unknown`, under its `type`, and an import can carry it. A line without the
envelope is not a Codex record: it is still refused, as is a record of a
known type that does not deserialize (Native-Session-Migration.md R2). The
types the reader deserializes whole are the older `message`,
`local_shell_call`, `function_call` and `function_call_output` lines.
`response_item` and `event_msg` payloads are read field by field, and the
types in "Records that convert to no event" are not read at all, so neither
was ever refused for a malformed payload.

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
- **The header has no working directory.** Codex recorded the cwd only in
  the bare user `message` it injected at the start of the session, after the
  first state snapshot (the second or third item, after `<user_instructions>`
  when the user had instructions): the environment context of
  [Injected user messages](#injected-user-messages). It was written two ways.
  From [openai/codex#2243](https://github.com/openai/codex/pull/2243)
  (2025-08-14) it was labelled lines, one per field:

  ```text
  <environment_context>
  Current working directory: /path/to/project
  Approval policy: on-request
  Sandbox mode: workspace-write
  Network access: restricted
  </environment_context>
  ```

  From [openai/codex#2272](https://github.com/openai/codex/pull/2272)
  (2025-08-21) it was XML: `<cwd>`, `<approval_policy>`, `<sandbox_mode>`,
  `<network_access>` and `<shell>`. Neither form escaped the path. Agent
  Harbor takes the cwd from either form
  (`CodexSessionWatcher::environment_context_cwd`). Because the header
  comes first, the `CodexSessionEventParser` holds back a `SessionHeader`
  that names no cwd. It fills the cwd from an environment context that
  arrives while the header is held, and it emits the header with that line.
  Otherwise the header goes out ahead of the first line that projects
  conversation, or at the end of the input, still without a cwd; the
  watcher also releases it when it reaches the end of the file and when it
  stops. So the converted session, the source identity, and the audit's
  provenance (`cwd`) carry the cwd. The other fields (approval policy,
  sandbox mode, network access, shell) are execution settings, not
  provenance, and the current `session_meta` does not carry them either.
  They are not extracted. A rollout whose environment context comes only
  after the first prompt, or that has none, still converts without a cwd,
  and the operator supplies one (R4: `--cwd`).

  An environment context after the header has gone out does not change the
  session's cwd. Codex writes one at the start of a turn whose settings
  changed, and it names a cwd only when the turn's cwd differs from the
  previous turn's (`EnvironmentContext::diff_from_turn_context_item`). That
  is turn state, which the `turn_context` records hold for every turn. The
  `SessionHeader` names where the session started, and a second header
  would make the source identity's cwd ambiguous. On m4, 475 environment
  contexts came after the first prompt: 238 named the same cwd as the
  first, 237 named none, and none named another. A current rollout's
  `session_meta` always names its cwd (every audited host), so it is never
  held. The same rule would fill one that named none.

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
- Unknown event types are safely ignored by Codex. Agent Harbor's reader
  hands a record of an unknown type on as an `Unknown` event; see
  "Record types the reader does not know".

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
