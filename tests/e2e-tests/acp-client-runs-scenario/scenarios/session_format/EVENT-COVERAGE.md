<!--
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

<!-- cspell:words multiset -->

# Session-Event Coverage Contract

Canonical enumeration of every session **event type** and **interaction** the
AHR session-file agreement test
(`tests/e2e-tests/acp-client-runs-scenario/tests/session_file_ahr_agreement.rs`)
must exercise, and — per auto-tracked agent — whether each one is **applicable**
or **N/A**.

This file is the contract that every `scenarios/session_format/<agent>_all_events.yaml`
scenario is audited against. Each agent's `*_all_events.yaml` must drive the
agent through every event that is marked _applicable_ for it below, and must NOT
add events the agent cannot actually produce (a real agent binary has to
reproduce every scripted event for the agreement to hold).

## How the agreement vehicle constrains applicability

Applicability is **not** "can the model in principle do X" — it is "can this
event be produced and observed through the AHR agreement vehicle for this
agent". Three structural facts of the harness bound it:

1. **Single delivered user prompt.** The harness sends exactly one prompt to the
   real agent (`CreateTaskRequest.prompt`, derived by `first_scenario_user_prompt`
   from the _first_ `userInputs`). Subsequent conversation turns are driven by
   scripted assistant/tool responses from the mock LLM, not by new user inputs.
   So _multiple distinct user turns_ are N/A for every agent; _multi-turn
   assistant/tool exchange within one session_ is applicable for all.
2. **Native-session vs. scenario-expectation basis.** Agents with a native
   session-event file (claude-code, codex, opencode, goose, qwen, grok) are
   checked by comparing that file against the AHR stream. Agents without one
   (gemini, copilot, amp, cursor) get the AHR-vs-scenario-expectation mode (the scenario's declared
   events are the contract). A "session header / native metadata" event is
   therefore only meaningful for the native-file agents.
   Where the AHR tool events come from the proxy → AHR bridge, they record the
   calls the mock _served_, built from the same scenario they are compared
   with, so the comparison alone proves nothing about the agent. Each such
   call therefore also needs an observation the mock did not produce: the
   agent's tool result for that call id in its next request to the proxy, and,
   for a write, edit or shell step, the effect the scenario declares in the
   workspace. A served call with no such observation fails the agreement.
3. **Ordering model per agent.** OpenCode is compared with an _exact ordered_
   tool sequence (`is_tool_sequence_exact`); most agents use an _ordered
   subsequence_ cover (`is_tool_sequence_covered`); **only Codex** has a
   concurrency-aware _multiset_ path (`is_codex_concurrent_scenario`). Concurrent
   / parallel tool calls are consequently only observable as such for the
   multi-role sub-agent agents.

## Evidence basis

Per-agent capability is taken from the scenario header notes and from
`crates/llm-api-proxy/src/scenario/tool_profiles.rs` (the tool-name mappings and
`valid_tools` sets), not from guesses:

- **claude-code** — Anthropic API; captures thinking blocks; `Task` sub-agent
  dispatch; native tools `Read`/`Write`/`Edit`/`Bash`/`Glob`/`Grep`.
- **codex** — OpenAI API; captures thinking blocks; `spawn_agent`/`wait_agent`/
  `interrupt_agent`/`close_agent`; no dedicated read/write/edit tools — all file
  ops go through `shell_command`; concurrency modeled via cross-session rollouts.
- **opencode** — OpenAI API; **no** thinking capture; **no** sub-agent dispatch;
  native tools `read`/`write`/`edit`/`bash`/`glob`/`grep` (single role).
- **goose** — OpenAI-compatible provider; no reasoning capture; no sub-agent
  dispatch. The builtin `developer` extension (Goose 1.28+) exposes
  `developer__shell` (command), `developer__write` (path+content),
  `developer__edit` (path+before+after), and `developer__tree` (path). There is
  **no** native read or grep tool, so file reads and content search go through
  `developer__shell` (`cat`/`grep`), like Codex (row note 2). Sessions persist to
  a SQLite `sessions.db` (the reverse-engineered JSONL format is obsolete for
  current releases).
