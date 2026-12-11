---
title: Agent Prompt Parity — Coverage Matrix
status: Draft
last_updated: 2026-12-03
---

<!-- cspell:words Zcode Minimax minimax zcode Antigravity opencode qwen mcode agy -->

# Agent Prompt Parity — Coverage Matrix

## Summary

The operator's requirement (2026-12-03), verbatim: "The browser should be able to recreate any
prompt or dialog displayed by the terminal agent and we should be able to reliably submit the
choice made in the browser. THis needs to be true for all third-party agent harnesses"

It is [AQA-AREQ4](Agent-Question-Automation.md#aqa-areq4). This page measures how far the tree
is from it: one row per supported agent, one column per kind of prompt, and for each cell five
questions answered from the code and the fixtures. The REST shape that carries every kind is
[REST-Service/API.md § The held prompt](REST-Service/API.md#the-held-prompt); the card that
draws it is `AgentQuestionCard` (webui/shared/src/components/task-details/cards/); the stories
are `Task Details/Cards/Agent Prompts`.

Measured on `origin/agents` at `ff6ab8b3fb` (2026-12-03). Unlanded work is named where it
changes a cell and is not counted.

## The agents

The supported agents are the `AgentSoftware` variants with a direct launcher
(`AgentSoftware::has_direct_launcher`, crates/ah-domain-types/src/agent.rs): Codex, Claude,
Copilot, Gemini, Goose, Grok, Muse, Zcode, MinimaxCode, Amp, CursorCli, Cursor (the GUI),
Opencode, Qwen, AntiGravity (the `agy` CLI) and Antigravity (the GUI). That is sixteen, not the
ten [AQA § Gap 2](Agent-Question-Automation.md#gap-2--the-capability-model-is-aligned-to-the-wrong-agent-set)
lists: Muse, Zcode, MinimaxCode, AntiGravity and the two GUI launchers joined since.

## The questions asked of each cell

| Code | Question                                                                | ✓ means                                                                                                                                     |
| ---- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| R    | Is the prompt recognized?                                               | A recognizer reads it off the agent's screen (or a structured channel carries it), tested against a capture.                                |
| S    | Is it carried to the server as a structured event with all its options? | The `agent_question` has the prompt and every option in the agent's order and wording, with descriptions, previews and the guarded command. |
| W    | Is it drawn faithfully in the WebUI?                                    | The card shows what S carries, and offers every option.                                                                                     |
| D    | Is the browser's answer delivered?                                      | The person's choice reaches the agent (keystrokes through the recorder, ACP or a hook), and a real-agent test saw the agent take it.        |
| C    | Is delivery confirmed?                                                  | The answer route says taken, or refused with a reason ([AQA-AREQ2](Agent-Question-Automation.md#aqa-areq2)).                                |

✓ built; ◐ partly built (the evidence says what is missing); ✗ nothing; — the agent has no such
prompt (not counted).

## Matrix

| Agent (`AgentSoftware`) | Question (single / multi / free text / preview)  | Permission / tool approval (once / always / deny) | Safety prompt                   | Plan approval         | Login and other dialogs    |      ✓ |      ◐ |       ✗ |
| ----------------------- | ------------------------------------------------ | ------------------------------------------------- | ------------------------------- | --------------------- | -------------------------- | -----: | -----: | ------: |
| `Codex`                 | R✓ S◐ W◐ D✓ C◐<br>E1 E2 E3 E5 RA-Codex           | R✗ S✗ W✗ D✗ C✗<br>E13g                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✓ S✗ W✗ D✗ C✗<br>E18 | R◐ S✗ W✗ D✗ C✗<br>E19      |      3 |      4 |      18 |
| `Claude`                | R✓ S◐ W◐ D✓ C◐<br>E1 E2 E3 E4 E5 E6 E9 RA-Claude | R✓ S◐ W◐ D✓ C◐<br>E13a E2 E4 E5 E6                | R✓ S◐ W✗ D◐ C✗<br>E10 E11 E8 E5 | R✓ S✗ W✗ D✗ C✗<br>E18 | R✓ S✗ W✗ D✗ C✗<br>E19      |      7 |      8 |      10 |
| `Copilot`               | — (no such prompt)<br>E23                        | R✓ S✗ W✗ D◐ C◐<br>E13d E2 E5 E14                  | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✓ S✗ W✗ D✗ C✗<br>E19 E13d |      2 |      2 |      16 |
| `Gemini`                | R✓ S◐ W◐ D✓ C◐<br>E1 E2 E5 RA-Gemini             | R✗ S✗ W✗ D✗ C✗<br>E13g                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✓ S✗ W✗ D✗ C✗<br>E19      |      3 |      3 |      19 |
| `Opencode`              | R✗ S✗ W✗ D✗ C✗<br>E22                            | R✓ S✗ W✗ D◐ C◐<br>E13c E2 E5 RA-OpenCode          | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      1 |      2 |      22 |
| `Qwen`                  | R✓ S◐ W◐ D✓ C◐<br>E1 E2 E5 RA-Qwen               | R✗ S✗ W✗ D✗ C✗<br>E13g                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      2 |      3 |      20 |
| `CursorCli`             | — (no such prompt)<br>E23                        | R✓ S◐ W◐ D◐ C◐<br>E13b E2 E5 E14                  | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      1 |      4 |      15 |
| `Cursor`                | R✗ S✗ W✗ D✗ C✗<br>E17                            | R✗ S✗ W✗ D✗ C✗<br>E17                             | R✗ S✗ W✗ D✗ C✗<br>E17           | R✗ S✗ W✗ D✗ C✗<br>E17 | R✗ S✗ W✗ D✗ C✗<br>E17      |      0 |      0 |      25 |
| `Goose`                 | R✗ S✗ W✗ D✗ C✗<br>E24                            | R✓ S✗ W✗ D◐ C◐<br>E13f E2 E5 E14 E20              | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      1 |      2 |      22 |
| `Grok`                  | R✓ S◐ W◐ D✓ C◐<br>E1 E2 E5 RA-Grok E21           | R✗ S✗ W✗ D✗ C✗<br>E13g                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      2 |      3 |      20 |
| `Amp`                   | — (no such prompt)<br>E23                        | R✓ S◐ W◐ D◐ C◐<br>E13e E2 E5 E14                  | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      1 |      4 |      15 |
| `Muse`                  | R✗ S✗ W✗ D✗ C✗<br>E16                            | R✗ S✗ W✗ D✗ C✗<br>E16                             | R✗ S✗ W✗ D✗ C✗<br>E16           | R✗ S✗ W✗ D✗ C✗<br>E16 | R✗ S✗ W✗ D✗ C✗<br>E16      |      0 |      0 |      25 |
| `Zcode`                 | R✓ S◐ W◐ D✓ C◐<br>E1 E2 E5 E15                   | R✗ S✗ W✗ D✗ C✗<br>E13g                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      2 |      3 |      20 |
| `MinimaxCode`           | R✓ S◐ W◐ D◐ C◐<br>E1 E2 E5 E15                   | R✗ S✗ W✗ D✗ C✗<br>E13g                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      1 |      4 |      20 |
| `AntiGravity`           | — (no such prompt)<br>E23                        | R◐ S✗ W✗ D✗ C✗<br>E13h                            | R✗ S✗ W✗ D✗ C✗<br>E10           | R✗ S✗ W✗ D✗ C✗<br>E18 | R✗ S✗ W✗ D✗ C✗<br>E19      |      0 |      1 |      19 |
| `Antigravity`           | R✗ S✗ W✗ D✗ C✗<br>E17                            | R✗ S✗ W✗ D✗ C✗<br>E17                             | R✗ S✗ W✗ D✗ C✗<br>E17           | R✗ S✗ W✗ D✗ C✗<br>E17 | R✗ S✗ W✗ D✗ C✗<br>E17      |      0 |      0 |      25 |
| **All**                 |                                                  |                                                   |                                 |                       |                            | **26** | **43** | **311** |

Per agent, ✓ / ◐ / ✗ (of 25 checks; 20 where a kind is —): Claude 7 / 8 / 10; Codex
3 / 4 / 18; Gemini 3 / 3 / 19; Qwen, Grok and Zcode 2 / 3 / 20; MinimaxCode 1 / 4 / 20;
CursorCli and Amp 1 / 4 / 15; Copilot 2 / 2 / 16; Opencode and Goose 1 / 2 / 22; AntiGravity
0 / 1 / 19; Muse, Cursor and Antigravity 0 / 0 / 25. All: 26 ✓, 43 ◐, 311 ✗.

The WebUI column (W) is measured before this change. With it, the card draws everything the
event carries, so W follows S: it becomes ✓ wherever the recorder fills the shape (see the
handover list).

What the matrix says, in short:

- **Questions** are recognized and answered for seven agents, but what reaches the browser is
  the labels only: the native recognizers read no description, preview, header or step, and the
  free-text option arrives as an ordinary label (E2, E4). The WebUI drew what it got (E5).
- **Permission gates** are recognized for seven agents. Three of them (Opencode, Copilot,
  Goose) are read as a bare yes/no, so their "always" and "tell it what to do" options never
  reach the browser and cannot be chosen there (E13c, E13d, E13f). The WebUI drew a
  confirmation as a generic Approve / Reject, not as the agent's options (E5).
- **Safety prompts** exist for Claude Code only. The recorder takes a person's answer to a parked
  one, `Yes` included, but no real-agent test has seen it land, and the event does not carry the
  prompt whole yet (E8, E11).
- **Plan approvals** are recognized for Claude Code and Codex, and **login and other dialogs**
  for Claude Code, Codex, Gemini and Copilot, each with its kind; no event carries the kind or
  the plan yet (E18, E19).
- **Confirmation** is half built everywhere: the route answers `accepted: true` once the
  recorder's socket took the frame, and a refusal the recorder meets is only logged (E6, E7).
- An answer given at the terminal first does close the browser's copy, for every agent the
  pipe recognizes (E9). That part of AQA-AREQ4 holds today.

## Evidence

- **E1** — `recognize` dispatches per agent: crates/ah-scenario-format/src/agent_question/tui.rs
  (`recognize`, l. 152). The production pipe calls it through
  `ah_agents::native_tui_question::recognize_from_bytes` from `RecorderQuestionPipe`
  (crates/ah-tui/src/native_tui_question_pipe.rs).
- **E2** — `recognized_to_contract` (crates/ah-agents/src/native_tui_question.rs, l. 163) builds
  each option with `id: None, description: None, preview: None`; a gate read as a confirmation
  becomes the two options `Yes` and `No`, whatever the dialog offered. No header, detail,
  command or step is carried.
- **E3** — The LLM proxy's upfront signal (`question_event_from_tool_call`,
  crates/llm-api-proxy/src/main.rs l. 11654) carries `id`, `label` and `description`, but only
  the first of the tool call's questions, no header or preview, and only for an agent that talks
  through Agent Harbor's proxy while the recorder listens.
- **E4** — The `claude_code_session_tools` recording (Claude Code 2.1.322, ux-running-items r7,
  `target/webui-recordings/claude_code_session_tools-*/events.wire.json`): the `AskUserQuestion`
  call carries `"description": "Ship it in the browser first"` and the header `Rollout`; the
  `agent_question` for it carries labels only, and the auto-added `Type something.` as a plain
  option. Its permission gate `native-question:7` carries the three options with their
  permission kinds, but not the command.
- **E5** — `AgentQuestionCard` before this change: options by label only; a `confirmation` drawn
  as Approve / Reject whatever its options; no description, preview, free-text option, command,
  danger or step.
- **E6** — The answer route (crates/ah-rest-server/src/handlers/session_question_answer.rs) maps
  `optionIds` (id or label) and `confirm` onto a label, sends `DeliverQuestionAnswer` with the
  text only (no request binding) and answers `accepted: true` once the frame is written.
- **E7** — The recorder logs "no parked native-TUI question takes the answer" and reports nothing
  when `deliver_answer_as` returns `false` (crates/ah-tui/src/record.rs l. 14610;
  crates/ah-tui/src/passthrough_control_bridge.rs l. 487). No `question_answer_refused` event
  exists.
- **E8** — A parked safety prompt takes a delivered answer (`deliver_safety_answer`,
  native_tui_question_pipe.rs): a person's `Yes` or `No` by label, option id or yes/no, logged
  with the command and `answered_by` before it is typed, and confirmed when the prompt leaves the
  screen; the Manager may refuse but not approve
  ([Agent-Safety-Prompts.md § A person's answer from the browser](Agent-Safety-Prompts.md#a-persons-answer-from-the-browser)).
  Tested against the captured 2.1.272 prompt in the pipe's tests; no real-agent round-trip, and
  the route still reports a delivery as accepted before the agent took it (E6).
- **E9** — A parked question that leaves the screen without a delivered answer emits
  `session_resumed` with the deliverer `unknown` (`settle_parked`, l. 882); the route's
  `held_question` and the WebUI's agent-question-lifecycle.ts close on it.
- **E10** — `recognize_safety_prompt_from_bytes` returns `None` for every agent but Claude:
  "Today only Claude Code has such a prompt measured" (native_tui_question.rs l. 138).
- **E11** — `safety_park_events` (native_tui_question_pipe.rs l. 688): a `confirmation` whose
  prompt is the reason, a blank line and the command; options by label without permission kinds;
  no danger class; no auto-deny deadline, although the recognizer reads one
  (`RecognizedSafetyPrompt::auto_deny_in`).
- **E13a** — Claude tool-permission dialog: `recognize_claude_permission_prompt` (tui.rs l. 2056),
  golden `claude_2_1_322_permission_prompt.screen` (a real capture).
- **E13b** — Cursor CLI: `recognize_cursor_approval` (tui.rs l. 1565), the frame verbatim in
  `cursor_run_command_approval`; labels are shortened ("Add to allowlist" for
  "Add Shell(…) to allowlist?") and the keys dropped.
- **E13c** — OpenCode: "Allow once / Allow always / Reject" read as a confirmation
  (`recognize_opencode_permission_prompt`, tui.rs l. 1376); "Allow always" is lost.
- **E13d** — Copilot: the numbered approval read as a confirmation
  (`recognize_copilot_numbered_approval`, l. 1267); "Yes, and approve bash for this session" and
  "No, and tell Copilot what to do" are lost. Its folder-trust dialog has the same shape and
  is read as a dialog (`recognize_copilot_folder_trust`).
- **E13e** — Amp: `recognize_amp_approval` (l. 1486), the frame verbatim in
  `amp_approval_required_dialog`; the four options keep their labels; the tool and command lines
  are dropped.
- **E13f** — Goose: "Allow / Deny / Cancel / Always Allow" read as a confirmation
  (`recognize_goose_tool_confirmation`, l. 1431); "Cancel" and "Always Allow" are lost.
- **E13g** — No gate recognizer for this agent. Its real-agent tests run with approvals off
  (`--yolo`, `--mode yolo`, "Full access"), so its approval dialog was never captured.
- **E13h** — AntiGravity: the generic y/n heuristic (`recognize_approval_prompt`) only; no
  capture, no round-trip.
- **E14** — Copilot, Cursor and Amp round-trips: milestones RA-Copilot, RA-Cursor and RA-Amp are
  `planned`; the proof-of-concept commits e96cbc3bba, 7ae94937f1 and 1bd74fcec9 drove the
  allowing option only. RA-Goose is `blocked`.
- **E15** — ZCode: b5c40c60e7 drives the real 0.18.0 TUI through a question and its review step.
  MiniMax Code: 57fbc6bebb has the recognizer and two real captures, but 0.7.6 aborted under
  `ah agent record`, so no real-agent round-trip exists.
- **E16** — Muse: `question_agent_of` returns `None` (crates/ah-cli/src/session_feature.rs l. 31);
  `request_user_input` is in agent-requests/muse/1.4.8/tools.json.
- **E17** — Cursor (GUI) and Antigravity (GUI): `question_agent_of` returns `None`; their prompts
  are in a GUI the recorder does not read.
- **E18** — Claude Code's plan approval (its `ExitPlanMode` dialog, captured from 2.1.322) and
  Codex's ("Implement this plan?", captured from 0.169.0 in Plan mode) are recognized as
  `plan_approval` prompts with every option, and with the plan as `detail` when the whole plan
  is on screen (`test_claude_plan_approval_*`, `test_codex_plan_approval_*` in
  crates/ah-scenario-format/tests/agent*question_tui.rs). Claude Code cuts a plan taller than
  its dialog off behind a `↓`, so such a plan has no `detail`. Neither the kind nor the plan
  reaches the event (E2). Other agents' plan tools are in the fixtures only: `ExitPlanMode`
  (zcode/0.18.0), `exit_plan_mode` (qwen/0.14.5), `enter_plan_mode` (gemini*, no exit tool
  captured).
- **E19** — Recognized from captures, with their kind: the sign-in menus of Codex 0.167.1 and
  Gemini 0.68.0 (`login`), and the folder-trust dialogs of Claude Code 2.1.322 and Copilot
  1.0.40 (`dialog`). Neither the kind nor the dialog's text reaches the event (E2). Codex
  0.169.0's "Update available" menu, which it shows at start when a newer release exists, is
  captured but not recognized, and Agent Harbor does not turn Codex's update check off
  (`check_for_update_on_startup`), so it can hold a session: the one dialog cell marked ◐.
  Grok's device-code sign-in has no options and is not recognized. `SessionLoginRequiredEvent`
  and `LoginRequiredCard` serve Agent Harbor's own login acquisition
  ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)), not an agent's dialog.
  Claude Code's workspace-trust dialog is pre-seeded off (crates/ah-agents/src/claude.rs).
- **E20** — Over ACP a permission arrives as `session/request_permission` with option ids and
  kinds, answered through the feedback table
  ([AQA § Answering a permission gate](Agent-Question-Automation.md#answering-a-permission-gate));
  RA-Goose's consent round-trip passed over ACP.
- **E21** — Grok: RA-Grok passed against grok 0.2.82; the current fixture
  (agent-requests/grok/1.0.44) declares no question tool.
- **E22** — OpenCode's `question` tool is gone from 1.14.35 and 1.18.12
  (agent-requests/opencode/); there is no recognizer for it.
- **E23** — No question tool in the agent's captured tool set
  (agent-requests/&lt;agent&gt;/\*/tools.json).
- **E24** — Goose asks through a schema-form elicitation over MCP/ACP; there is no native-TUI
  recognizer for it.
- **RA-\*** — the per-agent real-agent milestones in
  [Agent-Question-Automation.milestones.org](../milestones/Agent-Question-Automation.milestones.org).
  They ran the Manager's path (`--native-tui-auto-answer`); a person's answer takes the same
  `deliver_answer_as` (`e2e_native_tui_question_human_path_per_agent`,
  tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs).

## What the terminal shows that no option carries yet

The captures show choices outside the option list, which AQA-AREQ4 covers too:

- the footer keys: Claude Code's "Esc to cancel · Tab to amend", ZCode's "s skips … Esc
  declines", MiniMax Code's "Esc cancel", Codex's "tab to add notes";
- Claude Code's "Chat about this" row (2.1.322), which the stories carry as an option;
- the review step after a multi-select or a questionnaire (Claude Code's "Review your answers",
  ZCode's "Review answers"), which confirms an answer the browser gave and is submitted with it.

How the footer keys are carried is an operator question (~/ah/ux-home-questions.md, "Prompt
parity"). The default: as options with their `key`, after the agent's list.

## Captured fixtures

The stories `Task Details/Cards/Agent Prompts` draw captured prompts only
(webui/app/src/stand-ins/agent-prompts.ts; its test checks that every text of each event is on
the capture):

| Story id                                                         | Agent       | Kind                         | Capture                                                             |
| ---------------------------------------------------------------- | ----------- | ---------------------------- | ------------------------------------------------------------------- |
| `task-details-cards-agent-prompts--claude-question-preview`      | Claude      | question (single, preview)   | golden-screens/claude_2_1_322_preview.screen                        |
| `task-details-cards-agent-prompts--claude-question-multi`        | Claude      | question (multi, free text)  | golden-screens/claude_2_1_322_multi_select.screen                   |
| `task-details-cards-agent-prompts--claude-permission`            | Claude      | permission                   | golden-screens/claude_2_1_322_permission_prompt.screen              |
| `task-details-cards-agent-prompts--claude-safety`                | Claude      | safety                       | golden-screens/claude_safety_300_rm_inline_shell.screen             |
| `task-details-cards-agent-prompts--codex-question`               | Codex       | question (descriptions)      | golden-screens/codex_upstream_options.screen (Codex's own snapshot) |
| `task-details-cards-agent-prompts--zcode-question-single`        | Zcode       | question (single, free text) | golden-screens/zcode_single_choice.screen                           |
| `task-details-cards-agent-prompts--zcode-question-multi`         | Zcode       | question (multi)             | golden-screens/zcode_multi_choice.screen                            |
| `task-details-cards-agent-prompts--minimax-code-question-single` | MinimaxCode | question (single)            | golden-screens/minimax_code_single_choice.screen                    |
| `task-details-cards-agent-prompts--minimax-code-question-multi`  | MinimaxCode | question (multi)             | golden-screens/minimax_code_multi_choice.screen                     |
| `task-details-cards-agent-prompts--amp-permission`               | Amp         | permission                   | agent_question_tui.rs `amp_approval_required_dialog` (verbatim)     |
| `task-details-cards-agent-prompts--cursor-cli-permission`        | CursorCli   | permission                   | agent_question_tui.rs `cursor_run_command_approval` (verbatim)      |
| `task-details-cards-agent-prompts--fixture-gaps`                 | all         | —                            | the gaps below                                                      |

The three Claude Code 2.1.322 question screens came from ux-running-items
(golden-screens/README.md § "Claude Code's multi-select question") and are copied byte for byte.

**Gaps: no capture.** 72 agent-and-kind cells, four of them prompts the agent does not have; the
story `FixtureGaps` lists each with its reason. Where a recognizer exists, the reason is:

- Gemini question: `gemini_multi_choice.screen` is constructed from the source.
- Qwen and Grok questions; Copilot, OpenCode and Goose permissions: the frame in the test is a
  layout typed from a first-hand capture, not the capture itself.
- Claude Code's and Codex's plan approvals, Codex's and Gemini's sign-ins and Claude Code's
  and Copilot's folder-trust dialogs: captured (golden-screens/), not yet drawn by a story.
- Every other plan approval and login dialog, every safety prompt but Claude Code's, and every
  prompt of Muse and of the two GUI agents: never captured.

## Related

- [Agent-Question-Automation.md](Agent-Question-Automation.md): AQA-AREQ1 – AQA-AREQ4, the TUI
  question model, the milestones M12 – M14.
- [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md): the safety prompt and its gate.
- [REST-Service/API.md § Answer a held question](REST-Service/API.md#answer-a-held-question).
