# Activity View Fidelity Audit (2026-11-05)

> **Status:** Evidence for [Activity-View-Fidelity.md](../../specs/Activity-View-Fidelity.md).
> Findings come from reading code, goldens and tests; nothing here was
> produced by running the suites, except where a line says "verified".

Operator request: evaluate that the screens we show for each state of the
third-party native TUI do not lose information, and critically evaluate the
existing golden snapshots for preservation, not just "matches the last
accepted output".

## Headline

- No test in any layer (AH TUI, WebUI, Electron) compares an activity view to a
  native-TUI capture or to a checklist derived from one. The only paired
  suite, `dual_ui_parity`, asserts a handful of substrings, auto-creates
  missing goldens, and accepts regenerated ones.
- Only two real-agent terminal captures exist (Claude Code and Codex, one
  echo turn each). Sub-agents, long output, questions, permission prompts,
  compaction, plan mode, todos, errors and cost have no native reference at all.
- Accepted goldens that lose information are bugs. They are listed below.

**WebUI "F0" — live finding (2026-11-05, `webui-qa`).** A read-only capture of
the first 50 sessions' event streams on one hub (3599 payloads, including
interactive Claude `ah-lite` sessions) contains no `thought`, `tool_use`,
`tool_result`, `thinking` or `tool_execution` events, and no
`[session-file:thinking]` log prefixes. The streams carry lifecycle,
anti-halting, inbox, `agent_question`, `orchestration`, `status` and `error`
events only. For those sessions the WebUI cannot render thought or tool cards
at all, so the event-name mismatch (`thought`/`tool_use` vs
`thinking`/`tool_execution`) is secondary: the content never reaches the
hub, or is not ingested. Scope: one hub, 50 sessions; other launchers and
sessions with a recorder-fed stream are unchecked. This makes content
delivery the first WebUI fidelity defect (milestone AF-M8, now ahead of the
card work for hub-hosted sessions).

---

# Part 1. AH TUI

# Audit: information preservation in the AH TUI Activity view

Repo `/home/zahary/ah/activity-fidelity/agent-harbor`, branch `activity-fidelity`. Read-only audit.
All test paths are relative to `crates/ah-tui/tests/` unless noted; source paths relative to `crates/ah-tui/src/`.
Evidence labels: **[verified]** read in a golden or in code; **[inferred]** follows from code but no run was done.
I did not run any build or test.

## 0. Headline findings

1. **The dual-UI "parity" goldens do not test parity.**
   - `scenarios/dual_ui_parity.rs:48-93` asserts only substrings on the activity side: `"echo command"`, one of `THOUGHT`/`RAN Bash`/`RUNNING Bash`, and `"RAN Bash"` plus `"executed the echo command"` at the end.
   - On the native side it asserts that no `MARKER_*` token appears and that at least one of `permissions|echo|Codex|Claude|Bash|model:` appears.
   - Nothing compares native content against activity content. Every other check is `assert_ne!(native, activity)`.
   - Both views are then compared against the last-accepted output (`tests/scenario_runner.rs:1126-1133`). `src/golden.rs:166-175` writes the golden and passes if the file is missing, and `UPDATE_GOLDENS` rewrites it.
   - The history is consistent with blind regeneration: commits `1abad49aae1`, `8dddaa2a814`, `63b7fbb39cf` and `a75dd5bf419` each say "Regenerate the ... goldens". That is my inference from the commit messages, not proof.
2. **The activity view drops most of what the native TUI shows.** Details are in section 2.
   - The timeline shows only about 2 cards, because the "New Task" draft box takes 14 or more rows. Older cards fall off the top with no marker (`view/agent_session_view.rs:1655`).
   - The user prompt, model, billing, cwd, spinner and token line, permission mode, effort, `esc to interrupt` and elapsed time are not shown.
   - `Context: 0%` is shown with no data, which contradicts the PRD.
3. **Goldens are ASCII-only.** `buffer_to_framed_ascii` (`tests/scenario_runner.rs:721-746`) keeps only `cell.symbol()` and discards color.
   - The PRD says RAN/EDITED status is conveyed by color (title colored by exit code, per-command success/fail/skipped colors). A golden cannot catch a regression in any of that.
   - Failed and successful commands look identical apart from the output text. `command_trace_failed` shows no exit code.
4. **Timestamps are hard-coded fiction.** Control-box segments are the literal string `"14:22"` for thought, edit, read, delete and user cards, and `"14:30"` for plans (`view/agent_session_view.rs:830,866,884,905,930,1188` and `:1086`). Every golden "shows" 14:22 regardless of the event `ts`. The `.ahr` fixtures carry real timestamps of 2026-07-14T00:00:0x.
5. **Many `SessionEvent` variants are silently dropped by the model** (`view_model/task_execution.rs`, `process_activity_event_with_clock`). See section 4.

## 1. Inventory (grouped by scenario/state)

Variants (size x theme) are collapsed. Counts are files.

| Set | Location | Files | Driven by | State(s) covered | Native reference? |
|---|---|---|---|---|---|
| dual_ui_parity_claude (3 moments x native+activity) | `__goldens__/dual_ui_parity_claude/` | 6 | real `.ahr` replay, `fixtures/dual_ui/claude.ahr` | user prompt, thought, tool call running and completed, final message, header/footer | **YES** (native vt100 capture) |
| dual_ui_parity_codex | `__goldens__/dual_ui_parity_codex/` | 6 | `codex.ahr` | same | **YES** |
| dual_ui_capture/after_session | `__goldens__/dual_ui_capture/` | 2 | `codex.ahr` | final state (duplicate of codex moment3) | **YES** |
| footer_states/all_four | `__goldens__/footer_states/all_four.golden` | 1 | footer test | footer switch label (4 states). The file I opened is mostly comment lines (13 lines) | no |
| Scenario `.txt` goldens: thought_card | `__goldens__/{single_thought,multiple_thoughts,thought_with_reasoning,long_thought,interleaved_thoughts_commands}/` | 5 | `scenarios/thought_card.rs` | thinking/thought, truncation | no |
| Scenario: command_execution | `command_start_chunk_end/command_completed.txt`, `command_failure/command_failed.txt`, `command_with_thoughts/` | 3 | `scenarios/command_execution.rs` | tool call with output, error output | no |
| Scenario: file_operations | `file_edit`, `multiple_file_edits`, `file_edit_with_thoughts`, `large_file_edit` | 4 | `scenarios/file_operations.rs` | edits (count and description only) | no |
| Scenario: user_input | `user_input`, `user_input_custom_author`, `multiple_user_inputs`, `conversation_flow`, `long_user_input`, `multiline_user_input`, `mixed_authors` | 7 | `scenarios/user_input.rs` | user prompt | no |
| **Orphan plan goldens** | `completed_plan`, `initial_plan`, `plan_interleaved`, `plan_update`, `plan_with_priorities`, `plan_with_progress` | 6 | **none**: `scenarios/plan_card.rs` is a 2-line stub (`wc -l`=2) | plan/todos (stale) | no |
| basic_navigation | `__goldens__/basic_navigation/*.golden` | 4 | dashboard nav | not activity view | n/a |
| agent_session render (insta) | `agent_session/agent_session_view_render__agent_activity_view_*` | about 17 scenarios x 6 = 102 | `agent_session_view_render.rs` | basic, hero, hero_thinking, hero_tool_running, hero_pinned_scrolled, dimmed, empty, selected, control_focus, control_expand_focus, thought_markdown, user_multiline, collaborative_user, command_stop_button, output_size_indicator, mixed_sequence, viewport_overflow, pipeline_success, pipeline_partial_failure, command_wrapping | no |
| agent_session event-driven | `agent_session/agent_session_event_driven__*interleaved_{2,3,4}*` | 18 | `agent_session_event_driven.rs` | user prompt unconfirmed (spinner) -> confirmed -> response | no |
| agent_activity module snaps | `agent_activity/agent_activity/*.snap` | 468 files (about 80 scenarios x 6) | `agent_activity/*.rs` | code_block*, command_syntax*, command_trace_e2e* (about 17), diff* (4), dimmed*, footer* (context normal/warning/critical, thresholds), fork_tooltip*, hero_card*, instructions_card*, output_modal*, pipeline* | no |
| snapshots/ | `snapshots/snapshot_agent_question_card__*` (2) | 2 | `snapshot_agent_question_card.rs` | questions | no |
| snapshots/ (other) | `snapshot_indicator_integration__*` (opencode, codex, goose, copilot), `snapshot_session_viewer_status_bar__*`, `snapshot_analytics_screen__*`, `scenario_render__*` | about 29 | PTY or other screens | native viewer, analytics, dashboard: **not the Activity view** | partial (the native viewer captures) |
| Fixtures | `fixtures/dual_ui/{claude,codex}.ahr`, `.session.jsonl`, `.rollout.jsonl` | 4 | n/a | one trivial turn: prompt, thought, one Bash `echo`, final text | n/a |

**Fixture limits [verified].** `claude.session.jsonl` and `codex.rollout.jsonl` are 5 to 6 lines each: user prompt, thought, one `echo` Bash call with empty output, and a final message. The only paired native/activity evidence therefore covers one trivial turn. There is no edit, diff, error, permission, sub-agent, todo, compaction, token or cost in any pair.

## 2. Paired native vs activity, item by item (dual_ui_parity_claude / codex / capture)

Terminal size is 100x30 for all pairs. The activity layout per `view/agent_session_view.rs:1566-1600` is:
- Header: 2 rows, containing only `"Agent Activity <title>"` (`:1610`).
- Timeline: whatever is left.
- Hero: the last row.
- "New Task" draft: `task_entry.height+4`, minimum 8, in practice about 14 rows.
- Footer: 1 row.

### 2.1 Claude