- **gemini** — native function calling; no recoverable thinking log; no
  sub-agent dispatch. Native tool names verified from a live Gemini CLI request
  (0.40.1 / 0.50.0): `read_file`/`write_file`/`replace`/`run_shell_command`/
  `glob`/`grep_search`/`list_directory` (plus `google_web_search`/`web_fetch`
  and a genuine `ask_user` question tool). Gemini persists NO recoverable
  native session-event file: its `~/.gemini/tmp/**/logs.json` records only USER
  messages (`MessageSenderType` defines only `USER`) and it otherwise only tars
  its whole state dir — hence the ScenarioExpectation basis (see note 5 and the
  M4 blocker note below).
- **qwen** — Gemini-CLI fork (OpenAI API); no reasoning capture; no sub-agent
  dispatch; `read_file`/`write_file`/`edit`/`run_shell_command`/`glob`/
  `grep_search`; `ask_user_question`.
- **copilot** — OpenAI API (BYOK, `COPILOT_PROVIDER_BASE_URL` +
  `COPILOT_PROVIDER_TYPE=openai`); no reasoning capture; no sub-agent dispatch.
  The scenario tool-mappings (`tool_profiles.rs::map_copilot_tool_call`) cover
  `apply_patch` (create+update, from writeFile/editFile), `view` (read), and
  `bash` (shell). Copilot has **no** listDir/grep scenario mapping, so file
  listing and content search go through `bash` (`ls`/`grep`), like codex/goose
  (row note 2). Copilot persists NO recoverable native session-event file (it
  only tars its whole `~/.copilot` state dir) — hence the ScenarioExpectation
  basis.
- **grok** — Grok Build CLI; OpenAI (Responses) API; no reasoning capture; no
  sub-agent dispatch. Native tools verified from grok 0.2.82+
  (`tool_profiles.rs::map_grok_tool_call`): `read_file` (read), `write`
  (write), `search_replace` (edit), `run_terminal_command` (shell), `list_dir`
  (glob/listDir), `grep` (search); `ask_user_question`. Grok DOES persist a
  recoverable native session-event file (`chat_history.jsonl`) — hence the
  NativeFile agreement basis (like opencode/goose/codex/claude-code).
