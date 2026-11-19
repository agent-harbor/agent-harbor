<!-- cspell:words asciicast -->

<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Recorded session fixtures

These are real recorded sessions for the Storybook stand-ins of the task page's
centre column, with one set of files per mode: GUI (the activity feed), TUI (the
terminal replay) and RAW LLM (the LLM traffic). Each directory holds one
session. A single run of the production pipeline produced all three modes, and
only the model was mocked.

| Fixture                  | Scenario                                                                                        | Agent                             | Size   |
| ------------------------ | ----------------------------------------------------------------------------------------------- | --------------------------------- | ------ |
| `codex_all_events`       | `tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/codex_all_events.yaml`       | Codex CLI 0.167.1 (`codex exec`)  | 724 KB |
| `claude_code_all_events` | `tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/claude_code_all_events.yaml` | Claude Code 2.1.310 (`claude -p`) | 600 KB |
| `webui_feed_coverage`    | `tests/scenarios/webui-state/webui_feed_coverage.yaml`                                          | Claude Code 2.1.310 (`claude -p`) | 272 KB |

The two `*_all_events` scenarios are the session-export parity scenarios. Their
coverage contract is `session_format/EVENT-COVERAGE.md`.
`webui_feed_coverage` was written for these fixtures. It adds the feed card
kinds the parity scenarios leave out: a file read, an edit, a new file, a
deleted file, a multi-stage shell pipeline and a failing command.

## Regenerate

```sh
just record-webui-fixtures                      # all of them
just record-webui-fixtures codex_all_events     # one
```

This runs `scripts/record-webui-fixtures.sh`, which uses the prebuilt `ah`
(0.6.17) and its bundled `llm-api-proxy`. It needs no cargo build and no
provider credentials. Each run takes 10 to 30 seconds and works as follows:

1. `llm-api-proxy test-server --scenario-file <scenario>` serves the scenario
   as a mock LLM.
2. `llm-api-proxy proxy --record-llm-traffic-in-ahr --capture-all-llm-requests`
   is the forwarding proxy. It sends every request and response, redacted, to
   the recorder.
3. `ah agent record --headless -- codex exec … | claude -p …` runs the real
   agent CLI in a scratch git workspace, with a scratch `HOME`, `AH_HOME` and
   `CODEX_HOME`. The agent's key is the placeholder `test-key-main_agent`.
4. `ah session import` converts the agent's native session file to AHR, which
   gives the conversation events that a bare `ah agent record` does not fuse
   (user input, thoughts, tool use and result).
5. These prebuilt commands decode the result: `ah session-file inspect-ahr
--json --events`, `ah agent replay --print-llm-traffic --json` and
   `ah --json session traffic --ahr … --list`.
6. `scripts/ahr-to-webui-fixtures.py` writes the files below. This is the only
   reshaping step, and it is documented in the script.

Set `FIXTURE_SCRATCH=<dir>` to keep the raw run, including `session.ahr`,
`native.ahr` and the mock's request log. Add `SKIP_RECORD=1` to re-export from
that directory without recording again.

## Files in each fixture

