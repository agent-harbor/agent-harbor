# Activity Feed Presentation: hiding, coalescing and verbosity

> **Status:** ☐ Proposed (operator, 2026-11-19). Shared by the WebUI's GUI view
> ([WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md), the central feed of
> the task-details, home and Manager conversation pages) and the TUI's Agent
> Activity view ([Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md)). Both
> render the same session events
> ([ah-agent-record.md](ah-agent-record.md), the AHR session events) through the
> same presentation rules, so a session reads the same in both.

## Why

The operator, on the feeds rendered from real recorded sessions: "There is quite
a lot of technical junk in the agent activity captured from real sessions. The
initial metadata events, etc. We can hide some events from the timeline in
general and make them accessible through contextual menus or other means. We can
coalesce subsequent events from the same kind (agent read 4 files). Agent
executed 4 tools, etc. Grok and Claude code has the best modern TUI logic for
presenting the agent activity IMO. In agent harbor, our principle is that
everything we collapse, we also offer for expansion, so the user can really dig
into the nitty gritty details if they wish. We also should offer a verbosity
knob that controls the level of collapsing we do."

## AFP-AREQ1: Nothing is lost: everything collapsed or hidden can be expanded

Every presentation rule below only changes how events are shown. Any event a
rule hides, coalesces or shortens can be reached from the place it would have
appeared:

- a coalesced group expands in place into its members;
- a shortened output or thought expands to its full text;
- a hidden event can be reached from the rows around it (AFP-AREQ2).

Expansion is local: it changes one group, not the verbosity. A raised verbosity
(AFP-AREQ4) shows the same details everywhere at once.

- _Observed by:_ a test that, at every verbosity, the set of events reachable by
  expanding everything equals the session's full event list.

## AFP-AREQ2: Technical events are hidden from the timeline by default

These kinds of event are **technical**:

- session and recorder metadata (`session_started` details,
  `orchestration`/`monitoring_capabilities`, `session_activity_observation`);
- per-request accounting (`llm_request`, `llm_usage`; the RAW LLM view and the
  cost indicators show them);
- recorder bookkeeping (snapshot and relay notices);
- debug `log` records.

At the default verbosity they take no row. Each place where hidden events were
left out is reachable in two ways:

- a row's context menu (right click, or the row's `⋯` button, or `.` in the
  TUI) offers **Show hidden events here (N)**, which reveals the hidden events
  between that row and the next;
- a thin, quiet marker `· N hidden ·` sits at a run of hidden events. It is
  shown only at verbosity 2 and above, or always when the run is at the very
  start of the session (the initial metadata).

The list of technical kinds is data, shared by both UIs, not a branch in each
view.

## AFP-AREQ3: Consecutive events of the same kind coalesce into one row

Consecutive tool activity of the same kind, with no user or agent message
between, is one row that names the count and the subjects:

| Run of                            | Row reads (default)                             |
| --------------------------------- | ----------------------------------------------- |
| file reads                        | `Read 4 files` · `auth.rs, session.rs, +2`      |
| searches (grep, glob, web search) | `Searched 3 times` · the patterns               |
| edits                             | `Edited 3 files` · `+42 −7` · the names         |
| shell commands                    | `Ran 4 commands` · the first command, `+3`      |
| tool calls of mixed kinds         | `Used 5 tools` · `Read ×2, Grep, Edit, Bash`    |
| thoughts between tool calls       | folded into the group they sit in, as `thought` |

- **Breaking a run.** A run is broken by:
  - a user or agent message;
  - a failure: a failed tool is never folded into a group of successes, but
    shown on its own row with its error;
  - a question to the user;
  - a sub-agent's start;
  - a gap of more than 60 s (default; the operator may revise).
- **What stays visible.** A group keeps the state of its members visible:
  running (the spinner of its last member), how many failed, and the total
  duration.
- **Expanding.** Expanding a group shows its members in order, each in its own
  row form.
- **Edits.** Edits stay their own rows at verbosity 2 and above, because the
  diff is the point. At 1 they coalesce, with the summed line counts.

## AFP-AREQ3b: The same fact is shown once

The operator: "There is also some redundant information (showing the same
executed command twice, etc)". Real sessions report one action through
several events:

- a `tool_use` and its `tool_result`;
- a recorder's own observation of the same command;
- an `orchestration` echo;
- a `file_edit` and the `diff` of the same file;
- an agent message that repeats the command it just ran.

The presentation merges them into one row, keyed by the tool call id where
there is one, else by the command text or path within a short window. The
merged row:

- shows each fact once: the command line once, its output once, the file
  name once;
- keeps the richest form: the diff over the edit summary, the full output
  over a preview.

The merged events stay reachable by expansion (AFP-AREQ1); at verbosity 3
the row lists its source events. The merge rules are data, shared by both
UIs, with a test per rule over the recordings (AFP-AREQ6).

## AFP-AREQ4: A verbosity knob

One knob sets how much is collapsed, from 0 to 3. Its default is 1 (default;
the operator may revise).

