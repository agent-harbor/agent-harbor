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
| `cline_single_choice`  | Cline  | `ask_followup_question`: bare-string options, numbered, `❯` cursor                                                                                 |
| `gemini_multi_choice`  | Gemini | `ask_user` `choice`/multi: `[x]`/`[ ]` checkbox list with a `❯` focus cursor                                                                       |
| `aider_confirmation`   | Aider  | `third-party/aider/aider/io.py::confirm_ask` — `<question> (Y)es/(N)o [Yes]:`                                                                      |
| `aider_free_form`      | Aider  | `third-party/aider/aider/io.py::prompt_ask` — `<question>:`                                                                                        |

When M2 records real agent output in the E2E matrix, these can be replaced
with byte-for-byte captures; the recognizers are written against the layout,
not against these exact strings, so a faithful recapture should still detect.
