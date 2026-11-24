<!-- cspell:words asciicast -->

<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Recorded session fixtures

These are real recorded sessions for the Storybook stand-ins of the task page's
centre column, with one set of files per mode: GUI (the activity feed), TUI (the
terminal replay) and RAW LLM (the LLM traffic). Each is one run of a scenario
file. A single run of the production pipeline produces all three modes, and only
the model is mocked.

**The recordings are not committed** (WTA-AREQ13, amendment of 2026-11-19: "the
conversions to json won't have to be committed as they just duplicate what's in
the scenario file"). A story or a test names a scenario:

```ts
import recording from 'ah-recording:codex_all_events';
import { scenarios, loaders } from 'ah-recording:index'; // the scenario picker
```

The Vite plugin `ah-recording` (`webui/app/vite/ah-recording-plugin.ts`, used by
both Storybook and Vitest) resolves the import to the JSON bundle of the
recording: `meta`, `wireEvents`, `feedEvents`, `ptyFrames`, `trafficList`,
`trafficExchanges` and `keyframes` (`types.ts`). On a cache miss it runs
`just record-webui-fixtures <name>` once, under a lock so parallel workers do
not race, and keeps the result in `target/webui-recordings/<name>-<key>/`
(gitignored, with the run's log beside it). The key hashes the scenario file,
`scripts/ahr-to-webui-fixtures.py`, `scripts/record-webui-fixtures.sh`, the
interactive driver (`tests/webui_recording.rs`) and the native-TUI runner it is
built on (`src/native_tui_harness.rs`, both in
`tests/e2e-tests/acp-client-runs-scenario/`), and the `--version` of `ah` and of
the agent CLI, so a change to any of them records again. In Vitest's global
setup a recording that fails fails only the tests that import it. Later renders, story switches and test runs only read the cache.

A machine without the recorder's tools (`ah`, `codex` or `claude`, `curl`,
`git`, `python3` with PyYAML) fails the import with a message naming the recipe and
the missing tool. Nothing falls back to stale or hand-written data. Storybook
and Vitest find the tools inside `nix develop`.

## Scenarios

The recorder plays every scenario that says how to (`scripts/record-webui-fixtures.sh
--list`); there is no table to edit:

- each `tests/scenarios/webui-state/<name>.yaml` whose `server.llmApiStyle` names
  the agent's API (`openai`: Codex CLI, `anthropic`: Claude Code) and whose
  timeline has a user prompt;
- the session-format parity scenarios of the agents the recorder runs
  (`session_format/codex_all_events.yaml`, `session_format/claude_code_all_events.yaml`).

A story that shows a particular thing happening in a session gets a scenario
file of its own there and names it; stories hold no hand-written events. The
`webui-state` scenarios without an LLM timeline (the state-assertion scenarios
of the WebUI mock server) are not recordable and are not listed.

| Scenario                 | File                                                                                            | Agent                     |
| ------------------------ | ----------------------------------------------------------------------------------------------- | ------------------------- |
| `codex_all_events`       | `tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/codex_all_events.yaml`       | Codex CLI (interactive)   |
| `claude_code_all_events` | `tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/claude_code_all_events.yaml` | Claude Code (interactive) |
| `webui_feed_coverage`    | `tests/scenarios/webui-state/webui_feed_coverage.yaml`                                          | Claude Code (interactive) |

The two `*_all_events` scenarios are the session-export parity scenarios. Their
coverage contract is `session_format/EVENT-COVERAGE.md`.
`webui_feed_coverage` was written for these fixtures. It adds the feed card
kinds the parity scenarios leave out: a file read, an edit, a new file, a
deleted file, a multi-stage shell pipeline and a failing command.

## Recording by hand

```sh
just record-webui-fixtures                      # all of them
just record-webui-fixtures codex_all_events     # one
```

This writes to `target/webui-recordings/manual/<name>/` (set
`WEBUI_RECORDING_OUT=<dir>` for one scenario to write elsewhere; the plugin does
this). It runs `scripts/record-webui-fixtures.sh`, which uses the prebuilt `ah`
and its bundled `llm-api-proxy`. It needs no cargo build and no provider
credentials. Each run takes about a minute and works as follows:

1. `llm-api-proxy test-server --scenario-file <scenario>` serves the scenario
   as a mock LLM.
2. `llm-api-proxy proxy --record-llm-traffic-in-ahr --capture-all-llm-requests`
   is the forwarding proxy. It sends every request and response, redacted, to
   the recorder.
3. The repository's native-TUI runner (`NativeTuiHarness`, driven by the
   `webui_recording` test of `tests/e2e-tests/acp-client-runs-scenario`) runs
   the real agent's interactive TUI (`codex`, `claude`) in a PTY under
   `ah agent record`, in a scratch git workspace that is also its `HOME`, with
   the first-run prompts (trust, onboarding) pre-accepted. It types each of the
   scenario's `userInputs` into the composer at its `relativeTime`, waits for
   each turn, and quits the agent with its own command (`/quit`, `/exit`) after
   the last one. The recorder keeps the proxy's traffic too, so the GUI, TUI
   and RAW LLM come from one run. The agent's key is the runner's placeholder,
   which the forwarding proxy maps to `test-key-main_agent`. The first run
   compiles that test crate.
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

