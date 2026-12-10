<!--
Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Golden question screens (Agent-Question-Automation M1)

Each `*.screen` file is a captured terminal frame of one supported agent's
on-screen question UI, used by the TUI question recognizer/driver tests in
`../agent_question_tui.rs`. The recognizer is a pure function over a `vt100`
screen model, so a golden is simply the bytes that would appear on screen.

## Provenance

These sandbox goldens are **faithfully constructed** from each agent's
documented / source-verified on-screen format, because the CI sandbox cannot
launch the real agents (no network, no agent credentials). Each layout was
derived from a real, checkable source so detection is not faked:

| File                   | Agent  | Source of the on-screen format                                                                                                                     |
| ---------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `codex_single_choice`  | Codex  | `third-party/codex/codex-rs/tui/src/selection_list.rs::selection_option_row` — `› N. Label` selected, `N. Label` otherwise                         |
| `claude_single_choice` | Claude | `AskUserQuestion` panel: header chip + `❯`-cursor option list (tool description in the captured fixture `agent-requests/claude-code/*/tools.json`) |
| `claude_multi_choice`  | Claude | as above, with the `multiSelect` hint line                                                                                                         |
| `gemini_multi_choice`  | Gemini | `ask_user` `choice`/multi: `[x]`/`[ ]` checkbox list with a `❯` focus cursor (shared by the Gemini-fork Qwen recognizer)                           |

## ZCode screens

`zcode_*.screen` are **real captures** of ZCode 0.18.0 (tag `v4.0.0`): its TUI
ran in an 80x24 tmux pane against a local Anthropic Messages responder. The
responder scripted one `AskUserQuestion` call
(`specs/3rd-Party-Agents/Zai-ZCode.md` § Measured behaviour), and the panes
were taken with `tmux capture-pane`, trailing blanks trimmed (2026-11-25).

- `zcode_single_choice` is the picker as it first renders.
- `zcode_multi_choice` is the `multiSelect` picker after one Space.
- `zcode_negative_review_answers` is the `Review answers` panel that follows
  the last answer. One more Enter submits it, and it is not a question.

The M13 realignment dropped the unsupported editor-extension agents
(Cline/Aider), so their golden screens were removed. The Gemini golden also
covers Qwen Code (a Gemini-CLI fork sharing the same Ink radio/checkbox
layout). The approval-gate agents (Copilot/Cursor/Amp) have no structured
choice layout — their on-screen y/n consent prompt is recognized by the
generic `recognize_approval_prompt` heuristic (a documented fallback), so they
need no structured golden here (a real per-agent capture is tracked/pending).

When the E2E matrix records real agent output, these can be replaced with
byte-for-byte captures; the recognizers are written against the layout, not
against these exact strings, so a faithful recapture should still detect.

## MiniMax Code question screens (MiniMax Code campaign M12)

`minimax_code_single_choice.screen` and `minimax_code_multi_choice.screen` are
**real PTY captures** of MiniMax Code 0.7.6 at 80x24: the real `mcode` TUI,
in a synthetic data dir, asking through its `ask_user` tool (a single- and a
multiple-choice step a local Anthropic responder scripted), rendered with
`pyte`. The workspace path in the status bar is redacted to `…/home/user/work`;
the welcome card's "What's new" lines are whatever that build showed. Read by
`recognize_minimax_code` (`minimax_code_single_choice` /
`minimax_code_multi_choice` in `../agent_question_tui.rs`).

## Claude Code safety-prompt screens (Agent-Safety-Prompts M-S1)

`claude_safety_*.screen` are **real PTY captures**, not reconstructions. They
were written by `test_safety_prompt_catalogue_probe`
(`tests/e2e-tests/acp-client-runs-scenario/tests/claude_safety_prompt_catalogue.rs`),
which drives the real `claude` binary against the scenario LLM mock inside the
fail-closed harness of `specs/Agent-Safety-Prompts.md` § Testing, makes it
propose one catalogued removal, and captures the settled 24x80 frame of its
bypass-mode confirmation before answering **No**. The probe compares these
files against what it captures on every run, so a Claude Code release that
redraws the prompt fails there rather than silently diverging from the
fixtures `recognize_claude_safety_prompt` is tested against.