- **amp** — Sourcegraph Amp; drives a **client-side** executor over its own
  `/api/internal` service protocol; no reasoning capture; no sub-agent dispatch.
  Native executor tools reconstructed first-hand from amp's
  `executor_tools_register` frame (`tool_profiles.rs::initialize_amp_tools`):
  `create_file` (write), `edit_file` (edit), `Read` (read), `Bash` (shell),
  `Grep` (search), `glob` (listDir). Unlike codex/goose/copilot, amp has
  **dedicated** `Grep` and `glob` tools, so grep/listDir do NOT route through the
  shell. amp persists NO recoverable native session-event file (it only tars its
  whole state dir) — hence the ScenarioExpectation basis, satisfied via the
  amp-poc-backend serving each scripted tool to the real amp binary as a
  `tool_lease` (which amp's local executor actually RUNS) + the proxy → AHR
  tool-event bridge.
- **cursor** — Cursor CLI (`cursor-agent`); speaks Cursor's own
  Connect/protobuf `agent.v1.AgentService/RunSSE` wire (NOT an OpenAI/Anthropic
  HTTP surface); no reasoning capture; no sub-agent dispatch. Its wire encodes
  only TWO tool families and its scenario dispatch
  (`CursorToolDispatch::from_tool_call`) is a **closed 2-arm enum**: the
  write-family `file_editor` (`tool_profiles.rs::initialize_cursor_cli_tools`
  maps writeFile+editFile to it — edit is a lossy full-file overwrite) and the
  shell-family `shell` (runCmd). There are NO protobuf encoders for a dedicated
  read/listDir/grep tool (canonical `readFile` is dropped by the wire dispatch;
  `grep`/`listDir` are unmapped), so — exactly the codex/goose/copilot precedent
  (row note 2) — reads, listing, and content search go through `shell`
  (`cat`/`ls`/`grep`). cursor persists NO recoverable native session-event file
  (it only tars its whole state dir) — hence the ScenarioExpectation basis.

## Coverage matrix

Legend: **Y** = applicable (must be exercised in that agent's scenario);
**N/A** = not producible/observable through the agreement vehicle for that agent
(reason given below the row).

| #   | Event / interaction                  | claude-code | codex | opencode | goose | gemini | qwen | copilot | grok | amp  | cursor |
| --- | ------------------------------------ | :---------: | :---: | :------: | :---: | :----: | :--: | :-----: | :--: | :--: | :----: |
| 1   | User turn (initial prompt)           |      Y      |   Y   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 2   | Multiple distinct user turns         |     N/A     |  N/A  |   N/A    |  N/A  |  N/A   | N/A  |   N/A   | N/A  | N/A  |  N/A   |
| 3   | Multi-turn assistant/tool exchange   |      Y      |   Y   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 4   | Assistant text                       |      Y      |   Y   |    Y     |   Y   |   Y¹   |  Y   |    Y    |  Y   |  Y   |   Y    |
| 5   | Thinking / reasoning                 |      Y      |   Y   |   N/A    |  N/A  |  N/A   | N/A  |   N/A   | N/A  | N/A  |  N/A   |
| 6   | Tool: read                           |      Y      |  Y²   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y²   |
| 7   | Tool: write                          |      Y      |  Y²   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 8   | Tool: edit (-> diff)                 |      Y      |  Y²   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 9   | Tool: shell / terminal               |      Y      |   Y   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 10  | Shell streaming (stdout chunks)      |     Y³      |  Y³   |    Y³    |  Y³   |   Y³   |  Y³  |   Y³    |  Y³  |  Y³  |   Y³   |
| 11  | Shell output truncation              |     Y³      |  Y³   |    Y³    |  Y³   |   Y³   |  Y³  |   Y³    |  Y³  |  Y³  |   Y³   |
| 12  | Tool: glob / listDir                 |      Y      |  Y²   |    Y     |   Y   |   Y    |  Y   |   Y²    |  Y   |  Y   |   Y²   |
| 13  | Tool: grep / search                  |      Y      |  Y²   |    Y     |   Y   |   Y    |  Y   |   Y²    |  Y   |  Y   |   Y²   |
| 14  | Tool success (status ok)             |      Y      |   Y   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 15  | Tool error / failure (status not ok) |      Y      |   Y   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 16  | Concurrent / parallel tool calls     |     Y⁴      |   Y   |   N/A    |  N/A  |  N/A   | N/A  |   N/A   | N/A  | N/A  |  N/A   |
| 17  | Sub-agent dispatch                   |      Y      |   Y   |   N/A    |  N/A  |  N/A   | N/A  |   N/A   | N/A  | N/A  |  N/A   |
| 18  | Cancel / interrupt / abort           |     Y⁴      |   Y   |   N/A    |  N/A  |  N/A   | N/A  |   N/A   | N/A  | N/A  |  N/A   |
| 19  | Completion / summary                 |      Y      |   Y   |    Y     |   Y   |   Y    |  Y   |    Y    |  Y   |  Y   |   Y    |
| 20  | Session header / native metadata     |      Y      |   Y   |    Y     |   Y   |  N/A⁵  |  Y   |  N/A⁵   |  Y   | N/A⁵ |  N/A⁵  |

**Row notes / N-A reasons**

1. gemini: headless Gemini does not render native tool-preamble prose, so its
   assistant-text turns before a tool call may be empty strings; assistant text
   is still present at the completion/summary boundary.
2. codex: has no dedicated read/write/edit/glob/grep tools — every file and
   search operation is expressed through `shell_command`, so rows 6–8/12–13 are
   satisfied via shell, not distinct native tool names. goose is a partial case:
   it has dedicated `developer__write`/`developer__edit`/`developer__tree` tools
   (rows 7/8/12 map to those), but no read or grep tool, so rows 6/13 are
   satisfied through `developer__shell` (`cat`/`grep`). copilot is a similar
   partial case: `map_copilot_tool_call` maps write/edit to `apply_patch` and
   read to `view`, but there is no listDir/grep scenario mapping, so rows 12/13
   are satisfied through `bash` (`ls`/`grep`). cursor is the strongest case: its
   Connect/protobuf wire encodes ONLY a write-family (`file_editor`) and a
   shell-family (`shell`) tool (`CursorToolDispatch` is a closed 2-arm enum;
   canonical `readFile` is dropped by the wire and `grep`/`listDir` are
   unmapped), so rows 6/12/13 ALL route through `shell` (`cat`/`ls`/`grep`).
   amp is the OPPOSITE — it has dedicated `Read`/`Grep`/`glob` tools, so its
   rows 6/12/13 use those directly (no shell routing).
3. Shell streaming and output truncation are runtime behaviors of the _real_
   shell tool. In the agreement vehicle the real agent executes the command and
   the native session records the final tool result; the agreement compares tool
   **identities** (name + call-id + ordering), not intermediate stdout chunks or
   byte-truncation. These rows are exercised implicitly by the shell tool (row 9)
   but are **not separately asserted** for any agent. Scenario `toolExecution`
   `stdout`/`completion` events drive them only in pure-mock playback.
4. claude-code: sub-agent parallelism and sub-agent cancel/close are producible,
   but the claude agreement compares an _ordered subsequence_ (not a multiset),
   so parallel calls are observed in a deterministic order rather than as genuine
   concurrency. Genuine concurrency-as-multiset is only asserted for codex.
5. gemini / copilot / amp / cursor: these agents tar their whole state
   dir rather than emitting a parseable native session-event file, so there is no
   native session-header event to compare; they use the
   AHR-vs-scenario-expectation agreement mode instead. Whether an agent keeps a
   parseable native session file is stated in its integration spec under
   `specs/3rd-Party-Agents/`: grok keeps `chat_history.jsonl`, and qwen keeps a
   `parentUuid`-chained JSONL log per session
   ([Qwen-Code.md](../../../../../specs/3rd-Party-Agents/Qwen-Code.md)), so both
   have the NativeFile basis and row 20 applies.

## OpenCode: applicable event -> concrete scenario step

Mapping of every opencode-**applicable** row above to a concrete step in
`opencode_all_events.yaml` (single-role, OpenAI API, no thinking, no sub-agents):

| #   | Event                              | opencode scenario step                                                                                                                                                                                     |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                                                                                       |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                                                                                    |
| 4   | Assistant text                     | Steps 2, 4-planning, 5-planning, ... and the final summary                                                                                                                                                 |
| 6   | Tool: read                         | Step 4 `readFile` (Cargo.toml) and Step 5b `readFile` (lib.rs) -> native `read`                                                                                                                            |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `write`                                                                                                                                                      |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) + Step 7b `editFile` (lib.rs) -> native `edit`                                                                                                                         |
| 9   | Tool: shell / terminal             | Step 8 `runCmd` (full test suite) + Step 9 `runCmd` (focused tests) -> native `bash`                                                                                                                       |
| 12  | Tool: glob / listDir               | Step 3 `listDir` -> native `glob`                                                                                                                                                                          |
| 13  | Tool: grep / search                | Step 5 `grep` -> native `grep`                                                                                                                                                                             |
| 14  | Tool success                       | Steps 3-7b, 9 (`status: ok`)                                                                                                                                                                               |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full test suite exits non-zero (`status: error`, `exitCode: 1`); the agent recognizes the failure is a pre-existing, unrelated test and re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                                                                                           |
| 20  | Session header / native metadata   | Emitted by opencode's storage layer (`session/*.json` or SQLite `session` row); parsed by `parse_opencode_session_files` / `parse_opencode_sqlite_session_db`                                              |

### OpenCode: rows determined N/A (with reason)

- **Row 2 — multiple user turns:** the harness delivers only the first prompt;
  N/A for all agents including opencode.
- **Row 5 — thinking / reasoning:** opencode does not capture model reasoning
  (no thinking/reasoning parts in its session storage), so there is nothing to
  script or assert.
- **Rows 10/11 — shell streaming / truncation:** exercised implicitly by the two
  shell steps but not separately asserted (see note 3).
- **Row 16 — concurrent / parallel tool calls:** opencode is single-role and its
  agreement uses an _exact ordered_ tool sequence with no multiset path; it
  persists tool calls sequentially, so genuine concurrency is not observable.
- **Row 17 — sub-agent dispatch:** opencode has no `Task`/`spawn_agent`
  equivalent; single-role only.
- **Row 18 — cancel / interrupt / abort:** with no sub-agent/child to cancel and
  no session-level abort primitive driven by the agreement harness, this is not
  producible for opencode through this vehicle.

## Gemini: applicable event -> concrete scenario step

Mapping of every gemini-**applicable** row above to a concrete step in
`gemini_all_events.yaml` (single-role, native function calling, no thinking, no
sub-agents). The `toolName` column is the scenario event type; the native tool
name is what `tool_profiles.rs::map_gemini_tool_call` maps it to.

| #   | Event                              | gemini scenario step                                                                                                                     |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                     |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                  |
| 4   | Assistant text                     | Steps 2, 4-planning, … and the final summary (note 1)                                                                                    |
| 6   | Tool: read                         | Step 4 `readFile` (Cargo.toml) + Step 5b `readFile` (lib.rs) -> native `read_file`                                                       |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `write_file`                                                                               |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) + Step 7b `editFile` (lib.rs) -> native `replace`                                                    |
| 9   | Tool: shell / terminal             | Step 8 `runCmd` (full suite) + Step 9 `runCmd` (focused) -> native `run_shell_command`                                                   |
| 12  | Tool: glob / listDir               | Step 3 `listDir` -> native `glob`                                                                                                        |
| 13  | Tool: grep / search                | Step 5 `grep` -> native `grep_search`                                                                                                    |
| 14  | Tool success                       | Steps 3–7b, 9 (`status: ok`)                                                                                                             |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full suite exits non-zero (`status: error`, `exitCode: 1`); the agent re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                         |