| Level | Name       | Shows                                                                                                                      |
| ----- | ---------- | -------------------------------------------------------------------------------------------------------------------------- |
| 0     | Summary    | messages only; each agent turn's tool work is one line (`Worked 2m · read 6 files · ran 4 commands · edited 2 files`)      |
| 1     | Default    | messages; coalesced groups (AFP-AREQ3); outputs and thoughts shortened to a few lines; technical events hidden (AFP-AREQ2) |
| 2     | Detailed   | every tool call on its own row; longer outputs; thoughts in full; `· N hidden ·` markers                                   |
| 3     | Everything | technical events inline as quiet rows; full outputs                                                                        |

- **Where the knob is.**
  - In the WebUI, the knob is a popup menu opened from a small level glyph
    beside the view switch's **GUI** choice (TDP-AREQ24). Operator
    amendment, 2026-11-21: "I think the verbosity picker can be shown as a
    popup menu that can be opened by clicking at appropriate control/symbol
    within the GUI choice." The menu sits on the shared popup surface: the
    four levels as radio items, the current one checked, each with a
    one-line description; a separator; **Save as default**. It shows its
    key, `⌥V` / `Alt+V`, which still cycles the levels. Clicking "GUI"
    itself switches views; the glyph only opens the menu, and choosing a
    level from another view also switches to GUI. The menu is reachable and
    navigable from the keyboard; Esc closes it. There is no separate
    control.
  - In the TUI, the knob is `keys:cycle-verbosity`, shown in the status row's
    contextual group (SVSB-AREQ14).
- **Scope of a change.** The level is the user's setting
  (`ui.activity.verbosity`, user layer and environment). A change made with
  the knob applies to the current session view until it is closed, unless
  the user saves it.
- **Keeping the reader's place.** Changing the level keeps the row at the top
  of the viewport in place. Follow mode (TDP-AREQ25) is unaffected.

## AFP-AREQ5: Patterns taken from the best agent TUIs

The operator names Claude Code and Grok's CLI as the best current
presentations. The implementation studies both and adopts their patterns
where they fit these rules. The study (2026-11-19: Claude Code 2.1 and its
docs, and the open-source Grok CLI's rendering code) found:

- **Claude Code** is the model to follow:
  - **Tool calls.** Each call is a header, `⏺ Bash(cargo test)`, with one
    result line under it (`⎿  Read 120 lines`, `⎿  Found 3 files`). The
    bullet's color carries the state: running, done or failed.
  - **Long output.** It is cut to its first lines and ends with
    `… +N lines (ctrl+o to expand)`, so the hint sits on the cut itself.
  - **Runs.** A run of reads, searches or MCP calls is one line:
    `Read 3 files, searched for 2 patterns`.
  - **Failures.** A failure has its own row: a red bullet and `⎿  Error: …`.
  - **Thinking.** It is a one-line stub. The full text is in the transcript.
  - **Sub-agents.** A sub-agent's row shows its latest step live
    (`+N more tool uses`), then one line when it is done:
    `Done (12 tool uses · 30k tokens · 1m 2s)`.
  - **Running state.** The turn has one spinner line, with the elapsed
    time, the tokens and `esc to interrupt`.
  - **Two verbosity controls.** The `verbose` setting (or `viewMode`)
    shows full output inline. `ctrl+o` opens a transcript of every call
    in full, with timestamps.
  - **Flat output.** `--ax-screen-reader` and reduced motion give flat,
    still output.
- **Grok CLI** is plainer:
  - **Tool calls.** Each call is one muted line, `→ Read src/a.ts`, with no
    result line.
  - **Clamps.** Diffs stop at 20 rows and logs at 15, with
    `… N more lines`. Only user messages expand (`ctrl+e`).
  - **What it lacks.** It has no coalescing, shows no reasoning, does not
    mark failures on the tool row, and has no verbosity control.
  - **Sub-agents.** It is good at these: `Explore: <task>` with a spinner
    while running, and one nested `→ <current activity>` line under it.

**Adopted.** Both UIs take these patterns:

- a header per call, with one `⎿` result line, and the state in the
  bullet's color;
- clamps that end in `… +N lines` and name the expand key or click;
- runs of reads and searches coalesced into one line (AFP-AREQ3);
- a failure on its own red row (AFP-AREQ3);
- thinking as a one-line stub;
- a sub-agent row that shows its latest step live and ends in a `Done (…)`
  summary;
- one spinner line for the turn, with the elapsed time;
- both a level knob (AFP-AREQ4) and a full view: verbosity 3, or the
  RAW LLM view;
- a reduced-motion mode.

## AFP-AREQ6: Recorded sessions are the test data

The rules are tested against the recordings of real sessions that the
Storybook stand-ins replay
([WebUI-Testing-Architecture.md → WTA-AREQ13](WebUI-Testing-Architecture.md)):

- for each recording and each level, a snapshot of the rows;
- a test of AFP-AREQ1's completeness.

A scenario that exercises one rule (a long run of reads, a failure inside a run
of commands, a gap) is added under `tests/scenarios/webui-state/`.
