# Claude Session File Format Specification

## Overview

Claude Code stores session data in a comprehensive JSONL (JSON Lines) format that captures the complete conversation history, tool usage, and metadata for coding sessions. Unlike the simpler Codex format, Claude's session files include rich context about the development environment, detailed tool interactions, and sophisticated conversation threading.

## File Location and Naming

```
~/.claude/projects/<encoded-project-path>/<session-uuid>.jsonl
```

- Project paths are encoded by replacing `/` with `-` (e.g., `/home/user/my-project` becomes `-home-user-my-project`)
- Each session gets a unique UUID-based filename
- Files are stored in project-specific subdirectories for organization

### Files that are not transcripts

A session directory, `<project>/<session-uuid>/`, holds the session's
sub-agent transcripts (`subagents/agent-<id>.jsonl`, each with an
`agent-<id>.meta.json`) and `tool-results/*.txt`. Claude Code's workflow
tool (seen with 2.1.280, in a fleet audit of 2026-10-22) adds more:

```
<project>/<session-uuid>/workflows/wf_<id>.json
<project>/<session-uuid>/workflows/scripts/<name>.js
<project>/<session-uuid>/subagents/workflows/wf_<id>/agent-<id>.jsonl
<project>/<session-uuid>/subagents/workflows/wf_<id>/agent-<id>.meta.json
<project>/<session-uuid>/subagents/workflows/wf_<id>/journal.jsonl
```

The `agent-<id>.jsonl` files are ordinary sub-agent transcripts. Every
record carries `agentId` and `isSidechain: true`. They are sessions.

`journal.jsonl` is the workflow's journal, and it is no transcript. It
holds one `{"type": "launched"}` record, and then, for each sub-agent the
workflow starts, a `started` record (`agentId`, `key`, `label`, `phase`)
and a `result` record (`agentId`, `key`, `result`). None of these is a
record type of a transcript. Session discovery leaves the journal out by
its name and place (`non_session_store_file` in
`crates/ah-agents/src/session_watchers/store_layout.rs`), and the import's
dry run counts it as `not-a-session:workflow-journal`. Before FSA2 round D,
every `.jsonl` under `projects/` was taken for a session, and the journal
was refused as one without events.

## File Structure

Each line in a Claude session file is a JSON object representing a single conversation event:

```json
{
  "parentUuid": "c3be33fc-f78a-44e9-8a59-505d86d17429",
  "isSidechain": false,
  "userType": "external",
  "cwd": "/home/user/projects/my-app",
  "sessionId": "8f9e1698-672b-40ee-af6d-ec906d4910c0",
  "version": "1.0.98",
  "gitBranch": "main",
  "type": "user",
  "message": { ... },
  "uuid": "c3be33fc-f78a-44e9-8a59-505d86d17429",
  "timestamp": "2025-09-22T08:13:25.951Z"
}
```

## Root Object Structure

### Core Fields

All session entries share these common fields:

<!-- prettier-ignore -->
```typescript
interface SessionEntry {
  parentUuid: string | null;     // UUID of parent message (conversation threading)
  isSidechain: boolean;          // Whether this is part of a side conversation
  userType: "external";          // Type of user (always "external" for human users)
  cwd: string;                   // Current working directory
  sessionId: string;             // Session UUID
  version: string;               // Claude Code version
  gitBranch: string;             // Current git branch
  type: "user" | "assistant";    // Message type
  uuid: string;                  // Unique identifier for this entry
  timestamp: string;             // ISO 8601 timestamp with milliseconds
  message?: MessageContent;      // Message content (for conversation entries)

  // Optional fields for specific entry types
  isMeta?: boolean;              // Metadata entries
  isApiErrorMessage?: boolean;   // API error indicators
  toolUseResult?: ToolResult;    // Tool execution results
  requestId?: string;            // API request correlation ID
}
```

## Message Types

### 1. User Messages

User messages represent input from the human user:

```json
{
  "type": "user",
  "message": {
    "role": "user",
    "content": "Take a look at the python project in tests/tool/mock-agent..."
  },
  "parentUuid": null,
  "isSidechain": false
}
```

**User Message Variants:**

#### Standard Text Message

```json
{
  "message": {
    "role": "user",
    "content": "Please help me debug this code"
  }
}
```

#### Tool Result Message

```json
{
  "message": {
    "role": "user",
    "content": [
      {
        "tool_use_id": "toolu_01XWHgxtdr8TznBdnvwJRzHB",
        "type": "tool_result",
        "content": "File written successfully",
        "is_error": false
      }
    ]
  },
  "toolUseResult": {
    "stdout": "tests/tools/mock-agent\ntests/tools/mock-agent/src/agent.py",
    "stderr": "",
    "interrupted": false,
    "isImage": false
  }
}
```

#### Command Output Messages

```json
{
  "message": {
    "role": "user",
    "content": "<command-name>/login</command-name>\n<command-message>login</command-message>\n<command-args></command-args>"
  }
}
```

#### Metadata Messages

```json
{
  "isMeta": true,
  "message": {
    "role": "user",
    "content": "Caveat: The messages below were generated by the user while running local commands..."
  }
}
```

### 2. Assistant Messages

Assistant messages contain Claude's responses, including tool usage:

```json
{
  "type": "assistant",
  "message": {
    "id": "msg_01KFSq5UvQMn6eKgrSP4kupk",
    "type": "message",
    "role": "assistant",
    "model": "claude-sonnet-4-20250514",
    "content": [
      {
        "type": "text",
        "text": "I'll help you examine the Python project..."
      }
    ],
    "stop_reason": null,
    "stop_sequence": null,
    "usage": { ... }
  },
  "requestId": "req_011CTP7owyFrEeGSPcXfQXFE"
}
```

#### Assistant Text Response

```json
{
  "message": {
    "content": [
      {
        "type": "text",
        "text": "I'll help you analyze this code..."
      }
    ]
  }
}
```

#### Assistant Tool Use

```json
{
  "message": {
    "content": [
      {
        "type": "tool_use",
        "id": "toolu_01XWHgxtdr8TznBdnvwJRzHB",
        "name": "TodoWrite",
        "input": {
          "todos": [
            {
              "content": "Explore the project structure",
              "status": "in_progress",
              "activeForm": "Exploring the project structure"
            }
          ]
        }
      }
    ]
  }
}
```

#### API Error Messages

```json
{
  "type": "assistant",
  "isApiErrorMessage": true,
  "message": {
    "content": [
      {
        "type": "text",
        "text": "Credit balance is too low"
      }
    ]
  }
}
```

## Usage Statistics

Assistant messages include detailed token usage and performance metrics:

```json
{
  "usage": {
    "input_tokens": 6,
    "cache_creation_input_tokens": 531,
    "cache_read_input_tokens": 15896,
    "cache_creation": {
      "ephemeral_5m_input_tokens": 531,
      "ephemeral_1h_input_tokens": 0
    },
    "output_tokens": 73,
    "service_tier": "standard"
  }
}
```

### Usage Fields

- `input_tokens`: New tokens sent to the model
- `cache_creation_input_tokens`: Tokens used to create cache entries
- `cache_read_input_tokens`: Tokens read from cache
- `output_tokens`: Tokens generated by the model
- `service_tier`: API service level ("standard", etc.)
- `cache_creation`: Breakdown by cache duration (5 minutes, 1 hour)

## Tool Results

Tool execution results are stored in both the message content and a separate `toolUseResult` field:

### File Operation Results

```json
{
  "toolUseResult": {
    "type": "text",
    "file": {
      "filePath": "/home/user/my-project/src/main.py",
      "content": "print('Hello, World!')\n",
      "numLines": 1,
      "startLine": 1,
      "totalLines": 1
    }
  }
}
```

### Command Execution Results

```json
{
  "toolUseResult": {
    "stdout": "total 8\ndrwxr-xr-x 7 staff 224 Sep 22 10:55 .",
    "stderr": "",
    "interrupted": false,
    "isImage": false
  }
}
```

### Todo Management Results

```json
{
  "toolUseResult": {
    "oldTodos": [],
    "newTodos": [
      {
        "content": "Explore the project structure",
        "status": "in_progress",
        "activeForm": "Exploring the project structure"
      }
    ]
  }
}
```

### Error Results

```json
{
  "toolUseResult": "Error: File does not exist."
}
```

## Conversation Threading

Claude sessions use a sophisticated threading model to track conversation flow:

### Parent-Child Relationships

- `parentUuid`: Points to the UUID of the previous message in the conversation
- `null` parentUuid indicates the start of a conversation thread
- Forms a linked list of conversation messages

### Sidechain Conversations

- `isSidechain`: Boolean indicating parallel conversation threads
- Allows for handling interruptions and context switches
- Maintains conversation coherence across complex interactions

### Chains that leave the file

A `parentUuid` does not always name a record in the same file:

- **Sub-agent transcripts** live at
  `<project>/<session-id>/subagents/agent-<agent-id>.jsonl`. Every record
  carries `agentId` and `isSidechain: true`. The first record's `parentUuid`
  names a record in the parent session's file, so in its own file the whole
  sub-agent conversation hangs from a parent that is missing.
- **Resumed, forked and compacted sessions** start a chain part-way through
  the file whose root's parent is in another file, or nowhere.

A reader that orders records by the chain must treat a parent the file does
not hold as a root. Agent Harbor's one-shot read does this
(`ParentChainGate::for_complete_file`): it knows every `uuid` in a complete
file, so such a record passes at once, in file order. A live watcher cannot
know whether the parent is still to come, so it holds the record for up to
5 s (`CAUSAL_HOLD_LIMIT`).

### Tool results and their calls

A `tool_result` block names its call by `tool_use_id`, the `id` of a
`tool_use` block. In 2.1.170 and later a result record also carries
`sourceToolAssistantUUID`, the `uuid` of the assistant record that holds
the call. In the 2.1.280 and 2.1.300 transcripts of one host (335 files,
33,000 results; FSA2 round C), every assistant record carries one
content block and every user record at most one `tool_result`, a result's
`parentUuid` is that assistant record, and that record comes before it
(record structure only, counted with `jq`).

Two things still separate a result from its call in a read:

- The causal gate orders records only along `parentUuid`. A result that
  does not hang from the record carrying its call can be handed over first,
  and a live gate releases a call whose own parent is in another file only
  after its hold limit, while the result passes at once.