Native tool sequence (in order): `glob, read_file, grep_search, read_file,
write_file, replace, replace, run_shell_command, run_shell_command`.

### M4 blocker — RESOLVED by the proxy -> AHR tool-event bridge

The ScenarioExpectation basis presupposes the real agent's tool activity reaches
the AHR stream (`events.ahr`) so the test can assert `AHR tools == scenario
tools`. AHR agent records (`ToolUse` / `UserInput`) are produced by (a) the ACP
bridge (`CoreEvent::ToolUse`), (b) a native session-file watcher
(`register_session_event` -> `EventFusionBuffer` -> `RecAgentEvent`), or — as of
M4 — (c) the **proxy -> AHR tool-event bridge**: the mock proxy broadcasts an
`ExpectedEventData` per served tool call over a notification socket, the REST
executor buffers those per session and, at session end, mirrors each unconsumed
proxy tool call into `events.ahr` as a `SessionEvent::tool_use` (plus the prompt
as `UserInput`). A no-double-emit guard keeps ACP / native-file agents untouched.

This routes tool activity for non-ACP, no-native-file agents (gemini,
copilot) into the AHR, so the REAL ScenarioExpectation assertion now fires for
them and the `ci_skip_tracker` gap branch is not taken. See the M4 / M5 Status
log in `milestones/Agent-Test-Matrix-Completion.milestones.org`.