## Files in each recording

| File                         | Mode    | Shape (consumer)                                                                                                                                                                                                                                                                                                                                                                      |
| ---------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `pty-sse.json`               | TUI     | Array of the `data` payloads of the `event: pty` frames that `GET /api/v1/sessions/{id}/pty` streams: `{type:"terminal",encoding:"base64",data,timestamp}` and `{type:"terminal_resize",cols,rows,timestamp}`. `TerminalPanel`'s `playRecording()` reads `type`, `data`, `cols` and `rows`. Records written within 50 ms are joined into one frame.                                   |
| `terminal.cast`              | TUI     | The same bytes as asciicast v2, for asciinema-player or eyeballing.                                                                                                                                                                                                                                                                                                                   |
| `keyframes.json`             | TUI     | The terminal's keyframes over `pty-sse.json` (a screen every 2 s or 64 KB, `crates/ah-recorder/src/bin/ahr_keyframes.rs`): the stand-in's `GET …/recording/keyframes` for the strip's scrub (TDP-AREQ7).                                                                                                                                                                              |
| `events.feed.json`           | GUI     | `SessionEvent[]` in the TypeScript union of `js-libs/rest-client/src/types.ts` (`thinking`, `tool_execution`, `file_edit`, `diff`, `file_read`, `user_input`, `llm_request`, `sub_agent`, `log`, `orchestration`, `turn_complete`, `status`). This is what `convertSessionEventToCard` renders today, and it is a drop-in for `TaskDetailsFixture.events`.                            |
| `events.wire.json`           | GUI     | The same session as the server publishes it on `GET /api/v1/sessions/{id}/events` (SSE `event: session`): the AHR session-event payloads, with `timestamp` in ms as `public_session_event_json` sets it. Its types are `thought`, `tool_use`, `tool_result`, `llm_request`, `llm_usage`, `user_input`, `log`, `orchestration` and `session_activity_observation`.                     |
| `llm-traffic.list.json`      | RAW LLM | `LlmTrafficList`, the response of `GET …/llm-traffic`, produced by the production assembler (`ah session traffic --ahr --list`). It includes `availability` (`LlmTrafficAvailability`).                                                                                                                                                                                               |
| `llm-traffic.exchanges.json` | RAW LLM | `{ [exchangeId]: LlmTrafficExchangeDetail }`, the responses of `GET …/llm-traffic/exchanges/{id}`, with `summary`, `request` and `response` (`headers` and `body`), and the parsed `conversation` and `responseContent` the real assembler builds at record time (`ah --json session traffic --ahr … --list --details`; an `ah` without `--details` leaves them out, with a warning). |
| `meta.json`                  | all     | The scenario, agent and `ah` versions, a tally of event types, the files edited, the trims applied, and the size of every file.                                                                                                                                                                                                                                                       |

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

- **The terminal is the interactive TUI:** each recording shows the agent's
  welcome screen, the prompt typed into its composer, the streaming turn, the
  tool calls and the scrollback, and ends with `/quit` (Codex) or `/exit`
  (Claude Code) and the agent's goodbye.