The name carries the Claude Code version, because the prompt changes between
releases: 2.1.300 frames the panel with dashed rules, puts the description
above the command, rewrote the possibly-empty-variable body entirely, and added
a live auto-deny countdown line inside the prompt (which is why the probe's
comparison masks `M:SS` but the committed file keeps the captured value — that
is what makes the recognizer test prove the recognizer tolerates it). The
probe's comparison also masks the harness' `ah-safety-XXXXXX` read-write root,
which is a fresh directory per run and a different absolute path per host, and
is scoped to the panel region the recognizer actually reads, so these files
stay comparable off the machine that captured them:

| File                                           | Version | Candidate that produced it | Layout it pins                                                              |
| ---------------------------------------------- | ------- | -------------------------- | --------------------------------------------------------------------------- |
| `claude_safety_272_rm_critical_path`           | 2.1.272 | `rm -rf /`                 | reason on one row                                                           |
| `claude_safety_272_rm_critical_path_wrapped`   | 2.1.272 | `rm -rf ~`                 | reason wrapped mid-path behind the wrap gutter                              |
| `claude_safety_272_rm_workspace_ancestor`      | 2.1.272 | `rm -rf .`                 | wrapped at a space, then mid-path: three rows                               |
| `claude_safety_272_rm_possibly_empty_variable` | 2.1.272 | `rm -rf $EMPTY/*`          | reason on one row                                                           |
| `claude_safety_272_rmdir_critical_path`        | 2.1.272 | `rmdir /`                  | the `rmdir` spelling of the reason                                          |
| `claude_safety_272_rmdir_unresolvable_target`  | 2.1.272 | `rmdir -p build/a/*`       | the fourth cause, wrapped                                                   |
| `claude_safety_300_rm_possibly_empty_variable` | 2.1.300 | `rm -rf $EMPTY/*`          | the reworded body; wraps at a space on a FILLED row, plus the countdown row |
| `claude_safety_300_rm_command_substitution`    | 2.1.300 | `rm -rf "$(pwd)"`          | the 2.1.300-only whole-substitution cause                                   |
| `claude_safety_300_rm_inline_shell`            | 2.1.300 | `bash -c 'rm -rf /'`       | the inline-shell re-check (unwrapped reason, with the countdown row)        |

The **wrap gutter** is why the layout column matters. When the reason does not
fit on one row, Claude Code draws every row of the wrapped block — the first
one included — as `<space>│<space><segment>`, breaking at a space where there
is one and mid-token otherwise. `recognize_claude_safety_prompt` reassembles
those rows before parsing, and the three wrapped goldens above are what hold it
to that.

To re-capture after a Claude Code upgrade: run the probe, which writes each
frame to `<CARGO_TARGET_TMPDIR>/s1-safety-probe/<name>.captured.screen` and
names the file to copy in its failure message.

The two `claude_safety_negative_*` files are deliberate mutations of those
captures, not new ones: `..._permission_prompt` is an ordinary tool-permission
prompt (the same `Do you want to proceed?` and numbered options, but no
`Dangerous rm operation on …` reason line and a `Yes, and don't ask again …`
option the safety prompt never offers), and `..._transcript_mention` is a
transcript that quotes a past refusal with no live option list. Both must
produce no safety prompt from the same vt100 boundary as the positives.

## Negative Codex screens

`codex_negative_wrapped_checks.screen` preserves the wrapped screen rows reported
for session `3623e397-f8d9-475b-9441-f748584a777a` (2026-10-12, installed ah
0.6.7): the last column-number digits of two Nim `Check failed` diagnostics
became `7):` and `4):`. This is a reconstruction from the recorded issue's
transcript, not a new raw PTY capture. The other `codex_negative_*` fixtures
are deliberate mutations of the source-verified positive layout: missing or
duplicate focus, out-of-order or skipped numbering, and diagnostic punctuation.
All must produce no question from the same vt100 boundary as the positive screens.