## Qwen: applicable event -> concrete scenario step

Mapping of every qwen-**applicable** row above to a concrete step in
`qwen_all_events.yaml`. Qwen Code is a Gemini CLI fork but speaks the OpenAI
chat-completions wire (Alibaba DashScope), so the proxy broadcasts its tool calls
through the generic OpenAI-chat expected-event path. The `toolName` column is the
scenario event type; the native tool name is what
`tool_profiles.rs::map_qwen_tool_call` / the qwen tool-mappings map it to.

| #   | Event                              | qwen scenario step                                                                                                                       |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                     |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                  |
| 4   | Assistant text                     | Steps 2, 4-planning, … and the final summary                                                                                             |
| 6   | Tool: read                         | Step 4 `readFile` (Cargo.toml) + Step 5b `readFile` (lib.rs) -> native `read_file`                                                       |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `write_file`                                                                               |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) + Step 7b `editFile` (lib.rs) -> native `edit`                                                       |
| 9   | Tool: shell / terminal             | Step 8 `runCmd` (full suite) + Step 9 `runCmd` (focused) -> native `run_shell_command`                                                   |
| 12  | Tool: glob / listDir               | Step 3 `listDir` -> native `glob`                                                                                                        |
| 13  | Tool: grep / search                | Step 5 `grep` -> native `grep_search`                                                                                                    |
| 14  | Tool success                       | Steps 3–7b, 9 (`status: ok`)                                                                                                             |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full suite exits non-zero (`status: error`, `exitCode: 1`); the agent re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                         |