- The call is in another file. A sub-agent or forked transcript can open
  with the result of the call its parent session made (2.1.280 and later
  forks copy that call into the fork file, after a `fork-context-ref`
  record with `agentId`, `parentSessionId`, `parentLastUuid` and
  `contextLength`), and a resumed or compacted session can continue a call
  the earlier file made.

Agent Harbor's conversion pairs a result with a later call of the same ID,
and keeps a result whose call is in no record of the file as a tool result
without its call, with the call's ID (Native-Session-Migration.md R2). The
import audit found ~120 unpaired results in 2.1.170–2.1.300 (mostly 2.1.220)
on four hosts; its signatures now say whether the call is absent
(`call=absent`), in a block the reader did not convert
(`call=unread-block`), or converted and already paired with another result
(`call=already-paired`, a duplicate result). Until FSA2 round C2 the reader
converted only the first `tool_use` of an assistant record and the first
`tool_result` of a user record, so a record with several calls showed as
`call=unread-block`; it now converts every block (next section), so that
marker means a reader defect.

The fleet re-run (FSA2 round F) found no `call=absent` and no
`call=unread-block` result on the eight Linux hosts: every remaining one was
`call=already-paired`, 113 records in 2.1.220 and 2.1.280 on four hosts.
Of the 18 results in one store that repeat an earlier result's
`tool_use_id`, 17 repeat an earlier record whole (the same `uuid`
and `parentUuid`), appended again thousands of lines later; one is a second
result, a success, five lines after an error result for the same call.
The second result is a further output of a call that converted, and the
conversion keeps it at its place, named after the call
(Native-Session-Migration.md R2), instead of as an orphan. A record written
again whole is the same message (Claude Code keys a transcript's messages
by `uuid` when it loads one), so since 2026-10-27 it converts once, at its
first place, and the copy is `ignored` as `duplicate-record`
(Native-Session-Migration.md R2, "A record written again"). Until then the
conversion held such a record's events twice. A copy is recognised by its
line being identical to an earlier line: the survey compared `uuid` and
`parentUuid` only, not the content, so a record that reuses a `uuid` with
other content (none is known) still converts as written rather than being
dropped.

The m4 audit (FSA2m, 2026-10-23) found six `call=absent` results, one each
in six sub-agent transcripts (2.1.220: five, 2.1.170: one), in the middle of
the file, not at its start. Structure only, computed in place: each result's
`parentUuid` equals its `sourceToolAssistantUUID`, and that `uuid` occurs in
no record of the sub-agent's file, its sibling sub-agent files or the parent
session's file, nor does the `tool_use_id` anywhere in the file. Four of the
six are errors (`is_error`, a string `toolUseResult`); the other two carry
the `toolUseResult` of an `Agent` and of a background-task call. The
conversation goes on from the result (the next record's `parentUuid` is the
result). This is consistent with Claude Code's own handling of an abandoned
streaming attempt (the 2.1.300 bundle: `abandonAttempt` yields a
`tombstone` for each of the attempt's assistant messages and results, and
`removeMessageByUuid` rewrites the file without them; a tool the streaming
executor had already started is aborted in flight). The assistant record of
the call is removed, and the result of its tool is written afterwards, so
no file can hold the call.

eli-pc's store (FSA2w, 2026-10-23) holds five more of the same shape, in
sub-agent transcripts of 2.1.220 (two, in one file) and 2.1.263 (three, in
three files): each result is in the middle of its file, its `parentUuid`
equals its `sourceToolAssistantUUID`, and that record is in no file under
the store's `projects` directory (structure only, computed in place). This
is consistent with the same removal of an abandoned attempt in 2.1.263, and
the audit counts all five as `result-call-outside-file`, not as orphans.

So a result whose call is in no record of the read, and whose
`sourceToolAssistantUUID` names a record the file does not hold, says that
its call is outside this file: `call_location` `outside-this-file` and
`call_record` (the named `uuid`) in the kept result's `args`
(Native-Session-Migration.md R2). That covers both causes the file cannot
tell apart: the call in another transcript (a fork's or sub-agent's opening
result, whose call record is the parent's) and a call record the writer
removed. The audit counts such a result as `result-call-outside-file`, with
`call=outside-file`, apart from the orphans; an orphan is a result without
its call that names no call record, names one that is in the file, or is
in a file whose records' IDs could not all be read (an I/O error, a line
that is not JSON, a last line without its newline), so that the record's
absence is not proven.

### Records with several content blocks

`message.content` is the Messages API's content array, and nothing in the
format limits a record to one block. Claude Code 2.1 writes each block of
an assistant turn as a record of its own, chained by `parentUuid` (in the
2.1.280 and 2.1.300 transcripts of one host, 351 files: every assistant
record holds one block: text, thinking or `tool_use`). It still writes a
user record that holds a `tool_result` followed by a `text` block (9
records there; record structure only, counted with `jq`). Older versions
and other writers of the format put a whole turn in one record: thinking,
text and several `tool_use` blocks in one assistant record, and every
result of the turn, with any text, in one user record.