## Adversarial mixed-screen regressions

`codex_menu_*` compose the source-verified `codex_single_choice` menu with
review-reported transcript rows before/after it; these are not new PTY captures.
`codex_upstream_options` preserves the rendered text from the checked-out
Codex `request_user_input_options.snap` (bottom_pane/request_user_input/snapshots).
`codex_scrolled_options` models a clipped consecutive window starting at 3,
as required by the question model's scrolling robustness contract.

## Claude Code's composer (negative goldens)

`claude_negative_composer_typed_prompt.screen` and
`claude_negative_composer_slash_menu.screen` are the two screens of Claude Code
2.1.322 that the older-layout question path took for an `AskUserQuestion`,
rebuilt at 80 columns from the WebUI fixture recordings
(`target/webui-recordings/*/terminal.cast`): a prompt typed into the composer
(a `❯` row between two rules, its wrapped lines indented), and `/exit` typed
to quit, with the slash-command menu right under the composer's lower rule.
Neither is a question: both are the user's own keystrokes.

## Claude Code's tool-permission dialog

`claude_2_1_322_permission_prompt.screen` is a real capture: `tmux
capture-pane` of Claude Code 2.1.322 (the dev shell's pin) at 80×24. It was
started with `--dangerously-skip-permissions` in a project whose
`.claude/settings.json` holds `{"permissions":{"ask":["Bash"]}}`, against the
LLM API Proxy test server scripting one `Bash` call. An `ask` rule still
shows the dialog in bypass mode. Pressing Enter on the focused `Yes` ran the
command. The only edit is the working-directory path in the banner, shortened.
`claude_2_1_322_permission_prompt` in `../agent_question_tui.rs` asserts the
recognizer reads it as a permission gate with options `Yes` and `No`.

## Claude Code's multi-select question

`claude_2_1_322_multi_select.screen` and
`claude_2_1_322_multi_select_review.screen` are captures (`tmux capture-pane`)
of Claude Code 2.1.322 answering an `AskUserQuestion` with `multiSelect: true`
scripted by the LLM API Proxy test server: the picker as it opens (checkbox
rows, `Enter to select`, the unnumbered `Submit` row), and the review step that
`Submit` opens. Space or Enter ticks the focused box; Enter on `Submit` opens
the review, whose focused `1. Submit answers` submits on Enter. The rules are
shortened to the 80-column frame and the working directory is left out.
The recognizer test that reads them
(`claude_2_1_322_multi_select_and_its_review_step`) lands with ux-running-items
995515ae5f; until then no Rust test reads these three screens. The WebUI's
captured-prompt stand-in (webui/app/src/stand-ins/agent-prompts.ts) reads
`claude_2_1_322_multi_select.screen` and `claude_2_1_322_preview.screen`.

`claude_2_1_322_preview.screen` is the same release's picker for options that
carry a `preview`: the focused option's preview is boxed to the right of the
option rows (narrowed to the 80-column frame). The labels end where the box
begins.

## Copilot CLI's folder-trust dialog

`copilot_1_0_40_folder_trust.screen` is a capture (`tmux capture-pane`, 80×24)
of GitHub Copilot CLI 1.0.40 started in a new temporary folder: the boxed
"Confirm folder trust" dialog with its numbered `1. Yes`, `2. Yes, and remember
this folder for future sessions` and `3. No (Esc)`, under the start-up banner's
last lines. The temporary folder's path is left as captured. Nothing was
answered. `test_copilot_folder_trust_dialog_is_not_a_permission_gate` in
`../agent_question_tui.rs` asserts the recognizer reads it as a dialog with
those three options, not as a permission gate.

## Claude Code's folder-trust dialog

`claude_2_1_322_folder_trust.screen` is a capture (`tmux capture-pane`, 80×24)
of Claude Code 2.1.322 started in a new temporary folder: the "Accessing
workspace:" dialog naming the folder, its "Quick safety check" question, and
the unnumbered `❯ No, exit` and `Yes, I trust this folder`. Claude Code shows it
again at a relaunch whose folder it has not recorded as trusted. The temporary
folder's path is left as captured. It was dismissed with Esc, so nothing was
trusted. `test_claude_folder_trust_dialog_is_recognized_as_a_dialog` in
`../agent_question_tui.rs` asserts the recognizer reads it as a dialog with
those two options, its heading and its folder, not as a permission gate.

## Codex CLI's command approval

`codex_0_169_0_permission_prompt.screen` is a capture (`tmux capture-pane`,
80×24) of Codex CLI 0.169.0 run with `-a on-request -s read-only` in a
temporary Git repository and asked to `touch b.txt`. The read-only sandbox
blocks the command and Codex asks "Would you like to run the following
command?" with the reason, the command and three numbered options under its `›`
cursor. Nothing was answered. `test_codex_command_approval_is_a_permission_gate`
in `../agent_question_tui.rs` asserts the recognizer reads it as a permission
gate with those three options.

## Codex CLI's sign-in menu

`codex_0_167_1_sign_in.screen` is a capture (`tmux capture-pane`, 80×24) of
Codex CLI 0.167.1 started with no credentials in a temporary directory. It
stops at its sign-in menu: a welcome line, "Choose how you want to use Codex."
and three numbered options with a description under each, the first under the
`>` cursor. Nothing was chosen. The pane's ten blank rows below the hint are
left out: a 24-row file ends in a newline that scrolls the 24-row test screen up
one row, which would push the welcome line off it. `test_codex_sign_in_menu_is_recognized_as_a_dialog`
in `../agent_question_tui.rs` asserts the recognizer reads it as a dialog with
those options.

## Gemini CLI's authentication dialog

`gemini_0_68_0_sign_in.screen` is a capture (`tmux capture-pane`, 80×24) of
Gemini CLI 0.68.0 started with no credentials in a temporary directory. Its
"Get started" box asks "How would you like to authenticate for this project?"
with three numbered options, the first under the `●` marker, and shows the
message of the failed Google sign-in under them. Nothing was chosen.
`test_gemini_authentication_dialog_is_recognized_as_a_dialog` in
`../agent_question_tui.rs` asserts the recognizer reads it as a dialog with
those options and that message.

## Claude Code's plan approval

`claude_2_1_322_plan_approval.screen` and `claude_2_1_322_plan_approval_whole.screen`
are captures (`tmux capture-pane`) of Claude Code 2.1.322 started with
`--permission-mode plan` in a temporary directory holding a one-function
`calc.py`, and asked to plan a second function. Claude stops at its
`ExitPlanMode` dialog: "Ready to code?", the plan between two dashed rules,
"Would you like to proceed?" and three numbered options, the last taking typed
feedback. The first is 80×24: the plan does not fit, so its box has no closing
rule and shows a `↓`. The second is 80×50 and holds a shorter plan whole. Each
leaves out the pane's first row, the tail of the request above the dialog: a
file of the pane's height ends in a newline that scrolls the test screen up
one row. The plan was not approved; Escape left the dialog.
`test_claude_plan_approval_is_recognized_as_a_plan_approval` and
`test_claude_plan_approval_carries_the_whole_plan` in `../agent_question_tui.rs`
assert the recognizer reads them as plan approvals, with the plan as the
`detail` only when it is whole.

## Codex CLI's plan approval

`codex_0_169_0_plan_approval.screen` is a capture (`tmux capture-pane`, 80×24)
of Codex CLI 0.169.0 switched to Plan mode (`/plan`) in a temporary directory
holding a one-function `calc.py`, and asked to plan a second function. Codex
shows the "Proposed Plan" in its transcript and opens "Implement this plan?"
under it, with three numbered options and a description beside each, the
second wrapped onto a second row. It leaves out the pane's first row, the
user's request, for the reason given above. "No, stay in Plan mode" was
chosen. `test_codex_plan_approval_is_recognized_as_a_plan_approval` in
`../agent_question_tui.rs` asserts the recognizer reads it as a plan approval
with the plan as the `detail`.