Native tool sequence (in order): `glob, read_file, grep_search, read_file,
write_file, edit, edit, run_shell_command, run_shell_command`.

Rows determined N/A for qwen: row 2 (multiple user
turns — harness delivers only the first prompt), row 5 (thinking/reasoning — no
reasoning capture), rows 10/11 (shell streaming/truncation — exercised implicitly
by row 9, not separately asserted, note 3), rows 16/18 (concurrent tool calls,
cancel/interrupt — single-role, ordered-subsequence agreement), row 17 (sub-agent
dispatch — single-role). Row 20 applies: qwen's native session log is compared
with the AHR stream (note 5).

## Copilot: applicable event -> concrete scenario step

Mapping of every copilot-**applicable** row above to a concrete step in
`copilot_all_events.yaml`. GitHub Copilot CLI drives BYOK against the mock proxy
over the OpenAI chat-completions wire, so the proxy broadcasts its tool calls
through the generic OpenAI-chat expected-event path (same as qwen — no
copilot-specific broadcast code). The `toolName` column is the scenario event
type; the native tool name is what `tool_profiles.rs::map_copilot_tool_call`
maps it to.

| #   | Event                              | copilot scenario step                                                                                                                    |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                     |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                  |
| 4   | Assistant text                     | Steps 2, 4-planning, … and the final summary                                                                                             |
| 6   | Tool: read                         | Step 4 `readFile` (Cargo.toml) + Step 5b `readFile` (lib.rs) -> native `view`                                                            |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `apply_patch` (Add File)                                                                   |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) + Step 7b `editFile` (lib.rs) -> native `apply_patch` (Update File)                                  |
| 9   | Tool: shell / terminal             | Steps 3/5 (`ls`/`grep`) + Step 8 (full suite) + Step 9 (focused) `runCmd` -> native `bash`                                               |
| 12  | Tool: glob / listDir               | Step 3 `runCmd` (`ls src/`) -> native `bash` (no listDir mapping for copilot, note 2)                                                    |
| 13  | Tool: grep / search                | Step 5 `runCmd` (`grep -rn …`) -> native `bash` (no grep mapping for copilot, note 2)                                                    |
| 14  | Tool success                       | Steps 3–7b, 9 (`status: ok`)                                                                                                             |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full suite exits non-zero (`status: error`, `exitCode: 1`); the agent re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                         |

Native tool sequence (in order): `bash, view, bash, view, apply_patch,
apply_patch, apply_patch, bash, bash`.

Rows determined N/A for copilot (same reasons as gemini/qwen): row 2 (multiple
user turns — harness delivers only the first prompt), row 5 (thinking/reasoning —
no reasoning capture), rows 10/11 (shell streaming/truncation — exercised
implicitly by row 9, not separately asserted, note 3), rows 16/18 (concurrent
tool calls, cancel/interrupt — single-role, ordered-subsequence agreement), row
17 (sub-agent dispatch — single-role), and row 20 (native session header —
copilot tars its whole `~/.copilot` state dir, note 5).

## Grok: applicable event -> concrete scenario step

Mapping of every grok-**applicable** row above to a concrete step in
`grok_all_events.yaml` (single-role, OpenAI Responses API, no thinking, no
sub-agents). Grok DOES persist a recoverable native session file
(`chat_history.jsonl`), so it uses the NativeFile agreement basis (the native
file is compared against the AHR stream). The `toolName` column is the scenario
event type; the native tool name is what `tool_profiles.rs::map_grok_tool_call`
maps it to.

