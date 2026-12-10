# ZCode Session Store Format

## Overview

ZCode (`zcode`, Z.ai's agent, [github.com/zai-org/ZCode](https://github.com/zai-org/ZCode))
keeps every CLI session in **one SQLite database**, not in per-session files.
Its conversation tables follow OpenCode's layout (a `session` row, `message`
rows and `part` rows whose payload is a JSON `data` column), with ZCode's own
additions around them.

Everything below was measured on 2026-11-24 with the CLI built from tag
`v4.0.0`, which reports version `0.18.0` (build notes:
[Zai-ZCode.md § Measured behaviour](../../specs/3rd-Party-Agents/Zai-ZCode.md)).
The session ran headlessly (`zcode --prompt … --output-format json --mode
yolo`) in a throwaway home against a local Anthropic Messages responder that
scripted one `Read` call and then a text reply. The schema is undocumented
upstream and may change between versions; `schema_migration` records the
migrations a database has applied (26 at this version, the last
`0026_dwf_run_parent_session_index`).

This document is milestone M4 of
[the ZCode campaign](../../milestones/2026-11-23-Zai-ZCode-Integration.milestones.org).

## Location

| Path (under the ZCode data root)    | What                                     |
| ----------------------------------- | ---------------------------------------- |
| `.zcode/cli/db/db.sqlite`           | the session store                        |
| `.zcode/cli/db/db.sqlite-wal/shm`   | its write-ahead log while a process runs |
| `.zcode/cli/log/zcode-<date>.jsonl` | the CLI's own log                        |

The data root is `ZCODE_DATA_BASE_DIR`, else `HOME` (`USERPROFILE` on
Windows). Agent Harbor's adapter sets all three to the launch home, so an
`ah zcode` session's store is `<launch home>/.zcode/cli/db/db.sqlite`; an
`ah zcode` launch from the managed home puts it under
`$AH_HOME/agents/zcode/`.

The database runs in **WAL mode** (`pragma journal_mode` → `wal`). While
ZCode runs, recent rows may exist only in `db.sqlite-wal`; they are
checkpointed into `db.sqlite` when the process exits. A reader must therefore
open the database through SQLite (read-only, with the `-wal`/`-shm` files
beside it) rather than parse the main file, and a copy for forking must be
taken through SQLite too, with the online backup API: files copied one after
the other while ZCode runs can pair a `db.sqlite` and a `-wal` from different
moments.

## Tables

| Table                                                                           | Holds                                                                   |
| ------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| `session`                                                                       | one row per session: id, directory, title, version, outcome, times      |
| `message`                                                                       | one row per message, `data` = JSON (role, model, semantics, …)          |
| `part`                                                                          | one row per message part, `data` = JSON (text, tool, step markers, …)   |
| `session_entry`                                                                 | typed per-session runtime records (`runtime/model_selection`, …)        |
| `session_input`                                                                 | queued/admitted user inputs (`startNow`, `guide`, `queue` deliveries)   |
| `todo`, `permission`                                                            | the session's todo list and permission grants                           |
| `tool_usage`, `turn_usage`, `model_usage`                                       | accounting                                                              |
| `dwf_*`, `workflow_*`                                                           | ZCode's workflow engine                                                 |
| `session_purge`                                                                 | deletions in progress; triggers refuse writes to a session being purged |
| `schema_migration`, `zcode_database_identity`, `local_setting`, `input_history` | bookkeeping                                                             |

### `session`

