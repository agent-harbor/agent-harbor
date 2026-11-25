# MiniMax Code Session File Format

This page documents how MiniMax Code (`mcode`) stores a session on disk, as
captured from **0.7.6**. It is the M4 deliverable of
`milestones/2026-11-23-MiniMax-Code-Integration.milestones.org`. The captures
come from `mcode exec` runs in a synthetic data dir against a local Anthropic
Messages responder; one run had a turn with a `bash` tool call. Re-verify
every section against each pinned version (M21): the public source lags the
npm build.

## Overview

Each session has its own directory of JSON and JSONL files. A SQLite runtime
database lists the sessions and duplicates their displayed messages.
`messages.jsonl` is the canonical model-facing history: each line is one pi
agent-loop message (`third_party/pi-mono` upstream) with MiniMax
extensions.

## Storage Location

- Data root: `$MINIMAX_DATA_DIR`, default `~/.minimax` (`MAVIS_DATA_DIR` is
  the compat spelling; profiles use `~/.minimax-<profile>`).
- Session directory:
  `<data-dir>/v2/sessions/<YYYY>/<MM>/<DD>/<HH>-<mm>-<ss>-<mmm>-session_<b64>/`
  - The date and time are the session's creation time in **UTC**, to the
    millisecond (`05-53-53-951` for `createdAtMs` 1795499633951). Sessions
    from before the v2 layout use local time.
  - `<b64>` is the session id encoded as unpadded base64url, for example
    `session_bXZzX2QyNzk3NTcyMDdmMjRlODdiYzg3YzUzNzc1MDEzMWY4` for
    `mvs_d279757207f24e87bc87c537750131f8`.
- Index: `<data-dir>/v2/sqlite/runtime-state.sqlite` (WAL mode; `-wal` and
  `-shm` beside it). It holds the `local_runtime_sessions` table, see below.

### Session ID

`mvs_` followed by 32 lowercase hex digits. The same id appears in the
`exec` result (`sessionId`), in ACP (`session/new` → `sessionId`), and in
`--session <id>`, which resumes from any cwd in the same data dir.

### Locating a session

There are three ways to find a session's directory:

1. Read `local_runtime_sessions` (`session_id`, `workspace_dir`,
   `created_at_ms`, …) in `runtime-state.sqlite`.
2. Compute the path from the id and `createdAtMs`.
3. Scan `v2/sessions/*/*/*/` for the directory whose name ends with the
   encoded id. This is the method that needs no SQLite access while `mcode`
   holds the database.

## File Inventory

A headless `exec` turn writes three files:

| File             | Content                                                                   |
| ---------------- | ------------------------------------------------------------------------- |
| `manifest.json`  | Session metadata and the absolute paths of its other files               |
| `messages.jsonl` | Canonical message history, one record per message                        |
| `llm-call.json`  | The last model request's envelope (system prompt, tools, limits)          |

`manifest.json` also names `ledger.jsonl`, `display.jsonl`, `snapshot.json`
and `reports/`. A headless turn creates none of them; whether TUI and ACP
sessions do is not measured yet (M8).

### `manifest.json`

```json
{
  "schemaVersion": 1,
  "sessionId": "mvs_e67cdbdb085f4ebf9ad4be27eb0cee13",
  "createdAtMs": 1795542344684,
  "updatedAtMs": 1795542344684,
  "source": "local-runtime",
  "layout": "v2-final-dated-session",
  "paths": {
    "sessionDir": "<data-dir>/v2/sessions/2026/11/24/17-45-44-684-session_bXZz…",
    "ledger": "<sessionDir>/ledger.jsonl",
    "display": "<sessionDir>/display.jsonl",
    "snapshot": "<sessionDir>/snapshot.json",
    "reports": "<sessionDir>/reports",
    "messages": "<sessionDir>/messages.jsonl"
  }
}
```

The paths are **absolute**. A session copied to another home keeps pointing
at the old one, so the session writer and import (M10) must rewrite them.

## `messages.jsonl`

Each line is one record:

```json
{ "message_id": "msg-…", "turn_id": "turn_<base36>_<suffix>", "message": { … } }
```

`message_id` is `msg-user-v1-<hash>` for a user message and `msg-<hash>`
otherwise. Every message of one turn shares the same `turn_id`. The turn id
is also the `turnId` in the `exec` result.

### User message

```json
{
  "role": "user",
  "content": [{ "type": "text", "text": "<system-reminder>…</system-reminder>\n\nrun the marker command" }],
  "timestamp": 1795542345843,
  "canonicalTextRange": { "startOffset": 1346, "endOffset": 1368 }
}
```

MiniMax Code puts its own reminders in front of the user's text inside the
same text block. `canonicalTextRange` is the character range of what the user
actually typed. A watcher must take the prompt from that range, not from the
whole text.

### Assistant message with a tool call