| #   | Event                              | grok scenario step                                                                                                                       |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                     |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                  |
| 4   | Assistant text                     | Steps 2, 4-planning, … and the final summary                                                                                             |
| 6   | Tool: read                         | Step 4 `readFile` (Cargo.toml) + Step 5b `readFile` (lib.rs) -> native `read_file`                                                       |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `write`                                                                                    |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) + Step 7b `editFile` (lib.rs) -> native `search_replace`                                             |
| 9   | Tool: shell / terminal             | Step 8 `runCmd` (full suite) + Step 9 `runCmd` (focused) -> native `run_terminal_command`                                                |
| 12  | Tool: glob / listDir               | Step 3 `listDir` -> native `list_dir`                                                                                                    |
| 13  | Tool: grep / search                | Step 5 `grep` -> native `grep`                                                                                                           |
| 14  | Tool success                       | Steps 3–7b, 9 (`status: ok`)                                                                                                             |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full suite exits non-zero (`status: error`, `exitCode: 1`); the agent re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                         |
| 20  | Session header / native metadata   | Emitted by grok's `chat_history.jsonl` (parsed on the NativeFile basis)                                                                  |

Native tool sequence (in order): `list_dir, read_file, grep, read_file, write,
search_replace, search_replace, run_terminal_command, run_terminal_command`.

Rows determined N/A for grok: row 2 (multiple user turns — harness delivers only
the first prompt), row 5 (thinking/reasoning — grok captures no model reasoning),
rows 10/11 (shell streaming/truncation — exercised implicitly by row 9, not
separately asserted, note 3), rows 16/18 (concurrent tool calls, cancel/interrupt
— single-role, ordered-subsequence agreement), and row 17 (sub-agent dispatch —
single-role).

## Amp: applicable event -> concrete scenario step

