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
