# Grok Session File Format Specification

## Overview

Grok Build CLI (`grok` v0.2.73) persists every conversation under `$GROK_HOME/sessions/` (default `~/.grok/sessions/`). Sessions are grouped by URL-encoded working directory and identified by UUID v7.

**Agent Harbor integration spec:** [`specs/Public/3rd-Party-Agents/Grok-Build.md`](../Public/3rd-Party-Agents/Grok-Build.md) §Session File Format.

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

## `chat_history.jsonl`

### Entry types

| `type`        | Purpose                          |
| ------------- | -------------------------------- |
| `system`      | System prompt (line 1)           |
| `user`        | User messages (text blocks)      |
| `reasoning`   | Thinking blocks                  |
| `assistant`   | Model text + optional tool_calls |
| `tool_result` | Tool output                      |

### Tool call structure

```json
{
  "type": "assistant",
  "content": "Reading the spec.\n",
  "tool_calls": [
    {
      "id": "call-34116d87-1e40-444a-bd34-fd7f1f1a088d-composer_call_fyBcC",
      "name": "Read",
      "arguments": "{\"path\":\"specs/Public/Grok-Build-Integration.milestones.org\"}"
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
- Agent spec: `specs/Public/3rd-Party-Agents/Grok-Build.md`
- AHR fusion: `specs/Public/AHR-Event-Fusion.md`