```json
{
  "role": "assistant",
  "content": [
    {
      "type": "toolCall",
      "id": "toolu_poc_1",
      "name": "bash",
      "arguments": { "command": "echo poc-tool-output", "description": "print a marker" }
    }
  ],
  "api": "anthropic-messages",
  "provider": "custom_provider:agent-harbor",
  "model": "poc-model",
  "usage": { "input": 1, "output": 5, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 6, "cost": { … } },
  "stopReason": "toolUse",
  "timestamp": 1795542346063,
  "responseId": "msg_t"
}
```

The tool-call `id` is the provider's own id: the Anthropic `tool_use.id`,
passed through unchanged. That makes it the AHR event-fusion key (M17). The
same id appears in the MITM-captured request and response.

### Tool result

```json
{
  "role": "toolResult",
  "toolCallId": "toolu_poc_1",
  "toolName": "bash",
  "content": [{ "type": "text", "text": "poc-tool-output\n" }],
  "isError": false,
  "details": {
    "execution": { "status": "succeeded", "reason": "exited", "exitCode": 0 },
    "processOutput": { "stdout": "poc-tool-output\n", "stderr": "", "exitCode": 0, … },
    "fullOutputPath": "<data-dir>/background-tasks/bg_<uuid>/output.log",
    "envSanitized": ["MAVIS_BUILD_ENV", "MAVIS_DATA_DIR", "MAVIS_REGION", "MINIMAX_DATA_DIR", "__MAVIS_RUNTIME_MANAGED"],
    "task_id": "bg_<uuid>",
    …
  },
  "timestamp": 1795542347051
}
```

A command's full output is kept outside the session directory, under
`<data-dir>/background-tasks/bg_<uuid>/output.log`. A session export must
include that directory if the referenced output is to survive.
`envSanitized` lists the variables `mcode` removes from the tool's
environment, including `MINIMAX_DATA_DIR`: a tool command cannot see where
the data dir is.

### Final assistant message

`content: [{ "type": "text", "text": "done after tool" }]` with
`stopReason: "stop"`. An error turn has not been captured yet. The `exec`
result reports a failure as `status` other than `succeeded` (see the adapter's
`parse_output`).

## `runtime-state.sqlite`

The database has 85 tables (0.7.6). The ones a session pipeline touches:

| Table                         | Role                                                                       |
| ----------------------------- | -------------------------------------------------------------------------- |
| `local_runtime_sessions`      | One row per session: `session_id`, `workspace_dir`, `status`, `title`, `created_at_ms`, `record_json` |
| `local_runtime_message_rows`  | The displayed messages (one row each; 3 for the tool-call turn above)      |
| `local_runtime_sessions_fts*` | Full-text search over session metadata                                    |
| `local_runtime_turn_ingress`  | One row per accepted turn                                                  |
| `local_runtime_token_usage`   | Per-call token usage                                                       |
| `local_runtime_session_agent_state` | The last turn and its terminal outcome                               |

So the history exists twice: `messages.jsonl` for the model, and
`local_runtime_message_rows` for display. A writer that trims a session
(M10) must keep the two consistent. Whether `mcode` rebuilds either one from
the other on resume is the M10 measurement.

## Writing a session (measured, M10)

Measured against 0.7.6 by trimming and re-registering real sessions, then
resuming them with `mcode exec --session <id>` against a local responder:

- **`messages.jsonl` is authoritative for the model.** After a trim to turn
  1 of a two-turn session, the resumed turn sends the kept turn and the new
  prompt only; `local_runtime_message_rows` still lists the trimmed turn,
  but only for display.
- **A new session id needs registration.** A session directory that exists
  only on disk is refused with `Session not found`. Two rows make it
  resumable:
  - a `local_runtime_sessions` row, cloned from the source session, with the
    new `session_id`, `record_json.sessionId` and `history_relative_dir`
    (the dated directory relative to `v2/sessions/`);
  - a `local_runtime_pi_history_file_migrations` row marking the history as
    materialized. Without it `mcode` tries to rebuild the history from its
    legacy sources and refuses the turn with "Canonical history
    materialization is ambiguous".

  With both, the forked session resumes at the trimmed point. Agent
  Harbor's hardened foreign-SQLite open refuses this store (its schema calls
  `json_valid()` in a `CHECK`), so writing these rows waits for a decision:
  `issues/2026-11-25-the-foreign-sqlite-hardening-refuses-minimax-codes-runtime-state-store.org`.
- **Crashed runs leave leases.** Each aborted run
  (`issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org`)
  leaves a `v2/runtime-owner-leases/<uuid>.owner` file behind. The startup
  log then reports "startup execution is quarantined". In one home that had
  seen many aborts, runs aborted in streaks of five or more, with or without
  the stale leases present. The leases are not shown to cause the aborts.

## Measurement gaps carried forward


- Whether TUI and ACP sessions write `ledger.jsonl`, `display.jsonl`, `snapshot.json` and `reports/`.
- Whether a trimmed `messages.jsonl` resumes without matching
  `local_runtime_message_rows` and `local_runtime_session_agent_state`
  changes.
- The record shape of an error turn, and of a thinking block (`#thinking`
  model variants).