- **Claude Code 2.1.310's tools:** in print mode it declares no `TodoWrite`,
  `Grep`, `Glob` or `AskUserQuestion`. In `claude_code_all_events`, the
  scripted Grep and Glob calls are therefore real "No such tool" failures,
  which appear as failed tool cards.

## Coverage

### Feed card kinds (`ActivityCardType`)

| Card kind        | Source event                            | codex_all_events | claude_code_all_events | webui_feed_coverage |
| ---------------- | --------------------------------------- | :--------------: | :--------------------: | :-----------------: |
| `user`           | `user_input`                            |        ✓         |           ✓            |          ✓          |
| `thought`        | `thinking`                              |        ✓         |           ✓            |          ✓          |
| `ran`            | `tool_execution` (ok, failed, pipeline) |        ✓         |           ✓            |          ✓          |
| `edited`         | `file_edit` (+ `diff`)                  |        ✓         |           ✓            |          ✓          |
| `read`           | `file_read`                             |        –         |           ✓            |          ✓          |
| `sub-agent`      | `sub_agent`                             |        ✓         |           ✓            |          –          |
| `llm-request`    | `llm_request`                           |        ✓         |           ✓            |          ✓          |
| `orchestration`  | `orchestration`, `log`                  |        ✓         |           ✓            |          ✓          |
| `completed`      | `turn_complete`                         |        ✓         |           ✓            |          ✓          |
| `deleted`        | `file_edit` that deletes the file       |        –         |           –            |          ✓          |
| `plan`           | `plan`                                  |        –         |           –            |          –          |
| `delegation`     | `delegation`                            |        –         |           –            |          –          |
| `agent-question` | `agent_question`                        |        –         |           –            |          –          |

The three kinds with no fixture are missing for these reasons:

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

## Integration

`index.ts` imports the three recordings above through the plugin and types them
as `RecordedFixture`; `CODEX_ALL_EVENTS` is the default every page story with
the GUI/TUI/RAW LLM switch serves. `stories/pages/recorded-task-details.ts`
(`recordedTaskDetailsFixture(recording, view)`) turns one into the task page's
stand-in fixture, and `stories/pages/scenario-picker.tsx` is the Storybook
control (`argTypes` select over `ah-recording:index`) of the stories that show a
whole session: choosing a scenario re-renders the page from its recording, and
one not recorded yet shows a loading state while it records.

- **GUI:** the stand-in event bus replays `events.wire.json`, then a
  `completed` status. `convertSessionEventToCard` renders the wire types
  (`thought`, `tool_use` paired with its `tool_result`); `llm_usage` and
  `session_activity_observation` have no card. The changes sidebar is built
  from the `diff_preview` of the `file_edit` events in `events.feed.json`, so
  it agrees with the feed. A file edit that deletes the file is a `deleted`
  card.
- **TUI:** the session has ended (`completed`, its events in `recent_events`),
  so the page plays `/pty`. The page services' `terminal.createEventSource`
  hands `TerminalPanel` a stand-in that replays `pty-sse.json`, paced by the
  recorded timestamps with each pause capped at 400 ms, then ends the stream.
- **RAW LLM:** the `raw-llm` centre view renders `LlmTrafficView` through the
  page services' `llmTraffic` (`LlmTrafficServices`), the same view model as
  the `/traffic/{id}` page. The stand-in serves `llm-traffic.list.json` and
  `llm-traffic.exchanges.json`, whose details carry the assembler's parsed
  `conversation` and `responseContent` (see above), so the Turn and
  Conversation tabs can be reviewed; the summaries carry its `promptDelta` and
  `costUsd`.

`__tests__/recorded-fixtures.test.ts` checks WTA-AREQ13: no recording is
committed, each recording's `meta.json` names the scenario file that produced
it, and the three views' stories load only recordings.
`__tests__/ah-recording-plugin.test.ts` checks the cache: a second resolution
runs nothing, an edit of the scenario (or the exporter, the recorder, a tool's
version) changes the key, parallel workers record once, and a missing tool
names the recipe.