Agent Harbor's reader (`session_watchers/claude_code.rs`) turns every block
of a record into an event, in block order: each `tool_use` is a call, each
`tool_result` a result (with its `is_error`), a `thinking` block a thinking
message, and text a user or agent message. Adjacent text blocks join into
one message, as do adjacent thinking blocks. A thinking block with no text
is not an event: Claude Code 2.1 redacts most thinking, keeping only its
`signature` (20,571 of 21,570 thinking blocks on that host). A block of a
kind the reader does not know (an image, say) is not an event either. A
record that yields no event keeps its old shape: an empty agent message for
an assistant record, an unknown entry for a user record. The events of one
record share its file offset and are numbered by their place in it
(`SessionFileEvent::record_part`). The causal gate holds and releases a
record's events together, before the records that hang from it. Until
FSA2 round C2 the reader kept only the first call or result of a record,
or only its text when it held no call or result, and dropped every
thinking block. Agent Harbor's own Claude Code writer writes one block per
record and no thinking, so a conversion back to Claude Code keeps the
conversation in the shape Claude Code 2.1 writes.

## Non-message records

<!-- cspell:ignore atis ultrathink autoreact -->

Only `user` and `assistant` records, and the `queued_command` attachment,
carry conversation. Claude Code also writes session metadata into the
transcript under other top-level `type` values. Agent Harbor reads them,
forwards them as non-conversational events, and recognizes them as Claude
Code's own (`CLAUDE_RECORD_TYPES` in
`crates/ah-agents/src/session_watchers/claude_code.rs`). Why each is not
converted is under "Records not converted by design" below.

The list below is what the import audit found in Claude Code 2.1.170 to
2.1.300 transcripts (record types only, no content), plus `summary` from
older versions:

- `system`
- `summary`
- `attachment`
- `agent-name`
- `agent-setting` (2.1.280 on)
- `ai-title`
- `api-request`, `api-request-blob`, `api-request-shape`
- `atis-latch`
- `bridge-session`
- `continued-in` (2.1.280 on)
- `cost-state`
- `file-history-delta`, `file-history-snapshot`
- `fork-context-ref`
- `history-suppression`
- `last-prompt`
- `mode`
- `permission-mode`
- `pr-link`
- `queue-operation`
- `session-owner` (2.1.300 on)

A transcript can hold nothing but such records, for example `mode`,
`permission-mode`, `cost-state`, `last-prompt`, `file-history-snapshot` and
`system/informational`, or, from 2.1.280 on, one each of
`system/informational`, `agent-setting`, `cost-state`, `last-prompt`, `mode`
and `permission-mode` (a session that never got a prompt; FSA2w, eli-pc).
It is a session with nothing to convert, not a malformed file
(Native-Session-Migration.md R2). A `type` missing from the list makes such
a transcript a refused read, which the audit reports with the record's
signature. The type is then added to the list: until FSA2w, `agent-setting`
was missing, and the six-record transcript above was refused.

### Records not converted by design

