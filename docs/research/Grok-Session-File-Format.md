# Grok Session File Format Specification

## Overview

Grok Build CLI (`grok` v0.2.73) persists every conversation under `$GROK_HOME/sessions/` (default `~/.grok/sessions/`). Sessions are grouped by URL-encoded working directory and identified by UUID v7.

**Agent Harbor integration spec:** [`specs/3rd-Party-Agents/Grok-Build.md`](../../specs/3rd-Party-Agents/Grok-Build.md) §Session File Format.

**Status:** Documented from live sessions (2026-06-29). Surgical trim implemented in M10 via `GrokSessionWriter`; empirical `--resume` tolerance validated by structural/round-trip tests.

## Storage Location

```
~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/
```

| Platform | Base directory                           |
| -------- | ---------------------------------------- |
| Linux    | `~/.grok/sessions/`                      |
| macOS    | `~/.grok/sessions/` (under `$GROK_HOME`) |
| Windows  | `%USERPROFILE%\.grok\sessions\`          |

### CWD encoding

- URL-encode the **absolute** cwd (`/` → `%2F`).
- Long paths: slug + hash directory with `.cwd` sidecar file.

### Session ID

- Grok-generated: **UUID v7** (time-ordered).
- Client-supplied: `-s <uuid>` on new sessions only.

## File Inventory

| File                  | Format | Purpose                           |
| --------------------- | ------ | --------------------------------- |
| `chat_history.jsonl`  | JSONL  | Model transcript (fusion primary) |
| `updates.jsonl`       | JSONL  | ACP stream (resume authority)     |
| `events.jsonl`        | JSONL  | Internal telemetry                |
| `summary.json`        | JSON   | Session metadata                  |
| `rewind_points.jsonl` | JSONL  | Filesystem rewind checkpoints     |
| `signals.json`        | JSON   | Usage counters                    |
| `plan.json`           | JSON   | TODO state                        |
| `terminal/*.log`      | text   | Shell tool output by `toolCallId` |

Grok 1.0.52 also writes a `<file>.lock` beside `summary.json`,
`chat_history.jsonl`, `updates.jsonl` and `rewind_points.jsonl`, and further
files in a session directory (`events.jsonl`, `prompt_context.json`,
`system_prompt.txt`, `tool_definitions.json`, `usage.json`,
`title_refresh_idx`). In the sessions root it writes
`<url-encoded-cwd>/prompt_history.jsonl`, one per working directory, and
`session_search.sqlite` (see below). These were seen in a structural survey
of the fleet's stores on 2026-10-22, which recorded file names and key names
only.

### Sessions without a transcript

Grok writes `summary.json` when a session starts, and `chat_history.jsonl`,
`updates.jsonl` and the other files only once the session has a message. A
session that was started and then left without a prompt keeps a directory
that holds only `summary.json`, with `num_messages` and `num_chat_messages`
both `0`. On the fleet these are most session directories. On every Linux
host of the 2026-10-22 survey, every directory that held only a summary
counted zero messages, and no summary that counted messages lacked its
`chat_history.jsonl`. One host also had an empty session directory.

Agent Harbor reads such a directory from its summary
(`grok_sessions_without_transcript` in
`crates/ah-agents/src/session_watchers/store_layout.rs`). If both counts are
zero, it is an empty session with nothing to convert. If either count is not
zero, the session's transcript is missing, which `ah session-file audit`
reports as a failure (`read:transcript-missing`). Session discovery lists
only `chat_history.jsonl`, so a directory with only a summary is never
listed, searched or converted.

### Transcripts without a prompt (Grok 1.0.77)

Grok 1.0.77 writes `chat_history.jsonl` when a session starts, not with its
first message: the `system` record, and usually a synthetic `user` record
with the skill and memory listing (`synthetic_reason: "system_reminder"`,
see below) right after it. A session left before its first prompt keeps a
transcript of only these records, and its `summary.json` counts
`num_messages` 0 and `num_chat_messages` 1 (the system record). On m1-mini
(FSA2m audit of 2026-11-16, 254 transcripts) 125 transcripts held only the
`system` record and 121 only it and the reminder. Every record of such a
transcript is one the reader knows and converts to no event, so it is an
empty session (Native-Session-Migration.md R2), as a summary-only directory
is; before FSA2m's fix the import refused it as a conversion without
conversation events. A session directory of 1.0.77 also holds
`events.jsonl`, `prompt_context.json`, `system_prompt.txt` and
`title_refresh_idx`, and sometimes `announcement_state.json`, `plan.json`,
`plan_mode.json`, `resources_state.json` and the
`<file>.<uuid>.tmp` of an atomic rewrite in progress; none is read.

### `session_search.sqlite`

`~/.grok/sessions/session_search.sqlite` is Grok's own index for searching
sessions. It has a `meta` table (`session_search_schema_version`,
`bootstrap_claimed_at`, `last_bootstrap_at`) and a `session_docs` table
(`session_id`, `cwd`, `updated_at`, `title`, `content`, `content_hash`, and
in newer stores `last_indexed_offset`). An external-content FTS5 table,
`session_docs_fts`, indexes `title` and `content`, and triggers keep it in
step with `session_docs`. The index is derived from the transcripts, it
holds no transcript of its own, and it can be empty while transcripts exist.
Agent Harbor never reads it, and the audit counts it as
`not-a-session:search-index`.

## `chat_history.jsonl`

### Entry types

| `type`              | Purpose                                      |
| ------------------- | -------------------------------------------- |
| `system`            | System prompt (line 1)                       |
| `user`              | User messages (text blocks)                  |
| `reasoning`         | Thinking blocks                              |
| `assistant`         | Model text + optional tool_calls             |
| `tool_result`       | Tool output                                  |
| `backend_tool_call` | A tool the xAI API ran itself (`web_search`) |

Agent Harbor's reader (`GrokSessionWatcher`) converts `user`, `reasoning`
with summary text, `assistant`, `tool_result` and `backend_tool_call`. It
converts the rest to no event, each for a reason that the import audit
counts it under as `ignored` (`GrokSessionWatcher::no_event_reason`):
`system` is `instructions`, a `reasoning` record with no summary text (only
`encrypted_content`) is `unreadable-reasoning`, and a `user` record without
text is `empty-content`. Any other type is handed on as `Unknown`.

### Synthetic user records

Grok 1.0.77 writes context for the model as `user` records too. Those it
writes itself carry `synthetic_reason`; the user's own records do not, and
1.0.77 wraps the prompt in `<user_query>…</user_query>` and may add
`prompt_index`. The reader tells them apart (`user_record_kind` in
`crates/ah-agents/src/session_watchers/grok.rs`):

| `user` record                                                                                                                             | Reader                       |
| ----------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `synthetic_reason: "system_reminder"` (`<system-reminder>` block)                                                                         | no event, `injected-context` |
| `synthetic_reason: "task_completed"` (a background task's notice)                                                                         | no event, `injected-context` |
| `synthetic_reason: "project_instructions"` (instruction files)                                                                            | no event, `instructions`     |
| text opening with `<user_info>` (environment, `<rules>`, `<user_rule>`) and holding no `<user_query>`, with or without `synthetic_reason` | no event, `injected-context` |
| `synthetic_reason: "compaction_meta"` otherwise (the summary that replaces the compacted history)                                         | `UserMessage`, as written    |
| no `synthetic_reason`                                                                                                                     | `UserMessage`                |
| any other `synthetic_reason`                                                                                                              | `Unknown`                    |

The `<user_info>` block is written before the first prompt and again after a
compaction. A `<user_info>` record that also holds a `<user_query>` (the
prompt with its context in front, as Cursor writes it) converts, so the
prompt is never dropped with the context. Before FSA2m every one of these converted to a `UserMessage`, so
a reminder or the environment block counted as a prompt in the index text.
The shapes are from the m1-mini survey of 2026-11-16 (key names, value
kinds, the `synthetic_reason` values and the leading tag names only).

### Backend tool call structure

Grok 1.0.52 writes one record when a server-side tool has finished; FSA1
found two, both web searches, on gpu-server-002:

```json
{
  "type": "backend_tool_call",
  "kind": {
    "tool_type": "web_search",
    "id": "ws_…",
    "status": "completed",
    "action": {
      "type": "search",
      "query": "…",
      "sources": [{ "type": "url", "url": "https://…" }]
    }
  }
}
```

The record is both the call and its completion, so it converts to both, as
Codex's hosted `web_search_call` does: a `ToolUse` of `tool_type` with the
`kind.id` (or `grok-backend-<offset>`) and the action without its
`sources` as arguments, and its `ToolResult`, the sources' URLs one per
line, or the status when there are none (an error when it is `failed` or
`error`). Until FSA2 round E it was `Unknown`.

### Tool call structure

```json
{
  "type": "assistant",
  "content": "Reading the spec.\n",
  "tool_calls": [
    {
      "id": "call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC",
      "name": "Read",
      "arguments": "{\"path\":\"milestones/Grok-Build-Integration.milestones.org\"}"
    }
  ],
  "model_id": "grok-composer-2.5-fast"
}
```

### Tool result structure

```json
{
  "type": "tool_result",
  "tool_call_id": "call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC",
  "content": "#+TITLE: Grok Build CLI Integration Milestones\n…"
}
```

### Reasoning structure

```json
{
  "type": "reasoning",
  "id": "rs_dbecf732-c54d-9a8d-87e1-78df2c766c89",
  "summary": [{ "type": "summary_text", "text": "…" }],
  "encrypted_content": "…",
  "status": "completed"
}
```

## `updates.jsonl`

ACP `session/update` notifications. Key `sessionUpdate` values:

- `user_message_chunk`
- `agent_thought_chunk`
- `agent_message_chunk`
- `tool_call` — includes `toolCallId`, `title`, `rawInput`
- `tool_call_update` — progress; `status: "completed"` marks done

## `events.jsonl`

Telemetry only. Notable types: `turn_started`, `phase_changed`, `first_token`, `tool_started`, `tool_completed`, `permission_requested`, `permission_resolved`.

**Limitation:** `tool_started` / `tool_completed` use `tool_name` without `tool_call_id`.

## `summary.json`

```json
{
  "info": { "id": "019f139d-fb6a-7000-9a7e-c72159670611", "cwd": "/path/to/project" },
  "session_summary": "…",
  "created_at": "2026-06-29T13:42:28.471164872Z",
  "updated_at": "2026-06-29T13:42:38.962052050Z",
  "num_messages": 47,
  "num_chat_messages": 17,
  "current_model_id": "grok-composer-2.5-fast",
  "chat_format_version": 1,
  "session_kind": "subagent"
}
```

## `rewind_points.jsonl`

```json
{
  "prompt_index": 0,
  "created_at": "2026-06-29T12:52:45.913142451Z",
  "file_snapshots": { "path/to/file": { "path": "…", "content": "…" } },
  "after_snapshots": {}
}
```

## Resume Semantics

| Command                     | Effect                                   |
| --------------------------- | ---------------------------------------- |
| `grok -c` / `--continue`    | Latest session for cwd                   |
| `grok -r <id>` / `--resume` | Specific session; errors if missing      |
| `--fork-session`            | Copy history to new ID (with `-r`/`-c`)  |
| `-s <uuid>`                 | New session with fixed UUID (not resume) |

## AHR Event Fusion Mapping

| AH event     | Grok source                                                                   |
| ------------ | ----------------------------------------------------------------------------- |
| `ToolUse`    | `chat_history.jsonl` → `assistant.tool_calls[].id`                            |
| `ToolResult` | `chat_history.jsonl` → `tool_result.tool_call_id`                             |
| `Thinking`   | `chat_history.jsonl` → `reasoning` or `updates.jsonl` → `agent_thought_chunk` |
| `Message`    | `chat_history.jsonl` → `user` / `assistant` (no tools)                        |

**Correlation key:** full `tool_calls[].id` string (includes `-composer_call_*` suffix).

## Update Timing

1. `updates.jsonl` — streaming (earliest tool signal)
2. `events.jsonl` — synchronous with execution
3. `chat_history.jsonl` — post-tool batch append
4. `summary.json` — turn boundary

## Surgical Trim Notes (M10)

- Trim at JSONL line boundaries via `GrokSessionWriter::trim_session_file`.
- Keep `assistant` + all matching `tool_result` lines paired (dangling tool synthesis on trim).
- AHR-synthesized forks write `chat_history.jsonl` plus Grok companion files
  (`summary.json`, `updates.jsonl`, `rewind_points.jsonl`) under the encoded
  cwd / UUID session directory. Resume-home preparation preserves existing
  companion files already in the target session directory; otherwise AH creates
  empty update/rewind files rather than fabricating streaming update events.
- Production writer: `crates/ah-agents/src/grok_session/session_writer.rs`.
- Registered on `SessionForker` via `register_production_session_writers`.

## References

- Bundled: `~/.grok/docs/user-guide/17-sessions.md`
- Agent spec: `specs/3rd-Party-Agents/Grok-Build.md`
- AHR fusion: `specs/AHR-Event-Fusion.md`