| Item native shows | moment1 (start) | moment2 (mid) | moment3 (end) |
|---|---|---|---|
| Logo + `Opus 4.8 (1M context) · API Usage Billing` | LOST | LOST | LOST |
| cwd `/tmp/.tmpaE7raO` | LOST (not in activity header; the title is the scenario name) | LOST | LOST |
| `❯ Run echo command...` user prompt | present only in moment1, as a card labeled **`NATIVE-SESSION WROTE`** (misattributed: should be YOU/user; the author string is the `NATIVE_SESSION_USER` constant in `ah-cli/src/session_import.rs:165,814`) | **LOST** (scrolled off, no marker) | **LOST** |
| Spinner `✻ Calculating…` / `✢ Schlepping… (1s · ↓ 14 tokens)` (verb, elapsed seconds, token count) | LOST (no hero for the pending state; hero = last event) | LOST (the `RUNNING Bash` card shows `00:00` from a manual clock, not 1s; no tokens) | n/a |
| Tool header `Bash(echo "hello from terminal" > terminal-output.txt)` | n/a | `RUNNING Bash` + `$ echo ...`: PRESERVED (command text), tool-args `description` not shown | `RAN Bash` + `$ echo ...`: PRESERVED |
| `⎿ Running…` / `⎿ (No output)` | n/a | stop button `■` shown: PRESERVED in spirit | `Completed` (native says `(No output)`): wording changed, fine |
| Final answer `● I executed the echo command...` | n/a | n/a | shown, but labeled **`THOUGHT`**: **misattributed** (it is the assistant's reply, not reasoning). It comes from the `AgentMessage` or text path, rendered as `AgentThought` (`task_execution.rs:2369-2383`, `:1981`) |
| `✻ Baked for 1s` (turn duration) | n/a | n/a | LOST. `RAN Bash` shows `00:00` where the real run was about 1s |
| Interim assistant text `I'll run the echo command...` | shown as THOUGHT (native never showed it; it is extra, good) | shown | scrolled off |
| Permission mode `⏵⏵ bypass permissions on (shift+tab to cycle)` | LOST | LOST | LOST |
| `esc to interrupt` | LOST (no interrupt hint, only the tool stop `■`) | LOST | n/a |
| Effort `● high · /effort` | LOST | LOST | LOST |
| Input prompt box `❯` | replaced by "New Task" draft box (a different feature, not the live prompt) | same | same |
| Footer `Context: 0%` | **WRONG / fabricated**: the fixture has no token source. PRD says hidden when no source (`specs/Agent-Activity-TUI-PRD.md` Footer section). The code comment at `view_model/agent_session_model.rs:698-707` says it is "always available (0%)". Commit a75dd5bf says "hidden when no data". Contradiction. | same | same |
| Timestamps on cards | `14:22` hard-coded (event ts is 00:00:00 UTC) | `00:00` | `00:00` / `14:22` |
| Order | user, thought | thought, running | RAN, then final (chronological). The earlier user and thought are off-screen. | 

**Cause of the missing prompt and thoughts: cards that do not fit are dropped silently.** The timeline holds about 2 cards at 100x30 because the draft box takes 14 or more rows. Loop at `view/agent_session_view.rs:1655` (`if total_height + needed > tl_center.height { break; }`). The "N/M ↕" scroll indicator comes from row counts, not height, so nothing says "2 more above". Evidence: `agent_session_event_driven__..._interleaved_4_response__default__120x32.snap` has 3 rows in the model and shows 2, with no `↕`. **[verified]**

### 2.2 Codex

| Item native shows | m1 | m2 | m3 |
|---|---|---|---|
| Banner `>_ OpenAI Codex (v0.144.1)`, `model: gpt-5.2-codex`, `directory: ~`, `permissions: YOLO mode` | LOST | LOST | LOST |
| Tip text | n/a (noise) | n/a | n/a |
| `› Run echo command...` | `NATIVE-SESSION WROTE` card (misattributed) | LOST | LOST |
| `• Working (0s • esc to interrupt)` | LOST | LOST | n/a |
| `• Ran echo "..." / └ (no output)` | n/a | **MISMATCH**: native shows the command already `Ran` (completed). Activity still shows `RUNNING Bash`, with a stop button, for the same recording prefix. The structured event stream lags the PTY. Not a loss of data, but the golden freezes a visible contradiction. | `RAN Bash`, `$ echo`, `(no output)`: PRESERVED |
| Tool name | Codex says `Ran`; activity says `Bash` (the fused tool name; native has no tool name) | | |
| Final message `• I executed...` | n/a | n/a | shown as `THOUGHT` (misattributed), as in Claude |
| `gpt-5.2-codex default · ~` status line | LOST | LOST | LOST |
| `› Implement {feature}` input placeholder | replaced by "New Task" draft | | |
| Footer `Context: 0%` | wrong, as above | | |
| m1 native has a stray `s under temporary dir "/tmp" (codex_home: ...)` line | native-side noise, not an activity issue | | |

### 2.3 dual_ui_capture/after_session

It is byte-identical in content to `dual_ui_parity_codex/moment3_end`, so it is a duplicate. Scores are the same as the codex m3 row.

## 3. Non-paired snapshots (no native reference)

Where I could not determine a native screen I say "no native reference". Judgement below is against the PRD, the spec and the `SessionEvent` content the test injects.

| Snapshot set | Observation | Verdict |
|---|---|---|
| `view_render__basic` | Thought + `RUNNING runCmd` with `$ runCmd` and last log line. Test passes `tool_args "{}"`. | PRESERVES the injected data. No native reference. |
| `mixed_sequence` | Test injects 7 rows (user, thought, grep tool + result, `AgentRead`, `AgentEdit`, `AgentDeleted`). At 120x32 only EDITED and DELETED are visible. At 80x24 only DELETED. Everything else is clipped silently. | **LOSES DETAIL** (the golden hides its own inputs). `AgentRead src/main.rs 10-20` never appears in any size. |
| `thought_markdown` | Long first line truncated with `...` (not wrapped). Raw `**Analysis**` and backticks left un-rendered. Bullets rendered as `•`. Code block header `rust  ❐` rendered. | **LOSES DETAIL** (truncation at `view/agent_session_view.rs:307-319`). |
| `user_multiline` | Same truncation on the long line (`never b...`). Fenced code left as a raw `` ``` `` block (not highlighted, inconsistent with thought cards). | **LOSES DETAIL** |
| `viewport_overflow` | 15 thoughts, 2 shown, with `15/15 ↕`. | PRESERVES (the indicator exists). Note the indicator shows `15/15` while 13 cards are hidden. |
| `hero_*`, `collaborative_user`, `empty`, `selected`, `control_*`, `dimmed` | UI-state tests (focus, selection, dimming). Color and focus are not visible in ASCII. | Not information tests. Cannot be judged. |
| `pipeline_success` / `partial_failure` | `$ cat data.txt 1.0KB \| grep foo 0B \| sort 0B`, then one output line. Status carried only by color (invisible in the ASCII golden). | **LOSES DETAIL in the ASCII golden**: no exit code, no failed-segment marker. |
| `output_size_indicator` | `$ cat large_file.txt 2.3KB`, `File displayed successfully`. Only one output line, no body. | LOSES DETAIL (output is one line). |
| `command_wrapping` | The 78-char command fits on one line at 80x24. Test name promises wrapping; it is not exercised at that width. | Weak test. |
| `event_driven interleaved_2/3/4` | Spinner `⠋` shown on unconfirmed, then removed. In step 4 the "Initial thought" card falls off, with no marker (see 2.1). | State logic PRESERVED. Clipping LOSES DETAIL. |
| `agent_activity/*` command_trace_e2e | `large_output`: 100 files listed, the card shows the last line (`./src/file_99.rs`) only. `failed`: `cat: ...: No such file` shown, exit code absent. `stderr_first`, `interleaved_output`: only one last line is kept (`CommandChunk` keeps the last non-empty line). | **LOSES DETAIL** for any multi-line output. |
| `agent_activity/diff*` | `diff_large` shows `@@`, `+`, `-` lines. Works when `FileEdit.description` already holds a unified diff. | PRESERVES, but only for hand-built input. The real fusion path sends `description` as a free-text field (Claude's `Edit` is a tool call, see 4). No native reference. |
| `footer_*` | Context% thresholds, text only; the color check lives in code asserts. | OK for what it tests. |
| `snapshot_agent_question_card` (unanswered/answered) | Prompt, options (cursor `>`), answered line `You answered: API key`. Has structural asserts independent of the snapshot (`snapshot_agent_question_card.rs:84-120`). | PRESERVES. This is the only snapshot test with a content assertion beyond the snapshot. No native reference. It models AH's AgentQuestion, not Claude's tool-permission prompts. |
| Scenario `.txt` goldens (thought/command/file/user) | Frames the VM rows. `command_completed`: `$ cmd[1234]` plus last chunk. `command_failed`: `$ cmd[5678]` plus `! error[E0433]`. | **WRONG**: the executable and args from `CommandStart` are overwritten by the first `CommandChunk` and never shown. The card reads `cmd[PID]`. See 4. `thought_with_reasoning` is a no-op: the helper hardcodes `reasoning: None` (`scenario_runner.rs:793-799`; the test comment admits it). `file_edit` shows only `+10 -3` and the description. |
| Orphan plan goldens | Not exercised: `scenarios/plan_card.rs` is a stub. `plan_with_progress.txt` shows the **old footer** (`Alt+↑↓ Select Card Ctrl+↑↓ Fork    Target: main    Context: 45%`), which the PRD says was removed. | **Stale / dead**. They give false confidence that plan/todos are covered. |
| `snapshot_indicator_integration__*` (native codex capture) | Shows native `collab: SpawnAgent` / sub-agent text. This is a native-only artifact. The activity view drops `SubAgent` events (`task_execution.rs:2265`). | Evidence a sub-agent is visible in native but not in activity, but there is **no paired golden**. |

## 4. Where info is dropped (code locations) [verified by reading]

`view_model/task_execution.rs`, `process_activity_event_with_clock` (starts at line 1972):

| Lost information | Location |
|---|---|
| `Thought.reasoning` (extended reasoning) ignored; only `thought` is used | `:1981-2005` |
| `ToolResult.tool_output` reduced to its **first line** (`lines().next()`); full output not stored in the row | `:2094-2130` (in `ToolResult`) |
| `ToolUse.tool_args`: only `"command"` for `bash/shell/execute/terminal/run_command` is kept. Read/Edit/Write/Grep/Glob/Task/WebFetch args (path, pattern, description) are dropped, so the card says `$ Read` / `$ Edit` | `:2646-2676` (`is_bash_like_tool`, `command_from_tool_args`), `:2026-2049` |
| `CommandStart` executable/args are stored in `last_line`, then overwritten by the first `CommandChunk`; the card header is `cmd[PID]` and `$ cmd[PID]` | `:2278-2304`, `:2306-2325` |
| `CommandChunk`: only the last non-empty line is kept; no scrollback, no per-stream split | `:2306-2325` |
| `CommandEnd` exit code only becomes text if `last_line` is empty (`exit code: N`); otherwise only the status color encodes it | `:2327-2362` |
| `Status` events ignored (no queued/provisioning/running/idle/errored banner) | `:2133` |
| `FileRead` dropped (no READ cards from real events; the READ card exists only via `push_row` in tests) | `:2253` |
| `FileWrite`, `RawAcpMessage` dropped | `:2365`, `:2257` |
| `WorkspacePrepared` (cwd) dropped | `:2261` |
| `SubAgent`, `Delegation`, `Orchestration` dropped (sub-agents invisible) | `:2265-2268` |
| `TurnComplete`: only token counts are summed into the footer; stop reason, model and cost are dropped | `:2428`, plus `view_model/agent_session_model.rs:538-547` |
| `LlmRequest` dropped (TODO in code) | `:2432` |
| `SessionAccount` (account/billing/plan badge) dropped | `:2472` |
| `Log` errors become a `THOUGHT` card with an `Error:` prefix; there is no distinct error card | `:2069-2090` |
| `FileEdit` carries only counts and `description`; no diff body from real agents unless fusion puts one in `description` | `:2009-2025` |
| Timestamps: rows have no `ts`; the control box prints a constant | `view/agent_session_view.rs:830,866,884,905,930,1188,1086` |
| Tool elapsed time uses `clock.now()` at ingest time, not event `ts`. On replay or catch-up (the spec's M1 path) all durations will be about 00:00. Goldens use a `ManualClock`, so they cannot reveal this. **[inferred]** | `task_execution.rs:2046-2049`, `:2094` |

`view/agent_session_view.rs`:

| Lost information | Location |
|---|---|
| Header holds only the literal `Agent Activity` plus a title string: no model, cwd, account, mode, effort or spinner line | `:1608-1618` |
| Cards that do not fit are silently dropped (no "N more above") | `:1646-1660` (`break` at `:1655`) |
| Draft box eats the screen (`task_entry.height + 4`, min 8) | `:1566` |
| Content lines longer than the card width are truncated with `...`, not wrapped | `:307-319` |
| `Context: N%` always shown (`context_percent_opt` returns `Some`) | `view_model/agent_session_model.rs:698-707` |

Spec gap [verified]: `specs/Agent-Activity-TUI-PRD.md` and `specs/ah-agent-record.md` §6.0.2 state that flipping is "loss-free" only in the sense that both view models stay hydrated. Neither says the activity view must show everything the native TUI shows, and the PRD has no card for model/cwd/effort/permission mode/spinner/duration/compaction/sub-agent/cost. So the spec does not require what the operator expects. This needs a spec amendment (human approval) before the code can be changed.

## 5. Per-golden evaluation

Score key: PRESERVES / LOSES DETAIL / WRONG.

| Golden | State | Agent | Score | Lost / wrong items |
|---|---|---|---|---|
| dual_ui_parity_claude/moment1_start | user prompt, thinking | Claude | **LOSES DETAIL + WRONG** | Missing: `Opus 4.8 (1M) · API Usage Billing`, cwd, spinner `Calculating…`, permission mode `bypass permissions`, `esc to interrupt`, effort `high`. Wrong: prompt card labeled `NATIVE-SESSION WROTE`; `Context: 0%` fabricated; `14:22` hard-coded; "New Task" draft box in place of live input. |
| claude/moment2_mid | running tool | Claude | **LOSES DETAIL + WRONG** | Missing: user prompt (scrolled off silently), `Bash(...)` tool-args description, spinner `Schlepping… (1s · ↓ 14 tokens)` (verb, elapsed, tokens), model/billing/cwd/mode/effort. Wrong: `RUNNING Bash 00:00` vs native 1s; `Context: 0%`. Preserved: command text, running state, stop button. |
| claude/moment3_end | done | Claude | **LOSES DETAIL + WRONG** | Missing: user prompt, interim thought (off-screen), `Baked for 1s`, `(No output)` replaced by `Completed`, model/billing/cwd/mode/effort. Wrong: final assistant reply labeled `THOUGHT`; `RAN Bash 00:00` vs real 1s; `Context: 0%`. |
| codex/moment1_start | prompt + working | Codex | **LOSES DETAIL + WRONG** | Missing: banner (version, model, directory, permissions), `Working (0s • esc to interrupt)`, status line `gpt-5.2-codex default · ~`. Wrong: `NATIVE-SESSION WROTE` label; `Context: 0%`. |
| codex/moment2_mid | tool just finished | Codex | **WRONG** | Native already shows `Ran ...  └ (no output)`; activity still shows `RUNNING Bash` for the same prefix, so the pair is internally contradictory. Prompt lost. Same banner/status losses. |
| codex/moment3_end | done | Codex | **LOSES DETAIL + WRONG** | Missing: prompt, banner, `Working` line, status line. Wrong: final reply labeled `THOUGHT`; `Context: 0%`; `00:00`. Preserved: command, `(no output)`. |
| dual_ui_capture/after_session | done | Codex | same as codex/moment3_end | duplicate |
| agent_session view_render: basic, hero*, dimmed, selected, control_*, collaborative_user, empty, command_stop_button | UI states | none | PRESERVES for what the input contains; color and focus invisible in ASCII | no native reference |
| view_render: mixed_sequence | mixed cards | none | **LOSES DETAIL** | User, thought, grep result and READ row are never visible at any size; only the last one or two cards show. |
| view_render: thought_markdown, user_multiline | long text | none | **LOSES DETAIL** | Truncated line, raw `**` and backticks, un-highlighted fence in user card. |
| view_render: pipeline_*, output_size_indicator, command_wrapping | tool output | none | **LOSES DETAIL** | One output line only; no exit code; status carried by color only. |
| view_render: viewport_overflow | scroll | none | PRESERVES (has the `↕` indicator) | |
| event_driven interleaved 2/3/4 | prompt confirm | none | PRESERVES logic; step 4 hides the first card with no marker | |
| agent_activity/diff* | edits and diffs | none | PRESERVES when a diff is supplied | Real agents' diffs reach the card only via `description` (depends on fusion). **[uncertain]** |
| agent_activity/command_trace_e2e*, pipeline*, command_syntax* | tool calls | none | **LOSES DETAIL** | Multi-line output reduced to the last line; no exit code text; no stderr/stdout split besides the `! ` prefix. |
| agent_activity/footer*, instructions_card*, hero_card*, dimmed*, fork_tooltip*, output_modal*, code_block* | UI chrome, modals, markdown | none | PRESERVES (UI behavior) | `output_modal` shows full output only when a modal is opened with preloaded text; the row itself stores only one line **[inferred]** |
| snapshot_agent_question_card | questions | none | PRESERVES | AH's own question mechanism only; no native permission prompt. |
| Scenario thought `.txt` | thought | none | PRESERVES; `thought_with_reasoning` is a **no-op test** | reasoning never injected |
| Scenario command `.txt` | tool call | none | **WRONG** | `cmd[PID]` replaces the executable and args. |
| Scenario file `.txt` | edit | none | **LOSES DETAIL** | counts and description only, no diff. |
| Scenario user_input `.txt` | prompt | none | PRESERVES (multi-line long text may truncate) | |
| Plan `.txt` x6 | todos | none | **STALE / not run** | Old footer (`Target: main`); no test drives them. |

## 6. Assertions beyond "matches last accepted output"

- `agent_session_view_render.rs`, `agent_session_event_driven.rs`, `agent_activity/*.rs` mostly use `insta::assert_snapshot!` only. A few tests assert on styles or buffer cells (footer color, modal color, scrim, `find_text`).
- Scenario tests (`scenarios/*.rs`) assert row count and row type with `contains_text` through `VmAssertion::ActivityRow` (VM-level, not render-level). That is better than pure golden matching but only checks the injected text reached the VM.
- `snapshot_agent_question_card.rs` has structural asserts independent of the snapshot (the best example).
- `dual_ui_parity.rs`: see section 0.1. It is the weakest, given its stated purpose (`golden.rs:11-20` and the file header say it exists "to review whether the richer Activity UI omits anything shown in the real native TUI") and nothing checks it.
- None of the tests use real-agent fixtures other than the single echo turn.

## 7. States with NO golden at all (or no meaningful coverage)

| State | Coverage |
|---|---|
| Sub-agents / delegation / orchestration | none in activity; event dropped (`task_execution.rs:2265`). Native evidence exists only in `snapshot_indicator_integration` (`collab: SpawnAgent`). |
| Permission prompts (tool approval, Claude `Do you want to proceed?`, Codex approvals) | none. Only AH `AgentQuestion`. |
| Errors (API error, tool crash, rate limit) | none distinct. Log errors become `THOUGHT` `Error:`. |
| Compaction / `/compact` / context-summary | none; no event type exists. |
| Plan mode (Claude plan mode, exit-plan approval) | none. |
| Todos | only 6 orphan stale goldens; the test is a stub. |
| Cost / usage / billing / token-per-turn display | none. Only a `Context: N%` footer. |
| Model / cwd / permission mode / effort header | none; the information is not in the model. |
| Spinner / status line (`Schlepping…`, `Working (0s)`) | none. |
| Idle / awaiting-input state | only `instructions_card_idle` (draft box). Nothing for the agent's turn ending. |
| Edits with real diffs from Claude `Edit`/`Write`, Codex `apply_patch` | none from real sessions. |
| Multi-line / large tool output, stderr | only last line. No full-output golden. |
| READ / file-read cards from real events | none. |
| Reasoning / extended thinking | none (`reasoning` never set). |
| Gemini, OpenCode, Goose, Copilot, Cline activity view | no activity goldens; native capture only. |
| Real non-Bash tools (Grep/Glob/Read/Task/WebFetch) | none; they would render as `$ <Tool>`. |
| Color and status | not representable in the ASCII goldens. |

## 8. Uncertainties

- I did not run anything. Layout claims come from reading goldens plus `render_agent_session`.
- The `.ahr` fixtures are compressed; I read the same sessions from `*.session.jsonl` and `*.rollout.jsonl`. I assumed they match the `.ahr` contents.
- How a real fused `FileEdit.description` is populated (diff or text) was not traced.
- The `14:22` value looks constant, but I did not check whether some other path overrides it at render time. Grep found only the literals above.
- I did not verify the claim that `RAN` duration is wrong on replay; the golden uses `ManualClock`.
- The `output_modal` full-output source was not traced.

---

# Part 2. WebUI and Electron

# WebUI / Electron activity timeline: information-preservation audit

Repo: /home/zahary/ah/activity-fidelity/agent-harbor (branch activity-fidelity, HEAD d99fdcbdc64). Read-only audit, nothing run.
All `webui/app/src/{viewmodel,state,hooks}/activity*` files are 6-line re-exports. The real code is in `webui/shared/src/` (abbreviated `S/` below). `A/` = `webui/app/src/`.

Confidence tags: [CODE] read directly in source; [INFERRED] follows from code but I did not execute it; [UNVERIFIED] needs a live check.

## 0. Architecture (what an event goes through)

Two independent pipelines, both lossy by design.

1. Task-list "3 activity rows" (session card):
   - `S/state/types/index.ts` `applyEventToActivity` (L176-262), `formatActivityRow` (L136-151).
   - A second implementation exists: `S/state/activity-rows.ts` `reduceActivityRows` (L153-231).
   - Hard cap: `.slice(-3)`.
2. Task Details "Activity timeline" (the view the operator means):
   - Events: `useActivityTimeline.ts` `convertSessionEventToCard` (L637-685) maps each event to an `ActivityCard`.
   - Cards: `S/components/task-details/ActivityTimeline.tsx` `renderCardContent` (L300-560) maps each card to a component.
   - Sub-agents take a separate path (L1159-1189) through `SubAgentCardVM`.
   - On reload, history comes from REST (`recent_events` plus compact "timeline moments") and then SSE replay.

## 1. Headline structural findings

### F0 [CODE + spec, one gap UNVERIFIED]: wire vocabulary mismatch

- The server contract emits `thought`, `tool_use` (`tool_name`, `tool_args`, `tool_execution_id`, `status`), `tool_result` (`tool_output`, `tool_execution_id`, `exit_code`, `output_metrics`, `pipeline_stages`) and `error`.
  - `crates/ah-rest-api-contract/src/types.rs` L3571-3660, enum at L5472.
  - `specs/REST-Service/API.md` L1256-1257, L1689-1698.
  - `crates/ah-rest-server/src/handlers/sessions.rs` L12366-12420 serializes the event with serde and does no renaming.
- The WebUI client passes the payload through untouched. `js-libs/rest-client/src/client.ts` L1658-1690 does `JSON.parse` and calls the handler.
- The WebUI only recognises `thinking` and `tool_execution`:
  - `js-libs/rest-client/src/types.ts` L1793.
  - `S/hooks/useActivityTimeline.ts` L637-685.
  - `S/state/types/index.ts` L176-262.
- A grep of `webui/shared/src`, `webui/app/src` and `js-libs/*/src` for `'tool_use'`, `'tool_result'` and `'thought'` finds no timeline handling. The only hit is a membership check in `A/components/task-feed/session/useSessionLiveActivity.ts` L67.
- Consequence: on a real server stream, thoughts, tool calls, tool results and errors would all fall through to `return null` (L684), unless a layer I did not find translates them. Only the following would render:
  - `file_edit`, `file_read`, `user_input`, `turn_complete`.
  - `log`, which becomes an orchestration card.
  - `agent_question`, `sub_agent`, `delegation`, `orchestration`, `llm_request`.
- Every test fixture and the YAML scenario runner use the WebUI vocabulary (`thinking`, `tool_execution`), so no test could notice the mismatch.
  - `A/test/scenario-runner.ts` L309-415 hand-translates scenario steps into `thinking` / `tool_execution`.
  - `specs/Mock-Server-Design.md` L235 uses the same vocabulary.
- Status: strongly suggested by code. Please confirm with one live Claude session: log the first `session` SSE payloads in the browser. If the real stream does contain `thinking` / `tool_execution`, drop F0 and keep the rest.

### F1 [CODE]: tool call and tool result are never joined

- Each `tool_execution` event becomes its own `ran` card. `generateCardId` hashes the whole event JSON (L131-134), so start and completion are distinct cards. There is no `tool_execution_id` or `tool_call_id` correlation.
- `tool_status` is never mapped (L409-425).
- `RanCard` is "running" whenever `exitCode === undefined` (`ActivityTimeline.tsx` L333). A start card, and any result without `exit_code` (Read, Grep, MCP tools), therefore stays a spinner forever.
- This is encoded as expected in `A/hooks/__tests__/useActivityTimeline.test.ts` L471 `test_started_tool_without_exit_code_stays_running`.
- Wire note [UNVERIFIED]: the contract's `exit_code` is "u32::MAX means not set". If that sentinel reaches the client, it would render as exit 4294967295.

### F2 [CODE]: tool arguments are dropped for non-shell tools

- `buildCommandDescription` (L432-472):
  - Bash-like tools: only the `command` string is kept.
  - Read/Write/Edit: only the path is kept.
  - Everything else becomes `Name (key1, key2)`. Argument names only, values lost.
- Lost examples: Grep pattern and path, Glob, WebFetch URL, `Task` sub-agent prompt, MCP arguments, Edit `old_string` / `new_string`, TodoWrite items.
- Bash `description`, `timeout` and `run_in_background` are dropped.
- Test `test_generic_tool_includes_arg_names` (useActivityTimeline.test.ts L431) encodes names-only as expected.

### F3 [CODE]: diffs and edit content never reach the EDITED card

- `convertFileEditEvent` (L476) keeps only path, additions and deletions. `FileEditEvent.diff_preview` (`js-libs/rest-client/src/types.ts` L1593) is discarded.
- `renderCardContent` `edited` (ActivityTimeline.tsx ~L370) maps `{path, linesAdded, linesRemoved}` only.
- `EditedCard.tsx` supports `file.diffPreview` (L45, L219, L278), but nothing ever supplies it. This is dead UI.
- `SessionDiffEvent` (full old/new text, `tool_execution_id`, `full_diff_url`) returns null (L682-684). It is asserted as null by `test_diff_event_returns_null` (useActivityTimeline.test.ts L723).
- The PRD says "Click file to scroll to diff in right panel" (WebUI-PRD ~L690).

### F4 [CODE]: plan, todo and error events produce no card

- `plan` returns null (comment L682). Asserted as expected by `test_plan_event_returns_null` (test L715).
- `PlanCard` is fully built and unit-tested (`A/components/task-details/cards/__tests__/PlanCard.test.tsx`) but unreachable from any event.
- `case 'plan'` in ActivityTimeline.tsx (L428) renders only if a card of type plan is added by something else, and nothing adds one.
- `error` (`SessionErrorEvent`) has no converter. Agent errors never appear in the timeline.
  - The REST moment label would show "Error: ..." (sessions.rs L1250), but the web filter drops it (see F6).
- `status` is swallowed (L1140). There is no "session failed / cancelled / completed" card in the timeline.
- `awaiting_input`, `resumed`, rate-limit and account-switch events are handled only inside the question lifecycle, or not at all.
- `context_files` and `progress` are not rendered as cards in the timeline.

### F5 [CODE]: sub-agents are one mutable summary card

- `useActivityTimeline.ts` L1159-1189 creates a single card `sub-agent-<id>` per sub-agent.
  - `addCard` is used once. Later events call `updateCard`, so the card keeps its first position and first timestamp.
- Content is `latestActivity` (a one-line summary), `activityLines` (last 3 events), status and `eventCount`.
- `S/viewmodel/sub-agent-card-vm.ts`:
  - `summarizeLatestActivity` (L38-58): thoughts cut at 60 chars; tool calls reduced to `Using: <tool>`; no args, no output.
  - `formatActivityLines` (L66-78): filters to 5 types and keeps `.slice(-3)`. Sub-agent tool results, errors and final answers are excluded.
  - `allEvents` holds the full inner stream, but no view reads it.
- `HarnessActivityCards.tsx` L98 renders lines with `truncate` (CSS ellipsis, no expand).
- The "View activity" drill-down button only renders if `onDrillDown` is passed (L101). `renderCardContent` never passes it (ActivityTimeline.tsx L483-510; grep shows no other caller). `drillIntoSubAgent` exists in the VM (activity-timeline-vm.ts L1228) but no view consumes `_subAgentStack`.
  - PRD L1586-1591 requires the button. The feature is spec'd, wired in the VM and absent in the UI.
- Inner `tool_execution`, `thinking` and `file_edit` of the sub-agent never become RAN / THOUGHT / EDITED cards.
- Misattribution:
  - Sub-agent events are never labelled as such in the main flow.
  - The card is positioned at the first sub-agent event, so the parent's later events interleave around a stale card.
  - A `Task` tool call in the parent shows only as `Task (description, prompt, subagent_type)` (F2), with no link to the sub-agent card.
- Reload loses sub-agents entirely (F6), because the hydration path has no `sub_agent` branch (`convertSessionEventToCard` L637-685).
- Task-list rows: `state/types/index.ts` L245-250 renders a sub-agent as `[Sub-agent <id>] <innerType>` (for example `tool_execution`), so the content is lost and the sub-agent id is opaque.

### F6 [CODE]: reload and hydration path is a different, much poorer data source

- `A/routes/(app)/tasks/[id].tsx` L1816-1848 builds `initialActivityEvents` from `timelineMomentsToSessionEvents(timeline)` followed by `task.recent_events`.
- `recent_events` is capped at 3 (`crates/ah-rest-server/src/handlers/sessions.rs` L1571-1573; test L13905).
- Timeline moments carry only a label (and a description for `log`), not content.
  - `event_label` (sessions.rs L1238-1300): Thought is "Agent reasoning"; ToolUse is "Tool started: X"; Log is cut at 80 chars; Error at 80; UserInput at 64.
  - `A/lib/session-timeline-events.ts` L53-100 keeps only `status`, `orchestration`, `log`, `tool_use` and `tool_result`, so thoughts, edits, reads, user input, plan, errors, turn_complete and sub-agent moments are dropped.
  - Tool moments become `orchestration` events named `tool_started` / `tool_finished`, shown as label-only lines with no command, args or output.
- Misordering [INFERRED]:
  - Hydration order is "all timeline events, then up to 3 recent events". No sort happens (`ActivityTimelineVM.addCard` L348-363 is a plain push).
  - SSE then replays full history (`sessions.rs` `build_session_event_sse` L11207+, history replayed first). Replayed events are appended after the hydrated ones.
  - Likely result: duplicate tool lines (orchestration "Tool started" plus the SSE card) and out-of-order history. Dedup keys differ across the two forms (`activityCardDedupKey` L322-341 only normalises orchestration). Needs a live check.
- Completed sessions: `task-details-activity-timeline-integration.test.tsx` L344 "renders completed activity without opening SSE". For completed sessions the REST data is all the operator sees.

### F7 [CODE]: turn-complete and cost information

- `convertTurnCompleteEvent` (L533) produces a `completed` card with `accomplishments: ['Input tokens: N', 'Output tokens: N']`.
- `renderCardContent` `completed` (ActivityTimeline.tsx L416-419) passes only `summary` to `TaskCompletedCard`. The token counts are lost at render.
- `Turn complete: tool_use` shows a green "TASK COMPLETED" card after every tool-using turn (mislabelled, semantically wrong).
- There is no per-turn cost, model or cache info. The `llm-request` card carries model and tokens, but only if `llm_request` events are emitted.
- `S/viewmodel/activity-card-vm.ts` L670 `calculateOutputSize` yields tokens ≈ chars/4, a rough estimate rather than the real count.

### F8 [CODE]: questions and permission prompts

- `agent_question` is first-class and the best-covered state: kinds free_form, single_choice, multi_choice, confirmation; answers go to the server; resolved or retired state; REST and SSE reconciliation (`agent-question-lifecycle.ts`).
- Losses:
  - `AgentQuestionCard.tsx` renders `option.label` only (L238, L287, L339).
    - `SessionAgentQuestionOption.description`, `preview` and `recommended` (types.ts L1269-1280) are never displayed. Claude's AskUserQuestion option descriptions are the main content.
    - Claude's `header` and multi-question calls: the event has a single `prompt` and the options list. [UNVERIFIED] whether the executor splits multi-question calls into several events.
  - After an answer the card shows RESOLVED and the answer. The original `tool_use` for AskUserQuestion does not appear separately.
- Permission prompts:
  - Native permission prompts ("Allow Bash(rm -rf)? y/n") have no activity card of their own. Domain and sudo approval cards (`DomainApprovalCard`, `SudoApprovalCard`) exist but are fed by separate hooks (`useDomainApprovals`, `useSudoApprovals`), not the event stream.
  - The YAML runner flattens `agentPermissionRequest` to a `log` event (scenario-runner.ts L419-425) and `agentPlan` to a `log` (L412-417).
  - `permission-request` / `permission_*` scenarios in `tests/scenarios/{permissions,event-types}` are not consumed by any WebUI test (grep: only `webui-state/` and `webui/` dirs are loaded).

### F9 [CODE]: long tool output

- `RanCard.tsx` `OutputDisplay` (L325-331): first 10 lines (head, not tail), `max-h-60`, with a Show more/less button and an `OutputInspectionModal`. This is good: expandable and nothing silently dropped at the card level.
- But the data feeding it is lossy: `output: event.tool_output ?? event.last_line ?? ''` (L419).
  - Streaming `last_line` replaces rather than accumulates, so intermediate output is lost.
  - A completion with output creates a second card (F1).
- Task-list rows (`formatActivityRow`) show `Tool usage: <name>: <whole output>` on one line, with CSS truncate and no expand (`TaskCard.tsx` L530).
- Native shows the tail of long output with a "+N lines (ctrl+o to expand)" convention. The WebUI shows the head. Not equivalent, but expandable.

### F10 [CODE]: cards that preserve well

- THOUGHT: full text, markdown (`ThoughtCard.tsx`).
  - The `reasoning` field of `SessionThoughtEvent` is not mapped.
- READ: path and line range (but not content, as in native).
- USER: full text.
- RAN: command, exit code, pipeline stages, output line numbers, stderr gutter, copy, link spans.
- Log and orchestration: multiline preserved.
- Click-to-open link spans.

## 2. (a) Inventory: tests, scenarios and goldens vs. state

Legend: Y = asserted with real content; S = shape or presence only; N = none.

| Artifact | Layer | Agent | think | tool+output | edit/diff | sub-agent | question/permission | error | compaction | plan/todo | cost/context | idle |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| tests/scenarios/webui-state/thinking_activity_rows.yaml | task-list rows | none (synthetic) | Y | N | N | N | N | N | N | N | N | N |
| .../tool_with_last_line.yaml | task-list rows | synthetic | N | S (only "Tool usage: runCmd") | N | N | N | N | N | N | N | N |
| .../file_edit_activity.yaml | task-list rows | synthetic | N | N | S (path, counts; oldText/newText never checked) | N | N | N | N | N | N | N |
| .../mixed_event_scrolling.yaml | task-list rows | synthetic | Y | S | S | N | N | N | N | N | N | N |
| .../session_lifecycle.yaml | task-list rows | synthetic | Y (1 row) | N | N | N | N | N | N | N | N | N |
| tests/scenarios/webui/click-to-open.yaml | timeline | synthetic | S | N | N | N | N | N | N | N | N | N |
| A/state/__tests__/activity-row-formatting.test.ts (~80 cases) | task-list | synthetic | Y | Y (output) | S | N | N | N | N | N | N | N |
| A/state/__tests__/activity-rows.test.ts (~70) | rows reducer | synthetic | Y | Y | S | N | N | S ("error" -> toolKind undefined only) | N | S (toolKind only) | N | N |
| A/state/__tests__/sessions-live-activity.test.ts | LiveStore | synthetic | Y | Y | Y | N | N | N | N | N | N | N |
| A/hooks/__tests__/useActivityTimeline.test.ts (2350 lines) | timeline conversion | synthetic (comment mentions "Claude Code `Bash`", L388) | Y | Y (single event) | S (counts) | S (session-reset test L2180) | S (question lifecycle) | N | N | asserted null | S (turn-complete tokens) | N |
| A/viewmodel/__tests__/sub-agent-card-vm.test.ts | sub-agent VM | synthetic | S | S | S | Y (summaries) | N | N | N | N | N | N |
| A/viewmodel/__tests__/activity-card-vm.test.ts, activity-timeline-vm.test.ts, timeline-vm.test.ts, agent-activity-vm.test.ts | VM state (expand, hero, search) | synthetic | S | S | N | N | N | N | N | N | S (output size) | N |
| A/components/task-details/cards/__tests__/{Ran,Edited,Plan,Thought,Read,Deleted,User}Card.test.tsx | component | synthetic props | Y | Y | Y (EditedCard diff via props only) | N | N | N | N | Y (PlanCard, but unreachable) | N | N |
| A/components/task-details/__tests__/HarnessActivityCards.test.tsx | component | synthetic | N | N | N | Y (card chrome) | N | N | N | N | N | N |
| A/components/task-details/__tests__/sse-to-component-integration.test.tsx | SSE to VM | synthetic | Y | Y | Y | N | N | N | N | N | N | N |
| A/routes/(app)/__tests__/task-details-activity-timeline-integration.test.tsx | route | mock | S (1 log card) | N | N | N | Y (answer route L429) | N | N | N | N | N |
| A/test/__tests__/agent-question-m6-*.test.ts(x) | question | mock | N | N | N | N | Y | N | N | N | N | N |
| A/lib/__tests__/session-timeline-events.test.ts | REST hydration | synthetic | N | S | N | N | N | N | N | N | N | N |
| A/__tests__/{fm3-thought-link,click-to-open-file}.test.tsx | link spans | synthetic | Y | S | N | N | N | N | N | N | N | N |
| A/components/task-details/__tests__/{ContextFilesPanel,HeroCard,TaskDetailsShell,ActivityTimeline*}.test.tsx | components | synthetic | S | S | N | N | N | N | N | N | S | N |
| A/viewmodel/__tests__/context-window-indicator.test.ts | context | n/a | N | N | N | N | N | N | N | N | Y (indicator VM only) | N |
| e2e-tests/tests/agent-question-m6-inline-card.spec.ts, agent-question-m6-inbox-on-stop.spec.ts | Playwright | mock | N | N | N | N | Y | N | N | N | N | N |
| e2e-tests/tests/fixed-height-cards.spec.ts | Playwright | mock | S | S | S | N | N | N | N | N | N | S ("Waiting for agent activity") |
| e2e-tests/tests/session-viewer-m6-click-to-open.spec.ts | Playwright | mock (`thinking`) | S | N | N | N | N | N | N | N | N | N |
| e2e-tests/tests/complete-rest-m1-task-details.spec.ts (L335 one tool_execution), complete-rest-m12/m10 | Playwright | mock | N | S | N | N | N | N | N | N | N | N |
| e2e-tests/tests/visual-regression.spec.ts + visual-regression.spec.ts-snapshots/*.png | pixel golden | mock | N | N | N | N | N | N | N | N | N | Y (session-details golden is an empty-activity page) |
| electron-app/tests/{basic,static-integration,webui-loading,account-limits,shortcuts-and-protocol,session-crossread-linux}.spec.ts, e2e/onboarding-*.spec.ts | Electron | none | N | N | N | N | N | N | N | N | N | N |

Notes:
- No `.snap` / `__snapshots__` files exist in the WebUI. The only goldens are the 40-odd PNGs under `webui/e2e-tests/tests/visual-regression.spec.ts-snapshots/`.
- `tests/scenarios/{agent-compaction,errors,permissions,event-types,mock-agent,...}` hold rich scenarios. No WebUI test loads them; only `webui-state/` and `webui/` are consumed (`A/test/__tests__/yaml-state-transitions.test.ts` L42, `scenario-infrastructure.test.ts`, `e2e-scenario-tests.test.ts` [not fully read]).
- The Rust side has `crates/ah-tui/tests/__goldens__/...` (outside this task's scope). I did not audit it.

## 3. (b) Per-test evaluation

| Test | State | Agent | Score | Lost or wrong items | Code location |
|---|---|---|---|---|---|
| webui-state/thinking_activity_rows.yaml | thinking in task-list rows | synthetic | LOSES DETAIL (encodes 3-row cap) | Rows 1-2 deliberately evicted (`activityNotContains`); only the last 3 thoughts are visible; this view is not the activity timeline. Event vocabulary is `thinking`, not the wire `thought` (F0) | S/state/types/index.ts L176-262; scenario-runner.ts L309-350 |
| webui-state/tool_with_last_line.yaml | tool with progress | synthetic | WRONG (assertion does not test what the description claims) | Description says "last_line updates in place... completion produces tool output", but asserts only `Tool usage: runCmd`. Progress messages ("Scanning 10/100") and the real command `find . ... | wc -l` are never asserted; completion output is synthesised by the runner as `exit code: 0` (scenario-runner.ts L390-395), not real stdout | scenario-runner.ts L352-399 |
| webui-state/file_edit_activity.yaml | edit | synthetic | LOSES DETAIL | Asserts "File edits: path (+10 -3)". oldText/newText/description from the step are discarded by the runner (L407-412), so diff content is never tested or shown | runner L407-412; types/index.ts L225-233 |
| webui-state/mixed_event_scrolling.yaml | mixed | synthetic | LOSES DETAIL | Tool shown as `Tool usage: readFile`; args `{path: src/main.ts}` lost; the first thought is evicted by design | types/index.ts |
| webui-state/session_lifecycle.yaml | cancel | synthetic | PRESERVES (status only) | Only checks status; no error or cancel reason, no card in timeline (status swallowed, F4) | useActivityTimeline.ts L1140 |
| webui/click-to-open.yaml + session-viewer-m6 e2e | thought links | mock | PRESERVES for link spans | Uses `thinking` events via `recent_events` (3-item cap) | useActivityTimeline.ts L1140+ |
| activity-row-formatting.test.ts "tool_output without currentTool" (L1108) and "no tool rows exist" (L1217) | tool result with no matching start | synthetic | WRONG (accepted-lossy) | The tool result is silently discarded when no tool is "current". Parallel tools are not supported: `currentTool` is a single string, so a second concurrent tool misattributes or drops the first's output | types/index.ts L203-224 |
| activity-row-formatting.test.ts "multiple tools interleaved" (L360) | tools | synthetic | LOSES DETAIL | Sequential only; not actually interleaved | same |
| activity-row-formatting.test.ts "long text" (L459) | thought | synthetic | PRESERVES in state, LOSES in view | Comment says "truncation handled by UI"; TaskCard truncates (TaskCard.tsx L530) | TaskCard.tsx |
| activity-rows.test.ts "log/progress/status ignored" (L685-720) | log, progress, status | synthetic | WRONG (accepted-lossy) | Asserts those event types do not create rows | state/activity-rows.ts L216-227 |
| activity-rows.test.ts "unknown event type" (L830) | unknown | synthetic | WRONG (accepted-lossy) | Locks in silent drop of any event type, including wire `tool_use` | activity-rows.ts L228-230 |
| activity-row-formatting.test.ts L1030, L1048 "only create rows for thinking, tool, file" | all others | synthetic | WRONG (accepted-lossy) | Explicitly asserts that user_input, plan, turn_complete and error create no rows, contradicting PRD L1409-1425 which specifies formats for them | types/index.ts |
| sessions-live-activity.test.ts | SSE to rows | synthetic | LOSES DETAIL | Same 3-row model | useSessionLiveActivity.ts |
| useActivityTimeline.test.ts `test_started_tool_without_exit_code_stays_running` (L471) | tool start | synthetic | WRONG (accepted-lossy) | Locks in the permanent spinner and the separate start/result cards (F1) | useActivityTimeline.ts L409-425; ActivityTimeline.tsx L333 |
| `test_generic_tool_includes_arg_names` (L431) | non-shell tool | synthetic | WRONG (accepted-lossy) | Expects `Name (key1, key2)` with arg values missing | L468-472 |
| `test_tool_last_line_fallback` (L453) | streaming output | synthetic | LOSES DETAIL | `last_line` is stored as the whole output; earlier lines lost | L419 |
| `test_tool_output_captured`, `exit_code`, `pipeline_stages`, `output_metrics` (L442-520) | shell output | synthetic | PRESERVES (for the single event) | Preserved only if start and result arrive as one event; real wire splits them (F0, F1) | L409-425 |
| `test_file_edit_event_converts_to_edited_card` (L525), `test_file_edit_without_line_counts` (L540) | edit | synthetic | LOSES DETAIL | `diff_preview` is never asserted or passed; without counts the card shows +0 -0 (misleading) | L476-492 |
| `test_turn_complete_event_converts_to_completed_card` (L626) | turn | synthetic | LOSES DETAIL | Token counts survive in content but are not rendered (ActivityTimeline.tsx L416-419); a mid-turn `tool_use` stop renders as TASK COMPLETED | L533-546 |
| `test_status_event_returns_null` (L~690) | status | synthetic | WRONG (accepted-lossy) | No failed / cancelled / completed card | L1140 |
| `test_plan_event_returns_null` (L715), `test_diff_event_returns_null` (L723) | plan, diff | synthetic | WRONG (accepted-lossy) | Todos and plan never shown; diffs never shown; contradicts PRD "PLAN Card" (L~699) | L682-684 |
| useActivityTimeline.test.ts session-reset test (L2180-2290) | sub-agent | synthetic | LOSES DETAIL | Only asserts `eventCount: 1` and `latestActivity: 'Thinking: Session B nested work'`; the inner thought is cut to 60 chars and not retrievable in the UI | sub-agent-card-vm.ts L38-58 |
| sub-agent-card-vm.test.ts (all) | sub-agent | synthetic | LOSES DETAIL | "truncates long thought text" (L109), "shows last 3 meaningful events" (L151), "filters out non-meaningful events" (L167) encode the 60-char and 3-line truncation and the removal of sub-agent errors and results | sub-agent-card-vm.ts L38-78 |
| HarnessActivityCards.test.tsx (sub-agent) | sub-agent | synthetic | LOSES DETAIL | Tests chrome (dot, count) but never the drill-down; no test fails when `onDrillDown` is unwired | HarnessActivityCards.tsx L101; ActivityTimeline.tsx L483-510 |
| agent-question-m6-* unit + e2e | question | mock | PRESERVES prompt/kind/answer; LOSES DETAIL options | Option description / preview / recommended not rendered and not tested | AgentQuestionCard.tsx L238, L287, L339 |
| task-details-activity-timeline-integration.test.tsx L307 | REST hydration | mock | LOSES DETAIL | Passes with one `log` moment; does not test tool/thought moments or ordering vs. SSE replay | tasks/[id].tsx L1816-1848 |
| session-timeline-events.test.ts | hydration | synthetic | WRONG (accepted-lossy) | Encodes the filter that drops thought / edit / read / user / plan / error / sub_agent moments | session-timeline-events.ts L53-100 |
| PlanCard.test.tsx, EditedCard.test.tsx, RanCard.test.tsx | component | synthetic | PRESERVES at component level | No pipeline feeds PlanCard or diffPreview; the component test passes while the feature is dead | F3, F4 |
| visual-regression `test_visual_session_details_page` + session-details-page-*.png (3 OS) | whole details page | mock, completed, no events | WRONG (empty golden) | Asserts `Waiting for agent activity...` visible (spec L391) and snapshots that empty timeline. The golden contains zero activity cards | visual-regression.spec.ts L358-400 |
| visual-regression active/completed session card PNGs | task-list rows | mock | LOSES DETAIL | Pixel check of 3-row cards; no native comparison | visual-regression.spec.ts L290-355 |
| fixed-height-cards.spec.ts | rows | mock | LOSES DETAIL | Asserts exactly 3 rows and fixed height, i.e. the truncation is the spec; PRD says "text truncation with ellipsis" | spec L26-200 |
| electron-app/tests/* | Electron | n/a | N/A, no coverage | None touch the activity timeline | electron-app/tests |

## 4. (c) Uncovered states (no test exercises the real pipeline)

- Claude Code sub-agent sessions end to end: parent `Task` call, sub-agent inner tool calls and output, final report back to the parent.
- Tool call joined with its result: any `tool_use` + `tool_result` pair via `tool_execution_id`.
- Real wire event names (`thought`, `tool_use`, `tool_result`, `error`) in any WebUI test.
- Long tool output tail or "N more lines" semantics, and output over some MB.
- Error cards (agent error, tool error, API error, rate limit wait/switch): zero coverage; no card exists.
- Compaction ("/compact", context summary) and `/clear`: the `tests/scenarios/agent-compaction/*.yaml` scenarios are never loaded; only breadcrumb and resolution VMs mention the word.
- Plan mode and todos (TodoWrite, ACP plan): only the PlanCard component is tested.
- Edits with diffs (Edit/MultiEdit/Write old/new), deletions (DeletedCard has no producer), renames, binary files.
- Permission prompts as timeline events: only the sudo/domain card components and the `agent_question` path.
- Context or cost indicators within the timeline: the CONTEXT indicator VM is tested standalone, not in the timeline; per-turn cost is untested.
- Idle or waiting state: only the empty "Waiting for agent activity" golden.
- Reload or late-join: REST hydration then SSE replay ordering and dedup (F6).
- Multi-agent comparison (Codex, Gemini, OpenCode, agy): no agent-specific test exists; there are no agent-specific fixtures at all in the WebUI tests (only comments naming Claude Code and Codex).
- Image, audio and attachment outputs; MCP tools; web search or fetch results; `reasoning` field of thoughts.

## 5. Task 4: comparison against the native terminal stream

Confirmed: none.
- I found no WebUI, Electron, e2e or YAML test that compares the activity timeline to a native TUI capture, a recorded PTY or AHR stream, or a checklist of what the native screen shows.
- A grep for native / ground-truth / parity in `webui/app/src`, `webui/e2e-tests/tests`, `webui/shared/src`, `electron-app/tests` and `tests/scenarios/webui*` found only unrelated hits: feedback-postmessage, `plan.tsx`, click-to-open spec text, `recording-seek-vm`.
- Every assertion compares viewmodel output to hand-written expectations, to the VM's own previous output (PNG goldens), or to the same synthetic vocabulary the runner emitted (`thinking`, `tool_execution`).
- The PRD ships a raw native Terminal tab (L~655) as the escape hatch, which implicitly concedes the Activity view is not a superset. No spec section requires parity, and the PRD activity section (L640-720, L1359-1430) has no "must show everything the native TUI shows" requirement.
- The same PRD describes formats the code does not implement: Turn Complete row with tokens (L1420-1425), Plan Update row (L1411-1414), user-input row.

## 6. (d) Top 10 operator-visible fidelity problems, ranked

1. Claude sub-agents appear as a single 3-line summary card, with no drill-down.
   - F5; HarnessActivityCards.tsx L101; ActivityTimeline.tsx L483-510; sub-agent-card-vm.ts L38-78.
   - Thoughts are cut to 60 chars, tool calls reduce to "Using: X", results and errors are filtered out, `onDrillDown` is never wired.
   - The card sits at its first-event position, and everything is lost on reload.
   - Tests lock this in (sub-agent-card-vm.test.ts L109, L151, L167).
2. Real-wire event names (`thought`, `tool_use`, `tool_result`, `error`) are not handled by the timeline.
   - F0.
   - Possibly the entire thought and tool stream is invisible live.
   - The cause of the mismatch is that all tests use the WebUI vocabulary. Verify first, because it changes the ranking of everything else.
3. Tool call and tool result are separate cards, and tool results lose their call.
   - F1; useActivityTimeline.ts L131-134, L409-425.
   - No correlation id is used, spinners never finish for non-shell tools, and a result never shows which command or args it answers.
4. Tool arguments are dropped for non-Bash tools.
   - F2; L432-472.
   - Grep patterns, Glob, WebFetch URL, Task prompt, MCP args and Edit contents are invisible, so the operator sees "Grep (pattern, path)".
   - This is the opposite of "more detail".
5. Questions: option descriptions, previews and recommended flags are not rendered; multi-question and header information is [UNVERIFIED].
   - F8; AgentQuestionCard.tsx L238/L287/L339.
   - Permission prompts have no timeline card.
6. Edits show only `+N -M` and a path.
   - F3.
   - `diff_preview` and `SessionDiffEvent` (old/new text) are dropped, and `EditedCard`'s diff UI is dead code.
   - Native shows the diff inline.
7. Plan and todo updates (TodoWrite, plan mode) are never shown.
   - F4; test_plan_event_returns_null.
   - PlanCard exists but is unreachable.
8. Errors, status changes (failed, cancelled, completed), rate-limit waits and account switches are swallowed or not rendered.
   - F4; useActivityTimeline.ts L1140.
   - A failed session shows no reason in the timeline.
9. Reload and completed-session view is a compact projection.
   - F6.
   - Only 3 `recent_events` plus label-only moments; thoughts, edits, user input, errors and sub-agents are missing. "Tool started: X" lines carry no content, and likely duplicate and misorder against SSE replay.
10. Streaming tool output and turn metrics.
    - Streaming `last_line` overwrites rather than accumulating.
    - Token counts of turn_complete are computed but not rendered.
    - A mid-turn `tool_use` stop renders as a green TASK COMPLETED card.
    - The task-list row prints whole tool output on one CSS-truncated line.
    - The `reasoning` field is dropped.

Also noteworthy:
- The golden PNG for the session details page is an empty-activity page, so "golden unchanged" proves nothing about fidelity.
- The 3-row cap and "Waiting for agent activity..." are asserted as intended behaviour in about 150 unit and e2e cases.
- Nothing ties tests to the native agents.

## 7. Suggested first actions (not performed)

1. Capture one real Claude session SSE stream (with a `Task` sub-agent, a long Bash output and an AskUserQuestion) and add it as a replay fixture for `useActivityTimeline`. Assert that each native-visible item (every tool call with args, result, diff, sub-agent inner events, question options with descriptions) has a card or a field.
2. Resolve F0, then join tool_use and tool_result by `tool_execution_id`.
3. Replace the plan / diff / status / error null-assertions with positive tests, and delete or invert the accepted-lossy tests listed in section 3.
4. Add a native-screen checklist test per agent (Claude, Codex, Gemini, OpenCode, agy) built from the existing recorder fixtures.
5. Make the session-details golden render a non-empty timeline.

Uncertainties:
- I did not read `A/test/__tests__/e2e-scenario-tests.test.ts`, `m05..m19-verification.test.ts` or the stories fixtures in detail; they may add partial coverage.
- I did not run anything. F0 and the F6 ordering and duplication behaviour are inferred from code only.
- I did not audit the Rust TUI goldens or the `tests/scenarios` YAML files outside `webui*`.

---

# Part 3. Scenario and fixture coverage

# Audit: scenario files and native-TUI terminal-stream fixtures (activity-fidelity)

Repo: /home/zahary/ah/activity-fidelity/agent-harbor (read-only survey; nothing was built or run).
Paths below are relative to that repo unless absolute. "UNCERTAIN" marks things I inferred but did not verify by running.

Legend for matrix cells:
- (a) = mock-LLM scenario YAML only. It can drive the agent, but no committed terminal capture exists.
- (b) = real-agent native-TUI terminal capture (.ahr with RecData bytes) committed in the repo.
- (c) = structured events only (session-file JSONL, contract events, screen text). No terminal stream.
- `[live]` = a test drives the REAL agent binary in a PTY under the recorder, and produces an .ahr at run time. Nothing is committed.
- `[screen]` = a hand-constructed or text-only terminal screen golden (not an .ahr).

---------------------------------------------------------------------------
## 0. Key finding

There are exactly TWO committed real-agent terminal-stream fixtures in the whole repo:
`crates/ah-tui/tests/fixtures/dual_ui/claude.ahr` (2148 B) and `codex.ahr` (3278 B).

- Both record ONE tiny turn: the prompt "Run echo command to print hello and redirect to terminal-output.txt" (scenario `tests/scenarios/e2e/tool_execution_terminal.yaml`).
- Geometry is 100x30.
- Each is paired with a hand-authored session-file sample: `claude.session.jsonl` and `codex.rollout.jsonl` (sibling files).
- `/test.ahr` at the repo root is an 85-byte stub. Ignore it.
- There are no .cast, .pty or typescript recordings anywhere. `find` found only those three .ahr files.
- Other terminal-like fixtures are plain-text screens, listed in section 2.

Caveat: the Activity (`RecAgentEvent`) side of those two .ahr files is NOT what the real agent wrote.
- `dual_ui_fixture_gen.rs` `enrich_*_with_fusion` (line ~523) splices events into the .ahr.
- Those events come from the committed, hand-authored `*.session.jsonl` / `*.rollout.jsonl`, run through the real session watcher and the real recorder `EventFusionBuffer`.
- Evidence: claude.session.jsonl has `"sessionId":"claude-echo-dualui"`, `"version":"2.0.15"` and cwd `/tmp/workspace`. The recorded native screen shows "Opus 4.8 (1M context)" and a different tmp cwd.
- Consequence: only the native (RecData) side is a genuine capture. The Activity side is a faithful lowering of a synthetic session file.
- Existing mid-moment golden `crates/ah-tui/tests/__goldens__/dual_ui_parity_claude/moment2_mid.{native,activity}.golden` already shows the two views diverging:
  - Native: `Bash(echo ...)`, `Running...`, spinner `Schlepping... (1s, down 14 tokens)`, the "bypass permissions on" status line, effort indicator.
  - Activity: THOUGHT card and RUNNING Bash card, and nothing for spinner, tokens, permission mode or effort.
  - This is the exact comparison the new effort wants, at tiny scale.

---------------------------------------------------------------------------
## 1. Coverage matrix

Columns: Claude Code (CC), Codex (CX), Gemini (GM), OpenCode (OC), agy/Antigravity (AGY), Goose (GS), Grok (GK), others (Qwen, Copilot, Cursor, Amp).

Scenario dirs (all under `tests/scenarios/` unless noted):
- Generic = agent-agnostic YAML in `basic/`, `e2e/`, `event-types/`, `errors/`, `permissions/`, `terminal/`, `perf/`, `mock-agent/`, `session/`, `multimodal/`. Run through ACP / mock-agent. Some are also pointed at real agents via `matrix_*.rs`.
- Per-agent session_format = `tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/<agent>_all_events.yaml`. Used by `session_file_ahr_agreement.rs` and `session_completeness_e2e.rs`. These drive the real agent against the mock LLM and compare the native session file with the AHR event stream. They are structured-only (c). No terminal capture is made.

| State | CC | CX | GM | OC | AGY | GS | GK | others |
|---|---|---|---|---|---|---|---|---|
| thinking | (b) claude.ahr is a single short turn with a THOUGHT in the structured side only (the mock reply has text, not extended thinking). (a) `basic/thinking_*.yaml`, `e2e/thinking.yaml`, `event-types/llm-response-thinking.yaml`. (c) `session_format/claude_code_all_events.yaml` | (a) same generic YAML. (b) codex.ahr (reasoning content UNCERTAIN, see codex.rollout.jsonl). (c) `codex_all_events.yaml` | (a) generic only. No thinking capture per EVENT-COVERAGE row 5 (N/A) | N/A per EVENT-COVERAGE row 5 | gap | N/A | N/A | N/A |
| tool call + output | (b) `dual_ui/claude.ahr` (Bash echo). (a) `e2e/tool_execution_terminal.yaml`, `basic/multi_tool_*.yaml`. [live] `matrix_native_tui.rs` | (b) `dual_ui/codex.ahr` (echo). (a) same. [live] same | (a) generic. [live] `matrix_native_tui` smoke (`native_tui_agents()` includes it) | (a); [live] `opencode_native_tui.rs` (`basic/multi_tool_sequential.yaml`). `dual_ui_fixture_gen.rs` has `gen_opencode_dual_ui_fixture` but NO opencode.ahr is committed | (a); [live] smoke `matrix_native_tui_simple_text_agy` (`basic/simple_text_short.yaml`) | (a); [live] smoke | (a); [live] smoke; `crates/ah-agents/tests/fixtures/grok/tui_lines.txt` is [screen] text lines | [live] smoke for Qwen, Copilot. Amp: [live] `e2e_native_tui_amp_approval_real_agent`. Cursor: `native_tui_cursor_consent.yaml` |
| long tool output | (a) `terminal/terminal_truncation.yaml`, `perf/large_response.yaml`, `stuck-commands/output_flood.yaml`. No terminal capture | same (a) | (a) | (a) | gap | (a) | (a) | gap. No (b) fixture for long output anywhere |
| edits / diffs | (a) `e2e/file_edits*.yaml`, `basic/tool_content_diff.yaml`, `side_effects/diff_verification.yaml`. (c) `claude_code_all_events.yaml` (editFile, writeFile). Activity-side goldens exist but are not agent-specific: `ah-tui/tests/__goldens__/{file_edit,large_file_edit,multiple_file_edits}` and `agent_activity/diff.rs` | (a) same. Codex edits go via shell/apply_patch. (c) `codex_all_events.yaml`, `codex_simple_file_write.yaml` | (a),(c) `gemini_all_events.yaml` | (a),(c) `opencode_all_events.yaml` | gap | (c) `goose_all_events.yaml` | (c) `grok_all_events.yaml` | (c) `qwen_all_events`, `qwen_tui_all_events`, `copilot_all_events`, `cursor_cli_all_events`, `amp_all_events` |
| sub-agents (Task / agent tool) | (c) `claude_code_all_events.yaml` step 9: `task` mapped to `Task` (`tool_profiles.rs:2147`). Task dispatch is also exercised by the claude-fork tests (`tests/e2e-tests/claude-code-fork/...`). Import fixture: `crates/ah-cli/tests/fixtures/claude-code/subagent-result-of-a-parent-call.jsonl`. No terminal capture | (c) `codex_all_events.yaml` (`spawn_agent`, `wait_agent`, `interrupt_agent`, `send_message`). Also `inter-agent-communication.jsonl` in `crates/ah-agents/tests/fixtures/codex/` | N/A (no sub-agent dispatch per EVENT-COVERAGE row 17) | N/A | gap; the import test mentions AGY sub-agent transcripts, synthetic | N/A | proxy knows `spawn_subagent` (`tool_profiles.rs:2419`), but no scenario uses it | N/A. **No (b) anywhere** |
| questions (AskUserQuestion / request_user_input) | (a)+[live] `e2e/native_tui_ask_user_question.yaml`, `e2e/claude_question_round_trip.yaml`, `agent_question_*.yaml`. [screen] `ah-scenario-format/tests/golden-screens/claude_single_choice.screen`, `claude_multi_choice.screen` (CONSTRUCTED, not captured) | (a)+[live] `e2e/native_tui_request_user_input.yaml` (enterPlanMode needed), `agent_question_request_user_input.yaml`. [screen] `golden-screens/codex_*.screen` (about 14 files, incl. negatives) | (a)+[live] reuses `native_tui_ask_user_question.yaml`. [screen] `gemini_multi_choice.screen` | partial: `e2e/native_tui_opencode_consent.yaml` (consent, not a question) | gap | (a)+[live] `native_tui_goose_consent.yaml`, `agent_question_goose_elicitation.yaml` | (a)+[live] `grok_question_round_trip.yaml` (the test notes a known keystroke-injection flake, see `matrix_native_tui.rs` ~1186) | Qwen `qwen_question_round_trip.yaml`; Copilot `native_tui_copilot_consent.yaml`; Cursor `native_tui_cursor_consent.yaml`, `cursor_consent_round_trip.yaml`. Manager decision JSON (c): `fixtures/native_tui_manager_golden/{claude,codex,gemini,grok,qwen}.json` |
| permission prompts | (a) `permissions/*.yaml`, `e2e/permissions.yaml` (ACP-level, not native). [live] `tests/scenarios/e2e/safety-prompts/*` (68 YAMLs, `claude_safety_*`): real Claude bypass-mode safety prompt. [screen] `golden-screens/claude_safety_*.screen` (constructed) | (a) generic; [live] sandbox/approval via smoke only | [live] consent surface in the Gemini question test | [live] `native_tui_opencode_consent.yaml` | gap | [live] `native_tui_goose_consent.yaml` | gap | Copilot, Cursor consent YAMLs; Amp approval test |
| errors | (a) `errors/*.yaml` (5), `e2e/tool_failure.yaml`, `retry_after_long_wait/scenario.yaml` (retry-after, Codex-targeted per the spec's `inStream`/`code` notes); `llmResponse.error` supported | (a) same; `inStream` response.failed path is Codex-shaped | (a) generic | (a) | gap | (a) | (a) | `session/stop_reason_*.yaml` (refusal, max_tokens) |
| compaction | (a)+[live] `tests/scenarios/agent-compaction/claude.yaml`; driver `acp-client-runs-scenario/tests/agent_compaction.rs` (real `claude`) | (a)+[live] `agent-compaction/codex.yaml`, `codex_remote.yaml` (TUI and app-server) | (a)+[live] `agent-compaction/gemini.yaml` | gap | gap | gap | gap | gap. The tests use observer hooks and paired records. UNCERTAIN whether the PTY is recorded to an .ahr |
| plan mode | (a) `e2e/native_tui_ask_user_question.yaml` has `enterPlanMode` (Codex-only by `agents:` filter); `exitPlanMode` has a proxy tool map (`tool_profiles.rs:2222`) but no scenario uses it | (a)+[live] `native_tui_request_user_input.yaml` `enterPlanMode: agents: [codex]` | gap | gap | gap | gap | gap | gap. ACP-plan (`agentPlan`): `basic/plan_*.yaml`, `e2e/plans.yaml`, `plans.rs`; Activity goldens `ah-tui/tests/__goldens__/{initial_plan,plan_update,completed_plan,plan_with_*,plan_interleaved}` (c) |
| todos | gap: no scenario uses `todoWrite`, although the format and proxy support it (`Scenario-Format.md` ~line 790, `tool_profiles.rs:2194` TodoWrite) | gap | gap | `session/opencode_resume.yaml` mentions todos (UNCERTAIN how) | gap | gap | gap | gap |
| cost / context indicators | (a) `usage:` directive (Scenario-Format.md ~line 450): `agent-compaction/claude.yaml`, `cache_warmth/claude_cache_turn.yaml`. (b) native claude.ahr shows "Schlepping... (1s, down 14 tokens)" and the status line; the Activity side shows only a footer `Context: 0%` | (a) `agent-compaction/codex.yaml` usage. (b) codex.ahr (status line content UNCERTAIN) | (a) `agent-compaction/gemini.yaml` | gap | gap | gap | gap | gap. Account-limits screens: `crates/ah-account-limits/tests/fixtures/agent_screens/{claude,codex,gemini}/*.txt` are text-only (/usage, /status). Not session cost |
| idle | (b) the first moment of claude.ahr (banner and empty composer) | (b) codex.ahr | [live] smoke only | [live] | [live] | [live] | [live] | gap |
| resumed session | (a) `session/claude_code_resume.yaml`; tests `agent_resume_integration`, `resume_from_ahr_matrix`, `session_resume_from_ahr`, `cross_client_resume`. No resumed-session terminal capture | (a) `session/codex_resume.yaml` | (a) `session/gemini_resume.yaml` | (a) `session/opencode_resume.yaml` | gap | (a) `session/goose_resume.yaml` | (a) `session/grok_resume.yaml` | Qwen `session/qwen_resume.yaml` |

Matrix summary:
- (b) cells exist ONLY for CC and CX, ONLY for: tool call and output, idle, and partial thinking/cost.
- Every other state or agent is (a) or (c), or a [live] driver that does not commit its capture.
- Sub-agents, long output, plan mode, todos, compaction, permission prompts and questions have no committed terminal capture for any agent.

---------------------------------------------------------------------------
## 2. Terminal-stream fixtures and whether the harness can already render them

### 2.1 `.ahr` fixtures (claude.ahr, codex.ahr): YES, vt100-renderable at chosen moments, today

The existing infrastructure is `DualScenarioRunner` in `crates/ah-tui/tests/scenario_runner.rs`:
- Struct at line 960. `from_fixture` is at 981 (width, height, agent display name).
- `advance_to_event_index` is at 1069 (private). It replays `RecData` into the native vt100 `TerminalState` through `SwitchableSession::feed_pty_bytes` (`crates/ah-tui/src/switchable.rs:1062`).
- The same function folds each `RecAgentEvent` into the Activity model via `ah_core::session_event_from_contract` and `feed_session_event` (`switchable.rs:1051`).
- `snapshot(step, up_to_event_index)` is at 1091. `snapshot_final` is at 1097. `capture` (private) is at 1106.
- Both views are rendered from the SAME `SwitchableSession` with no advance in between, so they are the same moment. Rendering goes through ratatui `TestBackend` and `buffer_to_framed_ascii` (line 721).
- The moment is an EVENT INDEX into the interleaved record list (file order), not a time. Use `total_events()` and `events` to pick the index. `ts_ns` exists on each record (`crates/ah-recorder/src/ahr_events.rs:15`), so a time-based selector is easy to add.

Gotchas for the new test:
1. `capture()` is private and ALWAYS compares or writes golden files through `GoldenManager::compare_dual_golden` (`UPDATE_GOLDENS` env). A checklist test that needs only the strings would want a small new public method that returns `DualSnapshot` without touching goldens. Alternatively it can reuse `SwitchableSession` directly. This is a trivial change, not yet done.
2. `Resize` records are ignored in replay. The runner's width and height are fixed by the caller (100x30 for these fixtures). A recording with resizes would mis-render.
3. `DualSnapshot.native` is the SessionViewer render, framed with `║` borders plus the AH status bar. It is not the raw agent screen. For the raw agent screen use 2.2.
4. The test driver is `crates/ah-tui/tests/scenarios/dual_ui_parity.rs`. `e2e_dual_ui_parity_scenario_captures_match_moment` is at line 204 and `test_dual_ui_golden_capture_emits_both_snapshots` at 136. Moments are `total/3`, `2*total/3`, final. Goldens: `crates/ah-tui/tests/__goldens__/dual_ui_parity_{claude,codex}/moment{1_start,2_mid,3_end}.{native,activity}.golden` and `dual_ui_capture/after_session.*`.
5. The fixtures are tiny. Each has few records (about a dozen or fewer, UNCERTAIN, not decoded). Only about 3 distinct moments exist.

### 2.2 Raw vt100 screen from bytes (no AH chrome)
- `ah_agents::native_tui_question::screen_from_bytes(bytes, ScreenSize) -> vt100::Parser` at `crates/ah-agents/src/native_tui_question.rs:110`. `ScreenSize` is at line 61 and defaults to 80x24 (`SCREEN_COLS`/`SCREEN_ROWS`, lines 49-51).
- `ahr_final_screen()` at `tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs:567`. `ahr_terminal_bytes()` is at 544. Both read an .ahr with `ah_recorder::AhrReader`, honor `Resize`, and return the final `screen().contents()` as plain text.
- The same logic appears three times, not shared: `NativeTuiHarness::recorder_screen_text` (`tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs:6427`, plus `terminal_screen_text` at 6415), `ahr_final_screen` in the matrix test, and `summarize_ahr` in `dual_ui_fixture_gen.rs`. A prefix-limited variant is a few lines. None exposes "screen at record N".
- `vt100::Parser` created with scrollback 0, so content that has scrolled off the top is not retrievable. This matters for long-output checks. `TerminalState::new_with_scrollback(h, w, 100_000)` in the dual runner does keep scrollback.

### 2.3 Other terminal-ish fixtures (text screens, not streams)
- `crates/ah-scenario-format/tests/golden-screens/*.screen` (28 files, see README there). These are CONSTRUCTED from each agent's documented or source-verified format, not real captures. Consumed by `ah-scenario-format/tests/agent_question_tui.rs`.
- `crates/ah-account-limits/tests/fixtures/agent_screens/{claude,codex,gemini}/*.txt`: ANSI-stripped /usage and /status text. Not usable for the Activity comparison.
- `crates/ah-agents/tests/fixtures/grok/tui_lines.txt`: real Grok Build TUI lines, ANSI-stripped (captured 2026-06-29), for the output matcher.
- `CODEX_FRAME` const in `native_tui_question.rs:292` (inline unit-test bytes).
- Output matchers (terminal text to events) per agent: `crates/ah-agents/src/output_matchers/{claude_code,codex,goose,grok,opencode,agy}.rs`. The parity harness is `native_tui_parity.rs` (session-watcher events vs output-matcher events, by event category; tool-name equivalence at line 446).
- Live-recorded `.ahr` files are produced at run time by `NativeTuiHarness` (`ahr_output_file`, `recorder_size`, `capture_terminal_output`) but are deleted with the TempDir. They are kept only on failure (`persist_native_tui_failure_artifacts` in `matrix_native_tui.rs:592`, under `target/test-logs/matrix_native_tui`).

---------------------------------------------------------------------------
## 3. How real-agent recordings are authored and regenerated

Generator: `tests/e2e-tests/acp-client-runs-scenario/tests/dual_ui_fixture_gen.rs` (`#[ignore]`d, manual; run with `cargo nextest run -p acp-client-runs-scenario --run-ignored all -E 'test(dual_ui_fixture)'`).
- Stage 1: `generate_fixture` (line 118), via `gen_{codex,claude,opencode}_dual_ui_fixture`.
  - `NativeTuiHarnessBuilder::new(scenario)` with `.agent_type(..)`, `.native_tui_auto_answer(true)` (forces the REAL native codex TUI and the recorder), `.recorder_size(100,30)`, `.ahr_output_file(tmp)`, `.capture_terminal_output(true)`.
  - It then calls `harness.send_prompt("Run echo command ...")`. The scenario is hard-wired to `e2e/tool_execution_terminal.yaml`. The prompt is a hard-coded literal.
  - It requires `Data` records > 0 and copies the .ahr into the fixtures dir.
- Stage 2: `enrich_{codex,claude}_dual_ui_fixture_with_fusion` (`enrich_fixture_with_fusion` at line 523, `fusion_records_via_recorder` at 398). It replays the committed sample session-file through the real watcher and `RecordingSession::feed_session_event` / `EventFusionBuffer`, with a synthetic shim snapshot per `tool_use_id`, and interleaves the records evenly (`interleave_evenly`) into the .ahr. Its comment says stage 1 now fuses automatically since FM1 (`crates/ah-cli/tests/fm1_recorder_fusion_e2e.rs`), but the committed fixtures were produced by this offline path. UNCERTAIN: no evidence a fresh real stage-1 run was committed.

General harness for new real-agent runs: `NativeTuiHarness` (`tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs`, 13k lines). Flow: scenario to `llm-api-proxy` (mock LLM) to real agent in a PTY under `ah agent record` to session watcher / .ahr.
- Questions, consent and plan entry are scripted in the scenario (`agentQuestion`, `enterPlanMode`) and the proxy translates them into each agent's genuine tool call.
- Keystrokes for answers are injected by the recorder question pipe.

### Cost and feasibility of new captures, without a real LLM (mock llm-api-proxy only)

Requirements and constraints common to all:
- The REAL agent binary must be on PATH. The Nix dev shell provides them. Missing binary is a FAILURE for strict tests, or a tracked skip via `ci_skip_tracker` for the legacy ones.
- `ah` and `llm-api-proxy` binaries are required (UNCERTAIN: built by the workspace, `workspace_binaries.rs`).
- Native-TUI runs share host terminal and user-level state, so they are serialized (`NATIVE_TUI_SMOKE_MAX_CONCURRENCY = 1`). Per-agent budget about 100 s. Fixture gen timeout is 120 s.
- Output is NOT deterministic. The spinner verb ("Schlepping..."), timings, the model banner, tmp-dir names and token counters vary per run. A frozen .ahr is stable only once committed, so a generator must write the file once and tests must use only the frozen copy. This is what the dual-UI design already does.
- A real agent version change alters the screen. Capture the agent version in the fixture metadata (the .ahr SESSION_INFO may carry it, UNCERTAIN).

Per state, for Claude Code and Codex:

| State | Feasibility | Notes |
|---|---|---|
| Long tool output | EASY. Add a scenario `runCmd` that prints N lines (cf. `terminal/terminal_truncation.yaml`, `stuck-commands/output_flood.yaml`). Reuse `generate_fixture` with a new prompt and scenario parameters | Needs terminal scrollback capture (see 2.2). Claude and Codex truncate or collapse output in the TUI, which is the interesting fidelity case |
| Edits / diffs | EASY. `editFile`/`writeFile` map to Claude Edit/Write and to Codex shell or apply_patch | Codex is shell-only for edits per EVENT-COVERAGE note 2 |
| Questions | EXISTS as a live driver. `native_tui_ask_user_question.yaml` (Claude), `native_tui_request_user_input.yaml` (Codex, enterPlanMode required). Needs only a generator that keeps the .ahr (the tests currently drop it). Easiest high-value addition | The question screen is mid-turn. The .ahr would hold the pre-answer and post-answer prefixes. Codex needs Plan mode |
| Permission prompts | MEDIUM for Claude. Safety-prompt scenarios exist (68 YAMLs), but they require the fail-closed sandbox harness (`sbx-helper`, root-less, rm stubs) in `claude_safety_prompts_layered.rs`. Plain tool-permission prompts need the agent launched WITHOUT bypass flags, and the harness currently defaults to bypass (claude.ahr shows "bypass permissions on"). Codex: needs approval policy set, UNCERTAIN how the harness configures it | Check the harness launch flags before relying on this |
| Sub-agents | MEDIUM. The scenario `task` to Claude `Task` and `spawn_agent` to Codex are supported by the proxy, but the sub-agent makes its OWN LLM requests, so the scenario needs a second role (see `claude_code_all_events.yaml` step 9 and `codex_all_events.yaml` for role routing). Native-TUI rendering of sub-agent progress is the point, but there is no existing native-TUI test of it (only headless session-file agreement) | Highest information-loss risk, least infrastructure |
| Compaction | MEDIUM. `agent-compaction/{claude,codex}.yaml` already script it and `agent_compaction.rs` triggers it by typing into the PTY. Add .ahr retention to that harness (`src/agent_compaction_harness.rs`, UNCERTAIN whether it uses the recorder) | `CLAUDE_CODE_AUTO_COMPACT_WINDOW` trick used for Claude |
| Thinking | EASY for Claude (Anthropic thinking blocks via `llmResponse.think`; see `matrix_thinking.rs`). Codex: reasoning blocks via the Responses API (UNCERTAIN) | |
| Todos | EASY in scenario terms (`todoWrite` exists in format and proxy for Claude), but no test has used it, so expect proxy bugs | |
| Cost / context | EASY via `usage:` directive (`inputTokens`, cache fields). Real agents compute their own displays from it | |
| Resumed session | MEDIUM. Resume flows exist as ACP tests. A native-TUI resume capture would need a second launch with `--resume`. UNCERTAIN | |

Offline alternative (no real agent, as the current enrich step does): hand-author a native session JSONL and run it through the watcher and fusion. It gives only the Activity side, with no genuine native bytes. It cannot validate fidelity versus the real native screen, so it is useful as a unit input, not as the oracle.

---------------------------------------------------------------------------
## 4. Existing assertions that check information preservation (not "matches last output")

Strongest, most relevant:
- `crates/ah-tui/tests/scenarios/dual_ui_parity.rs`:
  - `assert_activity_is_populated` (line 71): the Activity render contains the recorded session text ("echo command") and at least one structured card.
  - `assert_activity_final_is_rich` (line 93): the final Activity shows a completed "RAN Bash" card AND the assistant message.
  - `assert_native_is_real_recording` (line 111): no synthetic markers, real agent chrome present.
  - Native-view advance across moments; native != activity.
  - These check a small whitelist of tokens. There is no systematic checklist of native-screen facts (model, cwd, permission mode, spinner or tokens, effort).
- `tests/e2e-tests/acp-client-runs-scenario/tests/session_file_ahr_agreement.rs`: native session file tool calls (name, call-id, order) must exactly match AHR events. User and assistant messages must be present. Codex is compared as a concurrency-aware multiset. (Tool identity only, not stdout chunks. EVENT-COVERAGE note 3 says streaming and truncation are NOT separately asserted.)
- `tests/e2e-tests/acp-client-runs-scenario/tests/session_completeness_e2e.rs`: every non-Unknown native session entry must map to an `ObservedEventKind`. It logs total, mapped and unmapped counts.
- `crates/ah-cli/tests/session_import_fidelity.rs`: import of Claude, Codex and AGY sessions with sub-agents. Every frame keeps its native timestamp, unknown records are carried raw and verbatim, a URL appearing only in a tool result is kept, sub-agent is its own session with the parent link, and every frame is visited without skipping. Also `*_keeps_every_record` for other formats.
- `tests/e2e-tests/acp-client-runs-scenario/tests/native_tui_parity.rs`: session-watcher events vs terminal output-matcher events (category equivalence, tool-name equivalence). The only existing "terminal vs structured" comparison, but event-category level and backed by output matchers rather than a screen checklist.
- `tests/e2e-tests/acp-client-runs-scenario/tests/agent_compaction.rs`: ANSWER-1 marker must be gone from compacted context, summary present (a content-preservation check against the model request, not the UI).
- `crates/ah-recorder` / `crates/ah-cli/tests/fm1_recorder_fusion_e2e.rs`: fused tool_use, tool_result and thought events exist in the AHR for a recording.
- Question suites: `native_tui_question_pipe.rs`, `matrix_native_tui.rs` question tests (prompt text and options must be recognized on the real screen), `fixtures/native_tui_manager_golden/*.json`.

Weaker or absent:
- Activity golden suites (`ah-tui/tests/__goldens__/*`, `agent_activity/*.rs`, `ah-tui/tests/agent_activity/agent_activity/*.snap`) are plain "matches last output" snapshots of synthetic structured events.
- No existing assertion compares native-screen facts (model name, cwd, mode, spinner status, token counts, queued messages, sub-agent rows, permission prompt text) against the Activity view.

---------------------------------------------------------------------------
## 5. Docs consulted (skimmed)

- `specs/Scenario-Format.md`: `usage` directive, `task`, `todoWrite`, `enterPlanMode`, `agentQuestion`, `llmResponse.error` (`inStream`). No section on native-TUI terminal assertions.
- `specs/ah-agent-record.md` section 6.0.2 (line 337): dual UI, both views stay hydrated, catch-up from `RecAgentEvent`.
- `specs/AHR-Event-Fusion.md`: fusion buffer. Not read in detail.
- `docs/contributors/Designing-Automated-Tests.md`: only the Scenario Format section header (line 40) was seen.
- `tests/e2e-tests/acp-client-runs-scenario/scenarios/session_format/EVENT-COVERAGE.md`: per-agent applicability matrix (used for the N/A cells above).
- Milestone context: `milestones/Session-Viewer-UI-Extensions.milestones.org` (M7) and `Session-Viewer-UI-Extensions-Followups.milestones.org` (FM1-FM5).
- Not examined: `tests/e2e-tests/native-tui-mode/*` (shim and SSE pipeline, no screen), `agent-activity-integration/*` (command-trace and Activity screenshots with synthetic test programs, no real agents).