Mapping of every amp-**applicable** row above to a concrete step in
`amp_all_events.yaml`. Amp (Sourcegraph) drives a client-side executor; the
amp-poc-backend serves each scripted tool to the real amp binary as a
`tool_lease` (which amp's local executor actually RUNS) and broadcasts it through
the proxy → AHR tool-event bridge (ScenarioExpectation basis). The `toolName`
column is the scenario event type; the native tool name is what
`tool_profiles.rs::initialize_amp_tools` maps it to.

| #   | Event                              | amp scenario step                                                                                                                        |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                     |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                  |
| 4   | Assistant text                     | Steps 2, 4-planning, … and the final summary                                                                                             |
| 6   | Tool: read                         | Step 4 `readFile` (Cargo.toml) + Step 5b `readFile` (lib.rs) -> native `Read`                                                            |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `create_file`                                                                              |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) + Step 7b `editFile` (lib.rs) -> native `edit_file`                                                  |
| 9   | Tool: shell / terminal             | Step 8 `runCmd` (full suite) + Step 9 `runCmd` (focused) -> native `Bash`                                                                |
| 12  | Tool: glob / listDir               | Step 3 `listDir` -> native `glob` (amp's dedicated file-pattern tool; `pattern` -> `filePattern`)                                        |
| 13  | Tool: grep / search                | Step 5 `grep` -> native `Grep` (amp's dedicated ripgrep tool; scoped with `path` only, since amp's Grep rejects `path` with `glob`)      |
| 14  | Tool success                       | Steps 3–7b, 9 (`status: ok`)                                                                                                             |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full suite exits non-zero (`status: error`, `exitCode: 1`); the agent re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                         |

Native tool sequence (in order): `glob, Read, Grep, Read, create_file, edit_file,
edit_file, Bash, Bash`.

Rows determined N/A for amp (same reasons as gemini/qwen/copilot): row 2 (multiple
user turns), row 5 (thinking/reasoning — no reasoning capture), rows 10/11 (shell
streaming/truncation — note 3), rows 16/18 (concurrent tool calls,
cancel/interrupt — single-role, ordered-subsequence agreement), row 17 (sub-agent
dispatch — single-role), and row 20 (native session header — amp tars its whole
state dir, note 5).

## Cursor: applicable event -> concrete scenario step

Mapping of every cursor-**applicable** row above to a concrete step in
`cursor_cli_all_events.yaml`. Cursor CLI speaks its own Connect/protobuf wire; the
`cursor_proto` mock broadcasts each served AgentService Write/Shell through the
proxy → AHR tool-event bridge (ScenarioExpectation basis). Its dispatch is a
closed 2-arm enum (`file_editor` for write/edit, `shell` for runCmd), so — like
copilot (note 2) — reads/listing/search route through `shell`. The `toolName`
column is the scenario event type; the native tool name is what
`tool_profiles.rs::initialize_cursor_cli_tools` maps it to.

| #   | Event                              | cursor scenario step                                                                                                                     |
| --- | ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | User turn                          | Step 1 `userInputs` (initial prompt)                                                                                                     |
| 3   | Multi-turn assistant/tool exchange | Steps 2–10 (interleaved `llmResponse` + `agentToolUse`)                                                                                  |
| 4   | Assistant text                     | Steps 2, 4-planning, … and the final summary                                                                                             |
| 6   | Tool: read                         | Step 4 `runCmd` (`cat Cargo.toml`) -> native `shell` (no read encoder on cursor's wire, note 2)                                          |
| 7   | Tool: write                        | Step 6 `writeFile` (src/strings.rs) -> native `file_editor`                                                                              |
| 8   | Tool: edit (-> diff)               | Step 7 `editFile` (strings.rs docs) -> native `file_editor` (lossy whole-file overwrite; only the tool NAME is asserted)                 |
| 9   | Tool: shell / terminal             | Steps 3/4/5 (`ls`/`cat`/`grep`) + Step 8 (full suite) + Step 9 (focused) `runCmd` -> native `shell`                                      |
| 12  | Tool: glob / listDir               | Step 3 `runCmd` (`ls src/`) -> native `shell` (no listDir encoder on cursor's wire, note 2)                                              |
| 13  | Tool: grep / search                | Step 5 `runCmd` (`grep -rn …`) -> native `shell` (no grep encoder on cursor's wire, note 2)                                              |
| 14  | Tool success                       | Steps 3–7, 9 (`status: ok`)                                                                                                              |
| 15  | Tool error / failure               | **Step 8 `runCmd`** — full suite exits non-zero (`status: error`, `exitCode: 1`); the agent re-runs a focused suite (Step 9) that passes |
| 19  | Completion / summary               | Step 10 `llmResponse` summary + `complete: true`                                                                                         |

Native tool sequence (in order): `shell, shell, shell, file_editor, file_editor,
shell, shell` (the AHR broadcasts the write arm as `write_file`, which
canonicalizes to the same capability as `file_editor` — see `TOOL_ALIAS_GROUPS`).

Deviation notes:

- **Shell-routed read/list/grep (rows 6/12/13):** cursor's Connect/protobuf wire
  encodes ONLY write-family (`file_editor`) and shell-family (`shell`) tools;
  there are no protobuf encoders for a dedicated read/listDir/grep tool, and
  `CursorToolDispatch::from_tool_call` is a closed 2-arm enum. Building new
  encoders is out of scope (LARGE), so these three rows use `shell`
  (`cat`/`ls`/`grep`) — exactly the codex/goose/copilot precedent (note 2).
- **Session-monotonic broadcast index:** cursor opens a FRESH RunSSE connection
  per turn (and reconnects after a shell tool — e.g. the non-zero-exit full-suite
  run), so the mock's expected-event index is a session-level monotonic counter
  (not per-connection); otherwise the proxy → AHR bridge's
  `sort_by_key(event_index)` would scramble tool order across reconnects.

Rows determined N/A for cursor (same reasons as gemini/qwen/copilot): row 2
(multiple user turns), row 5 (thinking/reasoning — no reasoning capture), rows
10/11 (shell streaming/truncation — note 3), rows 16/18 (concurrent tool calls,
cancel/interrupt — single-role, ordered-subsequence agreement), row 17 (sub-agent
dispatch — single-role), and row 20 (native session header — cursor tars its
whole state dir, note 5).
