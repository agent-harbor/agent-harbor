<!-- cspell:words uuidv -->

# Muse Session File Format

## Overview

Muse Code (`muse`, Meta's terminal coding agent; 1.4.8, build `d1d1e4cfeb`,
MSP schema fingerprint
`sha256:4e3200c3c9dc0cd7919d11022630d43f9bc1c5cdda375381e90b0183b5665069`)
keeps one durable event log per session, `session.jsonl`. It is the source of
truth for the session (MSP's `Session.path`); the MSP view cache and the
session index are derived from it.

**Agent Harbor integration spec:**
[`specs/3rd-Party-Agents/Muse.md`](../../specs/3rd-Party-Agents/Muse.md)
("Where are chat sessions stored?", "What is the format of the persistent chat
sessions?").

**Reader:** `crates/ah-agents/src/session_watchers/muse.rs`
(`MuseSessionWatcher`, `MuseRecordParser`); `ah session-file … --agent muse`
(read-only, `SessionFileAgent::Muse`).

**Status:** documented from logs the real binary wrote in a synthetic HOME
(file credential backend, invented `META_API_KEY`, no account) on 2026-10-27:
offline with `--provider echo`, and against the scenario LLM mock
(`llm-api-proxy test-server --agent-type muse`) for tool calls, approvals and
questions. All content quoted here and in the fixtures is invented.

**Fixtures:** `crates/ah-agents/tests/fixtures/muse/1.4.8/` —
`echo/session.jsonl` (two echo turns of one session, the second through
`exec --session-id`) and `tools/session.jsonl` (one turn of the scenario
`tests/scenarios/e2e/muse-session-tools.yaml`: a successful `read_file`, a
`read_file` of a missing file and a `write_file`). `fixtures.json` beside
them records the version, the schema fingerprint and the exact commands. The
synthetic HOME prefix was rewritten to `/home/muse-fixture` in plain records;
transaction frames were left byte for byte (they held no path).

## Storage location

```text
${XDG_DATA_HOME:-$HOME/.local/share}/muse/sessions/<YYYY>/<MM>/<DD>/<session-uuidv7>/session.jsonl
```

macOS uses the same XDG layout, not `~/Library/Application Support`. A child
session (a subagent, or a reminder agent when reminders are on) writes a log
of the same format under its parent's directory:
`<session-uuidv7>/subagent/<child-uuid>/session.jsonl`.

Beside the log, in the session directory: `.session.lock` (writer lock),
`cli-<uuid>.log` (per-process tracing), `cron.db`,
`session.peer-history.sqlite3`, `approval-review/`. Outside it, under the data
root: `session-index.db` (SQLite, lists sessions for `session/list`, the picker
and `resume --last`), `sessions/.msp-view-v1/<id>/` (rebuildable MSP view
cache) and `rewind-progress-v2/`.

`infer_agent_type_from_path()` recognises any `…/muse/sessions/…/session.jsonl`
as Muse.

### Session id

The directory name, a UUIDv7, is the session id; it is also the `stream.id` of
every session-stream record. `exec --session-id <id>` reuses it (a resumed
process appends to the same log).

## Line envelopes

`session.jsonl` is JSON Lines with two kinds of line.

### Records

The envelope `muse exec --json` also streams on stdout:

```json
{
  "schema_version": 1,
  "id": "<uuidv7>",
  "stream": { "kind": "session", "id": "<session-uuid>" },
  "sequence": 22,
  "recorded_at": 1793116740929553,
  "record_type": "event",
  "durability": "durable",
  "causation_id": null,
  "payload_type": "runtime.session",
  "payload_schema_version": 1,
  "payload": { "kind": "run", "run_id": "<uuid>", "event": { "kind": "started", "prompt": "…" } }
}
```

- `recorded_at` is in microseconds since the Unix epoch.
- In the log, every record is on the **session** stream and `durable`;
  `sequence` numbers the session stream from 1 without a gap, across plain
  lines and frame children (both fixtures: 1..87 and 1..105). The run, task
  and ephemeral records `exec --json` prints on stdout (`run.output.delta`,
  `turn.input.user`, `task.lifecycle.*`, `run.terminal.completed`, …) are
  **not** in the log; the log holds their session-stream projections
  (`runtime.session` with `payload.kind` `run` or `task`, carrying
  `source_run_record_id` / `source_run_record_sequence`).

### Transaction frames

```json
{
  "retained_frame": "session_permission_transaction",
  "frame_schema_version": 1,
  "outer_log_ordinal": 1,
  "transaction_id": "<uuidv7>",
  "children": [
    { "child_index": 0, "record_json": "{…a record, as an escaped string…}" },
    { "child_index": 1, "record_json": "{…}" }
  ],
  "content_sha256": "sha256:<hex>"
}
```

A frame commits several records atomically. Its children are full records,
ordered by `child_index`, and take their place in the session `sequence`. In
1.4.8 only `session_permission_transaction` frames were seen, carrying the
permission records (`permission_format_declared` +
`permission_profile_committed` at session start; `permission_command_settled`
on a resume). `content_sha256` is not a plain SHA-256 of the children's
`record_json` (concatenated, newline-joined or as the serialized `children`
array) — the input is unknown — so a reader cannot re-hash a frame it edits.

The reader unwraps a frame and reads its children exactly like plain records
(`records_of_line`).

## Record catalogue

Every `payload_type` and `runtime.session` kind seen in 1.4.8 logs, with what
the reader makes of it. Records marked with a reason convert to no event by
design; the import audit (`ah session-file audit`) counts them as `ignored`
under that reason (`MuseSessionWatcher::no_event_reason`). A record of any
other type becomes an `Unknown` event, so format drift is visible.

### The conversation

| Record (`payload_type` → `payload.kind` / `event.kind`)       | Event                                                                                                                                                                                                           |
| ------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `runtime.session.metadata` (first one)                        | `SessionHeader`: session id = `stream.id`, cwd = `record.workspace_root`, metadata = `record` (`provider_id`, `build.sha`, `build.semver`, `web_search_mode`, `tool_surface_version`)                           |
| `runtime.session` → `run` / `started`                         | `UserMessage` (`prompt`)                                                                                                                                                                                        |
| `runtime.session` → `run` / `assistant_message_committed`     | `AgentMessage` (`text`; `phase: "commentary"` marks a message sent beside tool calls, still an agent message)                                                                                                   |
| `runtime.session` → `run` / `assistant_tool_calls_committed`  | one `ToolUse` per `tool_calls[]`: `name`, `tool_id` = `call_id` (the provider's function-call id; `id` is the provider item id `fc_…`, used only when `call_id` is missing), `args` parsed from the JSON string |
| `runtime.session` → `run` / `tool_result_batch_committed`     | one `ToolResult` per `results[]`: `tool_id` = `tool_call_id`, `content` = `text`, `is_error` (below)                                                                                                            |
| `runtime.session` → `run` / `reasoning_committed` with `text` | thinking `AgentMessage` (`text`); without text (only `encrypted_content`) no event, `unreadable-reasoning` (1.4.8+, FSA2m)                                                                                      |

Tool calls of one model step are committed together, before they run, and
their results together, after the whole batch — so a `ToolUse` always precedes
its `ToolResult`, and the results of parallel calls arrive at once.

`is_error` is true when the tool did not complete:

- its `tool_batch.effect.terminal` has `outcome.kind: "failed"` (written
  before the result batch; the result text is then
  `tool failed: <error>`);
- its task (linked to the call by `tool_batch.effect.started` or an approval
  request, both of which carry `task_id` and the call id) ends `failed` or
  `cancelled` — an aborted approval or a cancelled run;
- failing those records, the text is `tool failed: …`, `tool cancelled` or
  `tool approval cancelled`.

A `request_user_input` question that was not answered is not an error: its
result is the tool's JSON (`{"status":"cancelled","answers":[],…}`).

Reasoning: no reasoning record was produced. Neither the echo provider nor the
mock's Muse dialect sends reasoning, and `goal_usage_attribution` reports
`reasoning_tokens: 0`; how Muse logs reasoning summaries from Meta's real
endpoint is open (the live capture of campaign M9).

### Session state (`session-metadata`)

`runtime.session.metadata` (the later ones: one per process that opens the
session), `runtime.session.route_facts`, `runtime.session.capture_selection`,
`runtime.mcp_tool_identity_catalog`, `runtime.session_start.intake_v3`,
`run.model.configured` (provider, profile, model id and label),
`session.opened.observed` (`resume`, `security_mode`, `credential_backend`,
`keychain_fallback_reason`, free bytes), `session.started`, `session.resumed`
(`prior_turn_count`), `session.name.changed` (the allocated name, e.g.
`gray-dwarf`), `session.end` (`exit_reason`, `uptime_ms`, resource peaks),
`session.workspace_branch.observed`, `session.startup_phases.observed`, and
`runtime.session` of kinds `agent_tree_initialized` and `security_mode`.

### Permission profile (`runtime-state`)

`runtime.session.permission_format_declared`,
`runtime.session.permission_profile_committed` (the resolved filesystem and
network rules), `runtime.session.permission_command_settled`,
`runtime.approval_reconfigure`.

### Seen first on m1-mini (FSA2m, 1.4.8 and 1.4.14)

The m1-mini audit of 2026-11-16 found three records the 1.4.8 catalogue did
not have (structure read in place: key paths and value kinds):

- `command.invoked` (`payload.kind: "command_invoked"`, `payload.record`:
  `command`, `session_id`, `schema_version`): a slash command the user ran
  in the TUI, by name only (all 103 on m1-mini were `/usage`); no
  arguments and no reply are logged. A local UI command, like Claude
  Code's `system/local_command`: `ui-notice`. A session that only ran it
  holds its header and its own records, so it is an empty session; before
  FSA2m the record was `Unknown` and the import refused those 103 sessions.
- `session.resource_pressure.observed` (`payload.kind:
"resource_pressure"`, `payload.record`: `level`,
  `load_avg_1m_hundredths`, `rss_tree_bytes`, `session_id`): the host's
  load and the session's memory when they crossed a threshold:
  `telemetry`.
- `runtime.session` → `run` / `reasoning_committed` (`message_id`,
  `provider_item_id`, `response_id`, `encrypted_content`, `text`): the
  model's reasoning item. On m1-mini every one had empty `text` and an
  encrypted body: `unreadable-reasoning`. One with text converts to a
  thinking `AgentMessage`.

### Input queue (`queue-log`)

`runtime.command_intake.received` (the `turn_submit` command, with the
prompt), `runtime.command_intake.session_name.received`,
`runtime.command_intake.settled`, `runtime.user_intent.accepted` (the prompt
again, as model messages), `runtime.user_intent.materialized`,
`runtime.retained_fact`. The prompt is converted once, from the run's
`started` event.

### Tasks and effects (`telemetry`)

`runtime.session.task` and `runtime.session` of kind `task` (`proposed`,
`accepted`, `scheduled`, `side_effect_intent`, `started`, `status`, `output` —
a tool's output chunk, the same text as its result — `tool_output_ref`,
`completed`, `failed`, `rejected`, `cancelled`), `runtime.session.task_source_committed`,
`tool_batch.effect.started` / `.terminal` (per tool: `call_id`, `tool_name`,
`parallel_profile`, outcome), `approval_wait.effect.started` / `.terminal`,
and the run events `model_completed` (usage, `finish_reason`, model),
`goal_usage_attribution`, `resource_usage_sampled`, `task_stream_linked`.

### Model requests (`api-request-log` and `instructions`)

`api-request-log`: run events `provider_request_options_configured`,
`model_input_trace_recorded` (request digests and message counts, not the
messages), `model_response_created`.

`instructions`: run events `model_request_configured` (the base instructions
and the active tool set), `context_block_diagnostic`, `context_block_updated`
(system reminders such as the session identity, which names the log's path).

### UI and turn records

- `ui-notice`: run events `hook_run_started` / `hook_run_terminal` (a hook's
  key, event, plugin origin, status, exit code, captured stdout/stderr),
  `user_input_prompt_requested` / `user_input_prompt_settled` (a
  `request_user_input` question and its outcome, e.g. `cancelled` /
  `headless_auto_resolve`), and `runtime.session` of kind `approval`
  (`requested`: the tool, its raw arguments and the approval subject;
  `decision_applied`: `decision`, `policy_result`).
- `injected-context`: run events `reminder_proposal`,
  `reminder_reconciler_outcome`, `skill_reminder_decision`,
  `memory_reminder_child_session_linked`.
- `turn-boundary`: run event `terminal` (`terminal: completed|cancelled|…`,
  `reason`, `turn_duration_ms`).
- `error-notice`: run event `run_fatal_error_classified`.
- `empty-content`: a `started` run event without a prompt, an
  `assistant_message_committed` without text.

A session opened and closed without a turn (seen once in the FSA8 dry run:
session metadata, the two permission records, `session.opened.observed`,
`agent_tree_initialized`, the session-name command, `runtime.session.task`
records, `session.name.changed` and `session.end`, and no `run` event) yields
only its header. Because every record either has a reason above or becomes
an `Unknown` event, such a log is an empty session
(Native-Session-Migration.md R2), and the import excludes it as `empty`.

### Approvals

Captured with the mock (scripted `bash` call, `exec --approval-mode untrusted`,
nobody to answer): the log gains
`runtime.session` → `approval` / `requested`, `approval_wait.effect.started`,
and — when the run is interrupted — `approval` / `decision_applied`
(`decision: "abort"`, `policy_result: "deny"`),
`approval_wait.effect.terminal` (`cancelled`), the task's `cancelled` event
and a result `tool approval cancelled`. A headless `exec` **waits
indefinitely** for an approval nobody can give (it ended only on SIGTERM:
"received SIGTERM; flushed session logs"); approvals belong to the MSP host
(campaign M6).

### Questions

Captured with the mock (`request_user_input`, `exec --user-input-auto-resolve`):
the tool call is an ordinary `assistant_tool_calls_committed` entry, followed
by `user_input_prompt_requested` (the questions) and
`user_input_prompt_settled` (`outcome: "cancelled"`,
`reason: "headless_auto_resolve"`), and the tool result. Answered questions
need the MSP host (campaign M8).

### Compaction

Not produced. `exec` with `--context-compaction-soft-threshold 0.0001` and
`--context-compaction-hard-threshold 0.0002` against the mock (which reports
100 input tokens per request) did not compact; compaction records are captured
with MSP `session/compact` in campaign M7.

### Hooks

A hook run is logged as `hook_run_started` / `hook_run_terminal`. A plugin
hook's key is `plugin:<plugin-id>:<hook-id>` (with `origin.plugin_id`,
`capability_id`, `source_digest`); a settings hook's key is
`<settings-file-path>:post_tool_use:def-<hash>`. Agent Harbor's snapshot hook
(`ah-snapshot`) shows up as `plugin:ah-snapshot:post-tool-use-snapshot`.

## AHR Event Fusion mapping

| Muse record                                   | Session event  | Correlation key                           |
| --------------------------------------------- | -------------- | ----------------------------------------- |
| `assistant_tool_calls_committed.tool_calls[]` | `ToolUse`      | `call_id` (the provider function-call id) |
| `tool_result_batch_committed.results[]`       | `ToolResult`   | `tool_call_id` (= the call's `call_id`)   |
| `run` / `started`                             | `UserMessage`  | —                                         |
| `assistant_message_committed`                 | `AgentMessage` | `provider_item_id` (`msg_…`) is not used  |

The `call_id` is the id the model's response gave the call, the same id the
LLM API proxy sees in the response stream, so `EventFusionBuffer` pairs the
session-file `ToolUse` with the proxied request by it. The scenario mock
sends the scripted `toolCallId` as the call id (`muse-read-notes-1`, …).

## Update timing

Records are appended as they happen within a turn (the prompt, each model
step's request bookkeeping, the tool-call commit before the tools run, the
result batch after them, the reply, the terminal), not at the end of the turn;
a frame is one line, written at once. A watcher that tails the file sees the
`ToolUse` events before the tools finish. Whether every record is flushed
immediately (rather than buffered) was not measured.

## Writing and trimming

Agent Harbor writes no Muse log: `ah session-file convert --to muse` and AHR
export to Muse are refused. Frames carry a `content_sha256` whose input is
unknown, records carry per-stream `sequence` numbers and causation chains, and
the MSP view cache and `session-index.db` mirror the log; a Muse conversation
is forked or rewound through MSP `session/fork` (campaign M7).

## Pruning (supervised runs)

`ah agent start` prunes a supervised Muse run's session artifacts from the
managed home: `sessions/`, `session-index.db` (with `-wal` / `-shm`) and
`rewind-progress-v2/` together, so no index row names a removed session. A
1.4.8 started after the prune recreates the index and runs normally (checked
offline with the echo provider).

## References

- Reader: `crates/ah-agents/src/session_watchers/muse.rs`
- Fixtures: `crates/ah-agents/tests/fixtures/muse/1.4.8/`
- Scenario: `tests/scenarios/e2e/muse-session-tools.yaml`
- Spec: [`specs/3rd-Party-Agents/Muse.md`](../../specs/3rd-Party-Agents/Muse.md)
- Campaign: [`milestones/Muse-Build-Integration.milestones.org`](../../milestones/Muse-Build-Integration.milestones.org) M5