| File                         | Mode    | Shape (consumer)                                                                                                                                                                                                                                                                                                                                                  |
| ---------------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pty-sse.json`               | TUI     | Array of the `data` payloads of the `event: pty` frames that `GET /api/v1/sessions/{id}/pty` streams: `{type:"terminal",encoding:"base64",data,timestamp}` and `{type:"terminal_resize",cols,rows,timestamp}`. `TerminalPanel`'s `playRecording()` reads `type`, `data`, `cols` and `rows`. Records written within 50 ms are joined into one frame.               |
| `terminal.cast`              | TUI     | The same bytes as asciicast v2, for asciinema-player or eyeballing.                                                                                                                                                                                                                                                                                               |
| `events.feed.json`           | GUI     | `SessionEvent[]` in the TypeScript union of `js-libs/rest-client/src/types.ts` (`thinking`, `tool_execution`, `file_edit`, `diff`, `file_read`, `user_input`, `llm_request`, `sub_agent`, `log`, `orchestration`, `turn_complete`, `status`). This is what `convertSessionEventToCard` renders today, and it is a drop-in for `TaskDetailsFixture.events`.        |
| `events.wire.json`           | GUI     | The same session as the server publishes it on `GET /api/v1/sessions/{id}/events` (SSE `event: session`): the AHR session-event payloads, with `timestamp` in ms as `public_session_event_json` sets it. Its types are `thought`, `tool_use`, `tool_result`, `llm_request`, `llm_usage`, `user_input`, `log`, `orchestration` and `session_activity_observation`. |
| `llm-traffic.list.json`      | RAW LLM | `LlmTrafficList`, the response of `GET …/llm-traffic`, produced by the production assembler (`ah session traffic --ahr --list`). It includes `availability` (`LlmTrafficAvailability`).                                                                                                                                                                           |
| `llm-traffic.exchanges.json` | RAW LLM | `{ [exchangeId]: LlmTrafficExchangeDetail }`, the responses of `GET …/llm-traffic/exchanges/{id}`, with `summary`, `request` and `response` (`headers` and `body`). `conversation` and `responseContent` are left out because the server parses those and no prebuilt CLI emits them.                                                                             |
| `meta.json`                  | all     | The scenario, agent and `ah` versions, a tally of event types, the files edited, the trims applied, and the size of every file.                                                                                                                                                                                                                                   |

### What was trimmed or changed

- **Host paths:** these are replaced by placeholders. The workspace becomes
  `/workspace/<name>`, the scratch `HOME` becomes `/home/fixture`, the user
  name becomes `fixture`, and the host becomes `fixture-host`. The exporter
  refuses to write if any host path remains.
- **Credentials:** the proxy redacts them before anything is recorded, so key
  headers read `[REDACTED:credential-header]`.
- **Request bodies:** any string longer than 800 characters is cut and marked
  `…[fixture: trimmed N chars]`. This covers system prompts and tool
  descriptions. The JSON stays valid.
- **Streamed responses:** consecutive SSE delta events are merged into one.
  This covers OpenAI `response.*.delta` and Anthropic `content_block_delta`.
  The accumulated text is unchanged, and `meta.json` has the count.
- **Wire events:** recorder `llm_traffic` chunks are dropped because RAW LLM
  carries them. So are the importer's debug logs, which are the native records
  verbatim, and the recorder's placeholder tool results ("protocol tool result
  accepted for snapshot"). Strings over 4000 characters are cut.
- **Feed events:** these are derived from the wire events by the mapping in
  `feed_events()`. In short:
  - `thought` becomes `thinking`.
  - `tool_use` and `tool_result` become `tool_execution`.
  - `Read` becomes `file_read`.
  - `Task` and `spawn_agent` become `sub_agent`.
  - `file_edit` and `diff` come from the workspace's `git diff HEAD` after
    the run, placed just after the tool call that names the file.
  - `turn_complete` and the `status` events are added at the end.

### Known thin spots

- **Claude's terminal:** `claude -p` prints only its final answer, so the
  Claude fixtures' `pty-sse.json` is a few hundred bytes. `codex_all_events`
  has the rich transcript (exec blocks, output, warnings and errors).
- **Claude Code 2.1.310's tools:** in print mode it declares no `TodoWrite`,
  `Grep`, `Glob` or `AskUserQuestion`. In `claude_code_all_events`, the
  scripted Grep and Glob calls are therefore real "No such tool" failures,
  which appear as failed tool cards.

## Coverage

### Feed card kinds (`ActivityCardType`)

| Card kind        | Source event                            | codex_all_events | claude_code_all_events |       webui_feed_coverage        |
| ---------------- | --------------------------------------- | :--------------: | :--------------------: | :------------------------------: |
| `user`           | `user_input`                            |        ✓         |           ✓            |                ✓                 |
| `thought`        | `thinking`                              |        ✓         |           ✓            |                ✓                 |
| `ran`            | `tool_execution` (ok, failed, pipeline) |        ✓         |           ✓            |                ✓                 |
| `edited`         | `file_edit` (+ `diff`)                  |        ✓         |           ✓            |                ✓                 |
| `read`           | `file_read`                             |        –         |           ✓            |                ✓                 |
| `sub-agent`      | `sub_agent`                             |        ✓         |           ✓            |                –                 |
| `llm-request`    | `llm_request`                           |        ✓         |           ✓            |                ✓                 |
| `orchestration`  | `orchestration`, `log`                  |        ✓         |           ✓            |                ✓                 |
| `completed`      | `turn_complete`                         |        ✓         |           ✓            |                ✓                 |
| `deleted`        | (no event maps to it, see below)        |        –         |           –            | file deleted (shows as `edited`) |
| `plan`           | `plan`                                  |        –         |           –            |                –                 |
| `delegation`     | `delegation`                            |        –         |           –            |                –                 |
| `agent-question` | `agent_question`                        |        –         |           –            |                –                 |

The four kinds with no fixture are missing for these reasons:

- **`deleted`:** `webui_feed_coverage` deletes `project.toml`, which yields a
  `file_edit` with only removed lines. But no `SessionEvent` maps to a
  `deleted` card in `convertSessionEventToCard`, so the view needs that mapping
  first.
- **`plan` and `agent-question`:** no one-shot agent can produce them.
  - Claude Code's print mode declares neither `TodoWrite` nor
    `AskUserQuestion`.
  - Codex's `request_user_input` exists only in plan mode. The mock serves a
    question only where the capability registry says the agent can ask
    (`question_tool_use_for` in `crates/llm-api-proxy/src/scenario/mod.rs`).
  - Both need an interactive (TUI) recording.
- **`delegation`:** the Agent Harbor delegating harness emits it, not an agent.

### AHR session-event types (wire)

These types are present: `user_input`, `thought`, `tool_use`, `tool_result`,
`llm_request`, `llm_usage`, `llm_traffic` (in RAW LLM), `log`, `orchestration`
(`monitoring_capabilities`) and `session_activity_observation`.

`ah agent record` alone does not emit the following, because the daemon or the
REST server emits them around a managed session: `status`, `error`,
`file_edit`, `file_read`, `diff`, `plan`, `turn_complete`, `workspace`,
`sub_agent`, `delegation`, `context_files`, `fleet_*`, `session_started`,
`session_awaiting_input`, `session_resumed`, `session_ended`, `agent_question`,
the `proxy_*` objective events, `dispatcher_restarted`,
`anti_halting_resume_confirmed` and `session_leadership_migrated`. Recording
them needs a session launched through the daemon (`ah agent start` / the REST
`POST /api/v1/tasks`), with its events read back from `/events`.

## Integration note (not wired yet)

The only task-page stand-in is
`webui/app/src/stories/pages/task-details-mock-services.ts`
(`createMockTaskDetailsServices(fixture)`), and the stories that use it are in
`webui/app/src/stories/pages/TaskDetails.stories.tsx`. Import the JSON files
statically: they are small, and Vite inlines them.

### GUI

Set `TaskDetailsFixture.events = events.feed.json`. `createMockEventBus`
already replays `fixture.events` to each subscriber. Also set
`fixture.fileDiffs` from the `diff_preview` of the `file_edit` events, keyed
by `file_path`, so the changes sidebar agrees with the feed. Nothing is
missing for the kinds the fixtures cover.

Two gaps need view work:

- **Wire event types:** `convertSessionEventToCard` ignores the server's real
  wire types, `thought`, `tool_use` and `tool_result` (`events.wire.json`).
  Only `user_input`, `llm_request`, `log` and `orchestration` overlap. A
  stand-in fed the wire file shows almost nothing. That is a real gap between the REST contract and the
  feed, not a fixture problem.
- **Deleted files:** no event maps to the `deleted` card.

### TUI

The page plays a finished session's recording from `GET …/pty`, as SSE with
`event: pty`. `TerminalPanel` accepts `createEventSource(url) =>
RecordingEventSource`, but `TaskDetailsPageView` never passes it, and the mock
hands the panel a dead `ws://mock.invalid` socket. Three things are needed:

1. Set the fixture session's `status` to a finished value, such as
   `completed`, so the page picks the `/pty` path
   (`task-details-page-vm.ts:~818`).
2. Plumb a `createEventSource` (or `createSocket`) hook from the page services
   to `TerminalPanel`.
3. In the mock, give the panel a `RecordingEventSource` that dispatches each
   element of `pty-sse.json` as a `pty` event with `data:
JSON.stringify(frame)`, then fires `error` to end the stream (the panel
   prints `[end of recording]`). The `timestamp` deltas give real pacing if
   the mock wants it.

`fixture.terminalLines` (which feeds `getTerminalAt` and the .txt download)
could be derived from `terminal.cast`.

### RAW LLM

RAW LLM is not a centre-column mode yet. `CenterView` is
`'activity' | 'terminal'` (`webui/app/src/viewmodel/center-view-vm.ts`), and
`LlmTrafficTab` only links to the separate `/traffic/{id}` page. That page
(`webui/app/src/routes/(app)/traffic/[id].tsx`) calls `apiClient` directly,
with no injected services. The view itself, `LlmTrafficView`
(`webui/app/src/components/llm-traffic/LlmTrafficView.tsx`), is pure props.
To wire it up:

- **Mock services:** add to the stand-in
  - `getLlmTrafficAvailability`, returning `list.availability`;
  - `getLlmTraffic`, returning `llm-traffic.list.json`;
  - `getLlmTrafficExchange(id)`, returning `exchanges[id]`;
  - optionally a `getLlmTrafficStream`, which sends one `snapshot` and then
    `end`.
- **Centre column:** a RAW LLM view mode needs a `CenterView` value, and
  services injected into the traffic page or its view model.
- **Storybook shortcut:** a story can render `LlmTrafficView` directly with
  `data: {list, qMatches: …}` and `detail: exchanges[selectedId]`.
- **Missing detail fields:** the details have no `conversation` or
  `responseContent`, because the server's per-provider parser builds those. If
  the view's conversation tab needs them, either build them in the stand-in
  from `request.body`, or extend `ah session traffic --ahr` to emit full
  details.