Claude Code 2.1 sorts every record type it writes when it loads a transcript
(the table is in the 2.1.300 bundle, next to `linkSessionToPR`): `user`,
`assistant`, `system` and `attachment` records are the transcript, and are
threaded by `parentUuid`. Every other type is session state that the last
record of its type overrides ("last wins": titles, modes, cost, the
session's PR link, the last prompt), or a log kept beside the thread
(`file-history-*`, `api-request*`, `queue-operation`). None of those has a
place in the thread Claude Code replays on resume, so none is a turn of the
conversation.

Agent Harbor's reader (`ClaudeCodeSessionWatcher`) converts `user` and
`assistant` records and the `queued_command` attachment, and turns a
`pr-link` record into session metadata (see below). It hands every other
record on as an `Unknown` event that keeps its raw line, and names
the reason it does not convert it (`ClaudeCodeSessionWatcher::ignored_reason`,
`IgnoredRecordReason`). The import audit counts these records as `ignored`
under that reason. A type, `system` subtype or attachment kind that is not
listed here gets no reason and stays `unknown` until it is decided.

| Records                                                                                                                                                                                                                                                                                                                                                      | Reason             | Why                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `summary`, `ai-title`, `agent-name`, `agent-setting`, `mode`, `permission-mode`, `cost-state`, `atis-latch`, `bridge-session`, `history-suppression`, `fork-context-ref`, `continued-in`, `last-prompt`, a `pr-link` without `prUrl`, `frame-link`, `artifact-autoreact-ledger`, `artifact-comment-monitor`, `custom-title`, `tools-used`, `session-owner`   | `session-metadata` | Session state, outside the thread. `session-owner` (`accountUuid`, `organizationUuid`, `sessionId`; 2.1.300 on, 23 transcripts on m4) names the account and organization the session belongs to. `last-prompt` is a copy of the last prompt, truncated (on nixos-ci-bare-002 the first 40 characters of every one of 3,860 are in a converted prompt). `fork-context-ref` (`agentId`, `contextLength`, `parentLastUuid`, `parentSessionId`) names a forked transcript's parent session, which the import's parent link takes (FSA3). `agent-setting` (`agentSetting`, `sessionId`; 2.1.280, every one of 55 on eli-pc says `claude`) is the session's agent setting, "last wins" state written beside `agent-name` and `mode` (the 2.1.280 bundle's loader table). `continued-in` (`continuedInSessionId`, `sessionId`, `timestamp`; 2.1.280, 4 on eli-pc, each in a file that holds conversation and names a session file of the same project) says the session was continued in another session: 2.1.280's `/resume` then lists only the later one ("continued in …"). It is the forward link between two sessions, as `fork-context-ref` is the backward one, and FSA3 can carry it with the session's parent links |
| `file-history-snapshot`, `file-history-delta`                                                                                                                                                                                                                                                                                                                | `file-history`     | Backups of edited files for undo, keyed by message                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `api-request`, `api-request-blob`, `api-request-shape`                                                                                                                                                                                                                                                                                                       | `api-request-log`  | The requests sent to the model: a digest, the message blobs (the transcript's own messages and the system prompt) and the request's shape                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `queue-operation`                                                                                                                                                                                                                                                                                                                                            | `queue-log`        | The input queue's log (`enqueue`, `dequeue`, `remove` with `reason` `absorbed_mid_turn` or `delivered_to_agent`). What is delivered is a `user` record or a `queued_command` attachment: on nixos-ci-bare-002 every queued prompt the user typed (282) is also a converted prompt                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `system` of subtypes `informational`, `local_command`, `turn_duration`, `stop_hook_summary`, `api_error`, `scheduled_task_fire`, `away_summary`, `agents_killed`, `bridge_status`, `compact_boundary`, `model_refusal_fallback`, `model_refusal_no_fallback`                                                                                                 | `ui-notice`        | Status lines of the UI. `model_refusal_fallback` (2.1.300) is the warning shown when the API refused a response and Claude Code retried on `fallbackModel`; the response it retracts (`retractedMessageUuids`) stays in the file and converts as written. `model_refusal_no_fallback` (2.1.263, 2.1.280; `level` `warning`, `apiRefusalCategory`, `apiRefusalExplanation`, `originalModel`, `requestId`, `refusedUserMessageUuid` or `null`) is the same warning when Claude Code did not retry: on eli-pc all 12 carry one and the same canned `content`, and the refused response itself is an `assistant` record with `stop_reason` `refusal` earlier in the file, which converts as written. A scheduled task's fired prompt is also a `user` record (184 of 184 on nixos-ci-bare-002); the compacted summary is the `user` record after the boundary                                                                                                                                                                                                                                                                                                                                                              |
| `attachment` of kinds `instructions`, `nested_memory`, `skill_listing`, `invoked_skills`, `dynamic_skill`, `deferred_tools_delta`, `deferred_tools_record`, `mcp_instructions_delta`, `agent_listing_delta`, `command_permissions`                                                                                                                           | `instructions`     | Memory files and tool, skill, MCP and agent listings for the model                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `attachment` of kinds `file`, `compact_file_reference`, `edited_text_file`, `hook_additional_context`, `hook_system_message`, `hook_success`, `hook_cancelled`, `hook_non_blocking_error`, `task_status`, `task_reminder`, `goal_status`, `read_truncation_notice`, `plan_file_reference`, `diagnostics`, `bash_output_audience_note`                        | `injected-context` | Context rendered for the model next to a turn: an @-mentioned file, an externally edited file's snippet, hook output, background task and goal status                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `attachment` of kinds `date`, `date_change`, `environment`, `session_context`, `model`, `auto_mode`, `credential_org`, `remote_session_change`, `silent_turn_reminder`, `total_tokens_reminder`, `thinking_drop`, `thinking_stripped`, `prompt_snapshot`, `batching_reminder_sent`, `ultrathink_effort`, `plan_mode`, `plan_mode_exit`, `session_cron_carry` | `runtime-state`    | Runtime state and reminders. `thinking_stripped` (`scope`; 2.1.263), like `thinking_drop`, marks that earlier thinking was left out of the context sent to the model; the thinking records themselves stay in the file. `remote_session_change`'s `commit` and `pr` are the attribution texts Claude Code appends to a commit message and a PR body (on nixos-ci-bare-002, all 392 have that shape), not a reference to a PR                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| a `user` record of image blocks only; a `queued_command` without text                                                                                                                                                                                                                                                                                        | `empty-content`    | No text to convert                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| a record with a `uuid` whose line is identical to an earlier line (any type)                                                                                                                                                                                                                                                                                 | `duplicate-record` | Claude Code wrote the record again, whole (2.1.220, 2.1.280; FSA2 round F). The first copy converted; the copy is the same message, kept as `Unknown` (`ClaudeCodeSessionWatcher::ignored_reason_in_order`). A reused `uuid` with other content converts as written                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

**Artifact, plan-mode and diagnostics records (FSA2m).** The m4 audit of
2026-10-23 found seven shapes no list named, so they were `unknown` without
a reason (2.1.198–2.1.280; 2,130 records in three sessions). Each was
decided from its structure (key paths and value kinds, read in place) and
from the 2.1.300 bundle:

- `frame-link` (`artifactCount`; once the artifact is published also
  `frameUrl`, `path`, `title`), `artifact-autoreact-ledger` (`v`,
  `accountUuid`, `artifacts.<id>` with comment `threads`, `turnTimestamps`,
  `savedAt`) and `artifact-comment-monitor` (`v`, `artifacts.<id>` with
  `state`, `title`, `writtenAtMs`) are the artifact panel's bookkeeping.
  The bundle's record table classes them as session state beside the
  thread ("accumulate" or "last wins"), and re-appends `frame-link` with the
  session's artifact count the way it re-appends `pr-link`. They are no
  turn: `session-metadata`. The raw record, with any frame URL, is carried
  by the import (FSA3); unlike `pr-link`, no search goal depends on it yet.
- `plan_mode` (`reminderType`, `planFilePath`, `planExists`, `isSubAgent`)
  and `plan_mode_exit` (`planFilePath`, `planExists`) are the reminders that
  the session is in plan mode, or has left it: `runtime-state`.
- `plan_file_reference` (`planFilePath`, `planContent`) is the plan Claude
  Code re-injects for the model after a compaction ("A plan file exists
  from plan mode at … Plan contents: …"); its UI shows only "Plan file
  referenced". The plan itself is the input of the session's `ExitPlanMode`
  call, which converts: every one of the nine references on m4 holds a plan
  that is also in such a call of its transcript (checked in place, booleans
  only). `injected-context`.
- `diagnostics` (`files[].uri`, `files[].diagnostics[]` with `message`,
  `severity`, `range`, `code`, `source`; `isNew`; the record's `rendered`)
  is the IDE's or language server's diagnostics for the files a turn
  touched, rendered for the model as a meta message
  (`<new-diagnostics>The following new diagnostic issues were detected: …`);
  the UI shows a "Found N new diagnostic issues" line, expanded on request.
  The content is the IDE's, not a turn of the conversation, and the raw
  record keeps it: `injected-context`.

**Session title, tools used, cron carry and the Bash audience note
(FSA2m, m1-mini).** The m1-mini audit of 2026-11-16 found four more shapes
without a reason (2.1.272–2.1.312 and transcripts recorded as `1.0.0`; 105
records in 14 sessions), decided from their structure and from the 2.1.272
and 2.1.311 bundles:

- `custom-title` (`customTitle`, `sessionId`) is the title the user gave
  the session (`/rename`), "last wins" beside `ai-title` in the loader
  table; `tools-used` (`tools`, a list of tool names, `sessionId`; 2.1.280+)
  is the set of tools the session has used, "last wins" state that a branch
  of the session carries along. Both `session-metadata`, and both are now
  in `CLAUDE_RECORD_TYPES`.
- `attachment/session_cron_carry` (`tasks[]` with `id`, `cron`, `prompt`,
  `createdAt`, `recurring`; optionally `ended`, `otherArmed`, `wakeup`;
  2.1.300+) is the scheduled tasks a session carries over to its
  continuation. A task's prompt reaches the conversation as its own record
  when it fires (`system/scheduled_task_fire`): `runtime-state`.
- `attachment/bash_output_audience_note` (`toolUseID` only) is a note
  rendered for the model next to a Bash result about whom the output is for
  (gated by `CLAUDE_CODE_BASH_OUTPUT_AUDIENCE_NOTE` in 2.1.272); the result
  is its call's own record: `injected-context`.

All of these are still handed on as `Unknown` events that keep their raw
line, and `frame-link`, `artifact-autoreact-ledger` and
`artifact-comment-monitor` are now record types the reader knows
(`CLAUDE_RECORD_TYPES`), so a transcript of only such records is an empty
session rather than a refused file. An attachment kind or record type that
appears later is still handed on the same way and stays `unknown` until it
is decided.

**`queued_command`** is input that reached the model while a turn was
running, recorded as an attachment of the running turn instead of a `user`
record: `attachment.prompt` (a string, or content blocks), `commandMode`
(`prompt`, `task-notification`), `origin.kind` (`human`,
`task-notification`, `coordinator`, `auto-continuation`) and
`source_uuid`. It converts to a user message, the text of its prompt, at
its place in the thread, as a task notification delivered as a `user`
record does. Until FSA2 round E it was `Unknown`, and the prompt was lost.
On nixos-ci-bare-002 none of the 2,281 such prompts is also a `user`
record.

**`pr-link`** (`prNumber`, `prUrl`, `prRepository`, `sessionId`,
`timestamp`) is written by `linkSessionToPR` when Claude Code links the
session to a pull request, and written again as the session goes on ("last
wins"; 423 records in 25 transcripts on nixos-ci-bare-002). It is session
metadata, not a turn, but it is often the only place the transcript names
the PR: on nixos-ci-bare-002, 24 of 25 linked PR URLs occur in no other
record of their transcript (sub-agent transcripts included). Finding the
session behind a PR is what the archive's index is for
(Fleet-Session-Archive.md, Goal 2, §4), so since the FSA2 round E review a
`pr-link` with a `prUrl` converts to a `SessionHeader` that carries only
metadata: an empty session ID and cwd, and `pr_url`, `pr_number` and
`pr_repository` (`ah_core::SESSION_INFO_PR_URL` and its siblings). The AHR
keeps it as a `SessionInfo` event, beside the `SessionInfo` that names the
session (the AHR writer adds that one whenever no event names the session,
`ObservedEventKind::names_session`), and the index text holds the URL. No
native writer writes a `SessionInfo`, so converting the session to a native
transcript again, Claude Code's included, does not carry the link. A
`pr-link` without `prUrl` stays `Unknown`, as `session-metadata`.

**Queued task notifications.** A background task's `<task-notification>`
(`task-id`, `status`, `summary`, and for an agent its `result`) is
enqueued (`queue-operation` `enqueue`), then delivered as a `user` record
(`dequeue`, or `remove` with `delivered_to_agent`), as a `queued_command`,
or, when it is absorbed into a running turn (`remove` with
`absorbed_mid_turn`), as an attachment of that turn's request that Claude
Code does not write to the transcript. On nixos-ci-bare-002, of 2,901
enqueued notification task IDs, 383 are in a `user` record, 97 in a
`queued_command`, and 2,421 only in `queue-operation` records. They stay
`queue-log`, not converted: Claude Code's transcript loader keeps
`queue-operation` as "last-wins" session state (the 2.1.300 bundle's
table), so it never replays one as a message and a resumed Claude Code
session does not see these notifications either; and an `enqueue` is not a
delivery (a notification enqueued and then delivered as a `user` record
would be converted twice). The converted conversation is therefore the one
Claude Code itself resumes. A sub-agent's result is also the last message
of its own transcript, which the import keeps as a session of its own
(FSA3).

## Git Integration

Each entry captures git repository state:

```json
{
  "gitBranch": "main",
  "cwd": "/home/user/projects/my-app"
}
```

This enables:

- Context-aware suggestions based on current branch
- Change tracking across sessions
- Repository-specific conversation history

## Environment Context

### Working Directory Tracking

- `cwd`: Current working directory for each message
- Enables path resolution and context-aware file operations
- Supports multi-project workflows

### Version Information

- `version`: Claude Code version (e.g., "1.0.98")
- `sessionId`: Unique session identifier
- Enables compatibility handling and feature tracking

## Tools and Extensions

Claude sessions capture rich tool interaction data:

### Supported Tool Types

- **File Operations**: Read, Write, Edit, Glob, Grep
- **Command Execution**: Bash commands with full I/O capture
- **Task Management**: TodoWrite for progress tracking
- **Web Operations**: WebFetch, WebSearch
- **IDE Integration**: Diagnostics, code execution
- **Version Control**: Git operations and status

### Tool Call Format

```json
{
  "type": "tool_use",
  "id": "toolu_01N2d64oohHGa5H4BWFrPAam",
  "name": "Bash",
  "input": {
    "command": "find tests -type d -name \"*mock*\"",
    "description": "Find directories with mock in the name"
  }
}
```

### Tool Result Format

Tool results are captured with full context including success/failure status, output data, and metadata for debugging and replay.

## Security and Privacy

### Sensitive Data Handling

- File paths may reveal project structure
- Command outputs may contain sensitive information
- Tool results capture full execution context
- Consider data classification for enterprise deployments

### File Permissions

- Session files should use restrictive permissions (0o600)
- Located in user's home directory (`~/.claude/`)
- Project isolation through directory structure

## Performance Characteristics

### Storage Efficiency

- JSONL format for streamable processing
- Incremental session building
- Efficient for large conversation histories
- Compressed representations where appropriate

### Memory Usage

- Append-only writes for reliability
- Lazy loading of session history
- Bounded memory usage for active sessions

## Usage Examples

### Analyzing Session Files

```bash
# Pretty print session with jq
jq -C . ~/.claude/projects/-Users-zahary-project/session-uuid.jsonl

# Extract all user messages
jq 'select(.type == "user") | .message.content' session.jsonl

# Find tool usage
jq 'select(.type == "assistant" and .message.content[]?.type == "tool_use")' session.jsonl

# Extract performance metrics
jq '.message.usage // empty' session.jsonl
```

### Session Statistics

```bash
# Count messages by type
jq -r '.type' session.jsonl | sort | uniq -c

# Track token usage over time
jq '.message.usage.output_tokens // 0' session.jsonl | awk '{sum += $1} END {print sum}'

# Find longest conversations
find ~/.claude/projects -name "*.jsonl" -exec wc -l {} \; | sort -nr
```

### Programmatic Access

```typescript
// Load session history
interface SessionEntry { /* ... */ }
const session: SessionEntry[] = readSessionFile(path);

// Extract conversation messages
const conversation = session
  .filter(entry => entry.message && !entry.isMeta)
  .map(entry => ({
    role: entry.type,
    content: entry.message.content,
    timestamp: entry.timestamp
  }));

// Analyze tool usage
const toolCalls = session
  .filter(entry => entry.message?.content?.some(c => c.type === "tool_use"))
  .map(entry => /* extract tool data */);
```

## Comparison with Codex Format

### Key Differences

| Aspect             | Codex Format               | Claude Format                                |
| ------------------ | -------------------------- | -------------------------------------------- |
| **Threading**      | Simple linear sequence     | Rich parent-child relationships              |
| **Context**        | Basic session metadata     | Full environment context (git, cwd, version) |
| **Tool Data**      | Function call/result pairs | Rich tool execution context                  |
| **Performance**    | Token counts only          | Detailed usage and caching metrics           |
| **Organization**   | Date-based directories     | Project-based organization                   |
| **Error Handling** | Basic error recording      | Comprehensive error context                  |

### Migration Considerations

- Claude format is more complex but provides richer context
- Codex sessions can be imported with some data loss
- Tool result formats are incompatible and require translation
- Claude's threading model enables more sophisticated conversation analysis

## Claude Code Multi-System Coordination

Claude Code sessions demonstrate sophisticated multi-system coordination where several subsystems work together during active development sessions:

### Coordinated File Systems

During active Claude Code sessions, multiple file systems update in coordination:

1. **Primary Session Recording**
   - Main session file (`session-uuid.jsonl`) grows continuously during conversation
   - New conversation entries append in real-time as tool calls and results are recorded
   - File size increases by ~40KB during typical 60-minute sessions

2. **Todo Management Synchronization**
   - Todo files created when TodoWrite tool is used: `session-uuid-agent-session-uuid.json`
   - Files transition from populated arrays to empty arrays `[]` as tasks complete
   - Real-time task state tracking enables progress visibility throughout session

3. **Analytics Coordination**
   - Statsig session tracking runs parallel to conversation recording
   - Uses separate session ID (e.g., `3063c6db-394a-48cb-bb2c-a888ad0eb6cf`) from conversation ID
   - File timestamps update every few seconds indicating active session monitoring
   - Multiple analytics files coordinate: session tracking, cached evaluations, modification timestamps

4. **Environment Context Capture**
   - Shell snapshots created at session start: `snapshot-zsh-timestamp-id.sh`
   - Captures shell aliases, environment variables, PATH configuration
   - Enables proper tool execution in user's customized development environment

5. **Plugin System Integration**
   - Repository tracking configuration: `~/.claude/plugins/config.json`
   - Initialized as `{"repositories": {}}` for new repositories
   - Provides foundation for future repository-specific customizations

### Cross-System ID Management

The session format uses sophisticated ID coordination across subsystems:

- **Conversation ID**: Used for session recording and todo tracking (shared identifier)
- **Analytics Session ID**: Separate identifier for usage analytics and feature tracking
- **Shell Snapshot ID**: Timestamp-based identifier for environment capture
- **Tool Use IDs**: Unique identifiers for each tool call within the session

### Evidence of Real-Time Coordination

Analysis of active sessions reveals:

- Session files grow continuously during conversation (not batch-written)
- Todo files empty as tasks complete, demonstrating real-time state synchronization
- Analytics files update every few seconds during active use
- Environment context captured at session initialization for consistent tool execution
- Multiple subsystems coordinate through shared session identifiers

This multi-system coordination enables Claude Code to provide comprehensive development support while maintaining detailed audit trails and sophisticated session management capabilities.

## Environment Snapshot Analysis

Claude Code captures comprehensive environment context at session startup through shell snapshot files. These snapshots preserve the user's complete development environment to enable seamless tool execution.

### Shell Snapshot File Format

Environment snapshots (`snapshot-zsh-timestamp-id.sh`) are executable shell scripts that recreate the user's development environment. The file structure follows this format:

```bash
# Snapshot file
# Unset all aliases to avoid conflicts with functions
unalias -a 2>/dev/null || true

# Functions
function_name() {
    # User-defined function body
}

# Shell Options
setopt option_name
setopt another_option

# Aliases
alias -- short_name=full_command
alias -- another_alias='command with args'

# Tool availability checks
if ! command -v tool_name >/dev/null 2>&1; then
  alias tool_name='/path/to/fallback/tool'
fi

# PATH export (single line)
export PATH=/path1:/path2:/path3:...:/pathN
```

### Content Categories Captured

#### 1. Shell Functions

- User-defined functions for development workflows
- Infrastructure management and deployment scripts
- Build system integrations and automation tools
- Git workflow helpers and version control operations
- System administration and utility functions

#### 2. Shell Configuration

- Shell options (`setopt`) for enhanced behavior
- Command aliases for frequently used tools
- Conditional aliases providing fallbacks for missing tools
- Environment variable exports

#### 3. Development PATH

- Complete PATH environment variable preserving:
  - Package manager tool paths (Nix, Homebrew, etc.)
  - Language runtime and toolchain paths
  - Development utility locations
  - System and user-specific binary directories
  - AI coding assistant executables

#### 4. Tool Integration

- Fallback mechanisms for missing development tools
- Environment compatibility across different systems
- Integration with package managers and development environments

### Environment Preservation Benefits

This comprehensive environment capture enables:

1. **Reproducible tool execution**: Commands execute with the user's exact environment
2. **Context-aware operations**: Understanding available tools and workflows
3. **Cross-session consistency**: Maintaining environment state across sessions
4. **Development workflow integration**: Leveraging established practices
5. **Tool compatibility**: Handling missing or alternative tool installations

### Security and Privacy Considerations

Environment snapshots may contain sensitive information:

- Infrastructure hostnames and connection details
- Authentication method configurations
- Personal development practices and workflows
- Project-specific build and deployment configurations
- File system paths revealing project structures

The snapshot format demonstrates Claude Code's sophisticated approach to environment preservation, ensuring seamless integration with existing development workflows while maintaining the user's customized shell environment.

## File Format Evolution

### Version Compatibility

- `version` field enables format evolution tracking
- New tool types can be added without breaking parsers
- Unknown fields are preserved for forward compatibility
- Breaking changes require careful migration planning

### Future Extensions

- Enhanced tool result schemas
- Additional context fields
- Improved compression and storage efficiency
- Real-time collaboration support