Key columns: `id` (`sess_<uuid>`, the id `--resume` takes), `slug` (equal to
the id here), `directory` (the working directory), `version` (the CLI
version, `0.18.0`), `title` (the first input by default, `title_source`),
`task_type` (`interactive`), `parent_id` (a forked session's parent),
`revert`, `time_created` / `time_updated` (epoch milliseconds),
`last_outcome` (`completed`).

### `message`

```sql
CREATE TABLE message (
  id text primary key,                 -- msg_<base36 time>_<uuid>
  session_id text not null references session(id) on delete cascade,
  time_created integer not null,
  time_updated integer not null,
  data text not null,                  -- JSON
  sequence integer                     -- per-session order, filled by a trigger
);
```

`sequence` is the conversation order. A one-turn session with one tool call
held eight messages:

| sequence | role        | `data.semantics.kind` | visibility                                                                      |
| -------- | ----------- | --------------------- | ------------------------------------------------------------------------------- |
| 0        | `user`      | `user_prompt`         | (the operator's prompt)                                                         |
| 1–5      | `user`      | `system_reminder`     | `metadata.visibility: model-only` (environment, date, skill and agent listings) |
| 6        | `assistant` | `assistant_response`  | the step that called `Read`                                                     |
| 7        | `assistant` | `assistant_response`  | the step that replied                                                           |

Each model step is its own assistant message; both carry `parentID` (the user
prompt they answer), `modelId`, `providerId`, `mode` (`yolo`), `planEnabled`,
`path.cwd` / `path.root` and `time.created` / `time.completed`. A reader that
reconstructs the visible transcript skips messages whose
`metadata.visibility` is `model-only` (or whose
`semantics.uiVisibility` is `hidden`).

### `part`

```sql
CREATE TABLE part (
  id text primary key,
  message_id text not null references message(id) on delete cascade,
  session_id text not null,
  time_created integer not null,
  time_updated integer not null,
  data text not null,                  -- JSON, discriminated by "type"
  sequence integer                     -- per-message order
);
```

Observed part types (`data.type`), in message order:

```json
{"type": "text", "text": "say ok", "time": {"start": 1795533660676, "end": 1795533660676}}

{"type": "step-start"}
{"type": "tool", "callID": "toolu_capture_read_1", "blockIndex": 0, "tool": "Read",
 "metadata": {},
 "state": {"status": "completed",
           "input": {"file_path": "/workspace/notes.txt"},
           "output": "1\tThe code word is marigold.\n2\t",
           "title": "Read",
           "metadata": {"schemaVersion": 1, "serialization": {"truncated": false, …},
                        "readFileState": {…}}}}
{"type": "step-finish", "reason": "tool-calls", "cost": 0,
 "tokens": {"total": 6, "input": 1, "output": 5, "reasoning": 0,
            "cache": {"read": 0, "write": 0}}}

{"type": "step-start"}
{"type": "text", "text": "ok", "blockIndex": 0, "time": {"start": …, "end": …}}
{"type": "step-finish", "reason": "stop", …}
```

(Paths shortened; the stored `file_path` is the absolute path the model sent.)

- **The tool call id is the provider's**: `callID` is the `tool_use` id of the
  model's response (`toolu_capture_read_1` was scripted by the responder). It
  is what ties a tool part to the provider request/response pair, and so to
  Agent Harbor's observed tool events.
- The tool's input and result live together in one part: `state.input`,
  `state.output` and `state.status` (`completed` here; OpenCode's lifecycle
  also has `pending`, `running` and `error`).
- `step-finish.reason` is the provider stop reason mapped to `tool-calls` or
  `stop`, with the step's token usage.

### `session_entry`

Typed runtime records, `type` + JSON `data`: `runtime/model_selection`
(`{"modelSelection": {"providerId", "modelId", "options": {"reasoningLevel"}}}`),
`runtime/execution_state` (`{"mode": "yolo", "planEnabled": false}`) and
`runtime/prompt_snapshot` (the system prompt and model the turn was sent with).

## What the model is sent on resume

`zcode --resume <sess_…> --prompt …` rebuilds the provider history from these
rows: the user prompt (with its model-only reminders folded into the first
user message as text blocks), each assistant step as an assistant message
(`tool_use` blocks from `tool` parts), and each tool result as a `tool_result`
block in the following user message, then the new prompt.

## Watcher source (decision)

**Read-only SQLite polling** of `message` and `part` by `sequence`, opened
through SQLite so rows still in the WAL are seen. The alternative,
`--output-format stream-json`, exists only for headless turns, while the TUI
is the main mode Agent Harbor launches; the store serves both. A watcher keys
on `session.id`, orders by `message.sequence` then `part.sequence`, and treats
a `tool` part as finished once `state.status` is terminal. OpenCode's SQLite
watcher (`session_watchers/opencode.rs`) reads the same message/part shape
and is the starting point for campaign M8.

## Trimming for forking (measured)

On a **copy** of the home (the store and its WAL files together), deleting the
last assistant message with foreign keys on
(`pragma foreign_keys=on; delete from message where id=…`) also deletes its
parts through `on delete cascade`. `zcode --resume <same id> --prompt "say
again"` then continued the session: the provider request held the user
prompt, the `Read` `tool_use` and its `tool_result`, and the new prompt, and
not the deleted reply. Trimming whole messages from the end is therefore
enough for a fork; the session id stays the same in the copy. Writes must not
target a session listed in `session_purge`, whose triggers abort them.

The writer is `crates/ah-agents/src/zcode_session/` (campaign M10). It trims a
copy of the recorded store, taken with the online backup API over a read-only
connection (one state of the store, its `-wal` included, even while ZCode
writes it): only the forked session is kept, and the parts and messages past
the fork point are deleted. A store it synthesizes from a timeline is built on
a **schema template**, which the binary makes itself:
`zcode --resume <absent id> --prompt …` in an empty home migrates a store and
exits with `Session not found` before any model request.
Each model step is written as its own assistant message (`step-start`, its
text, at most one `tool` part, `step-finish`). A synthesized session also needs
its `runtime/model_selection` entry, with a reasoning level: a resume takes its
model only from that entry. Without it, ZCode restores the history but refuses
to send ("Select a model before sending a message"), even when
`provider_config.json` has a default model. A call that never finished gets
the result ZCode's own resume gives a part left `pending` or `running`:
`[Tool execution was interrupted before resume]`
(`session-history-hydrator.ts`).
`zcode_session_fork_resume` resumes such a trimmed store with the real binary.

## Limitations

- One database holds every session of a home; the watcher must filter by
  session id, and a fork works on a copy of the whole store.
- The schema is ZCode's private one (26 migrations at 0.18.0). A reader should
  check `schema_migration` and refuse an unknown newest migration rather than
  misread rows.
- Only a headless session was captured. TUI sessions, interrupted turns,
  failed tools and sub-agents (`parent_id`) still need their own captures.
