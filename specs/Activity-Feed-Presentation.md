# Activity Feed Presentation: hiding, coalescing and GUI styles

<!-- cspell:words mimicing -->

> **Status:** ☐ Proposed (operator, 2026-11-19). Shared by the WebUI's GUI view
> ([WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md), the central feed of
> the task-details, home and Manager conversation pages) and the TUI's Agent
> Activity view ([Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md)). Both
> render the same session events
> ([ah-agent-record.md](ah-agent-record.md), the AHR session events) through the
> same presentation rules, so a session reads the same in both.
>
> **Amended (operator, 2026-11-23).** The verbosity levels are the four
> **GUI styles**, Executive, Compact, Detailed and Full, and Executive is
> redefined around a manager-written summary of each turn that needs the
> user: [Executive-Turn-Summary.md](Executive-Turn-Summary.md) (ETS-AREQ1 to
> ETS-AREQ18). An entry's details and raw events move to the LLM view
> (AFP-AREQ1); pipelines (AFP-AREQ7) and line numbers (AFP-AREQ8) are added.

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

Expansion is local: it changes one group, not the style. A fuller GUI style
(AFP-AREQ4) shows the same details everywhere at once.

- _Observed by:_ a test that, at every style, the set of events reachable by
  expanding everything in the feed, together with the events the LLM
  view's Events tab lists (below), equals the session's full event list.

**Amended (operator, 2026-11-23): details and raw events only in LLM.**
The operator, verbatim: "The information that's currently displayed in
DETAILS and RAW EVENTS should really be accessible only through the RAW LLM
interface". The feed's former prototype's expansion ladder (FST-24,
[activity-feed-gui.md](Design-System/WebUI/activity-feed-gui.md)) stepped an entry through rest, open, **details** (the facts
panel) and **raw** (the wire events as JSON). In the feed the ladder now has
two steps:

- **rest**: the entry as the style shows it;
- **open**: the full text, output or diff, a group's members, a pipeline's
  stages (AFP-AREQ7).

The disclosure toggles between them (Enter or Space; Escape collapses).
The facts and the raw events are reached through **Open in LLM**, in the
entry's context menu and as the last item of an open entry:

- it switches the center view to LLM and selects the exchange the entry
  came from: the request whose response made the tool call, or, for an
  event no exchange made, the last exchange started before it;
- the exchange detail gains an **Events** tab (key `7`,
  [LLM-Traffic-Visualizer.md → LTV-AREQ4](LLM-Traffic-Visualizer.md)) that
  lists the session events between this exchange and the next of its
  thread, each with its facts (the prototype's FST-25 list: the tool and
  its input, the command, the working directory, the exit code, the times,
  the sizes, the model, the author, the sub-agent, the source event types)
  and its raw event as formatted JSON with Copy; the entry it was opened
  from is selected and scrolled to;
- a session with no captured LLM traffic still has the Events tab: the LLM view then lists the session's events alone, in time order, under its
  empty-capture explanation, so nothing the feed hides becomes unreachable.

- _Observed by:_ a component test that an open entry has no details or raw
  step, and that its Open in LLM selects the right exchange with the
  Events tab showing the entry selected; a test over a recording without
  LLM capture that every event is listed in the Events tab.

## AFP-AREQ2: Technical events are hidden from the timeline by default

These kinds of event are **technical**:

- session and recorder metadata (`session_started` details,
  `orchestration`/`monitoring_capabilities`, `session_activity_observation`);
- per-request accounting (`llm_request`, `llm_usage`; the LLM view and the
  cost indicators show them);
- recorder bookkeeping (snapshot and relay notices);
- debug `log` records.

At the default style (Compact) they take no row. Each place where hidden events were
left out is reachable in two ways:

- a row's context menu (right click, or the row's `⋯` button, or `.` in the
  TUI) offers **Show hidden events here (N)**, which reveals the hidden events
  between that row and the next;
- a thin, quiet marker `· N hidden ·` sits at a run of hidden events. It is
  shown only at Detailed and Full, or always when the run is at the very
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
- **Edits.** Edits stay their own rows at Detailed and Full, because the
  diff is the point. At Compact they coalesce, with the summed line counts.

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

The merged events stay reachable (AFP-AREQ1); at Full the row names its
source event types and their count, and the events themselves are in the LLM view's Events tab. The merge rules are data, shared by both
UIs, with a test per rule over the recordings (AFP-AREQ6).

## AFP-AREQ4: GUI styles: Executive, Compact, Detailed, Full

One knob sets how much is collapsed. It was a verbosity level from 0 to 3;
since 2026-11-23 its four settings are the **GUI styles**, named, defined
in
[Executive-Turn-Summary.md → ETS-AREQ1 to ETS-AREQ3](Executive-Turn-Summary.md#ets-areq1-four-gui-styles).
Its default is Compact (default; the operator may revise).

| Style     | Shows                                                                                                                                                                                                                    |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Executive | for a turn that needs the user, the manager's executive summary as the turn's last message (ETS-AREQ9); for any other turn, its last message and its tool work as one line (`Worked 2m · read 6 files · ran 4 commands`) |
| Compact   | messages; coalesced groups (AFP-AREQ3), a mixed run titled by its kinds (`Read 3 files, ran 5 commands`); outputs and thoughts shortened; technical events hidden (AFP-AREQ2)                                            |
| Detailed  | every tool call on its own row; longer outputs; thoughts in full; `· N hidden ·` markers                                                                                                                                 |
| Full      | technical events inline as quiet rows; full outputs                                                                                                                                                                      |

- **Where the knob is.**
  - In the WebUI, the knob is the `[[E] GUI]` control: a tinted box with
    the style's initial nested in the view switch's **GUI** choice, in
    front of the label, which
    opens the GUI style menu
    ([Executive-Turn-Summary.md → ETS-AREQ2](Executive-Turn-Summary.md#ets-areq2-the-e-gui-control)).
    It replaces the level glyph of the operator's 2026-11-21 amendment ("I
    think the verbosity picker can be shown as a popup menu that can be
    opened by clicking at appropriate control/symbol within the GUI
    choice."), whose rules otherwise stand: the menu on the shared popup
    surface, **Save as default**, `⌥V` / `Alt+V` cycling, a click on "GUI"
    switching views, a choice from another view switching to GUI, and full
    keyboard use. There is no separate control.
  - In the TUI, the knob is the `gui-style` picker of the Agent Activity
    view's status row, at the end of its left group, with
    `keys:pick-gui-style` and `keys:cycle-gui-style`
    ([Executive-Turn-Summary.md → ETS-AREQ17](Executive-Turn-Summary.md#ets-areq17-a-gui-style-picker-in-the-agent-harbor-tuis-status-row)).
- **Each style is configurable.** The table of this section is the default
  of each style; the user overrides it in their personal configuration
  (ETS-AREQ15, ETS-AREQ16), and the rules of AFP-AREQ1 and AFP-AREQ3 that
  keep everything reachable cannot be overridden.
- **Scope of a change.** The style is the user's setting
  (`ui.activity.style`; ETS-AREQ3). A
  change made with the knob applies to the current session view until it is
  closed, unless the user saves it. The user's style rules (ETS-AREQ14) apply
  between that choice and the saved style.
- **Keeping the reader's place.** Changing the style keeps the row at the top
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
- both a style knob (AFP-AREQ4) and a full view: the Full style, or the
  LLM view;
- a reduced-motion mode.

## AFP-AREQ6: Recorded sessions are the test data

The rules are tested against the recordings of real sessions that the
Storybook stand-ins replay
([WebUI-Testing-Architecture.md → WTA-AREQ13](WebUI-Testing-Architecture.md)):

- for each recording and each level, a snapshot of the rows;
- a test of AFP-AREQ1's completeness.

A scenario that exercises one rule (a long run of reads, a failure inside a run
of commands, a gap) is added under `tests/scenarios/webui-state/`.

## AFP-AREQ7: A pipeline reads as a shell line; its stages and pipes expand

☐ Proposed (operator, 2026-11-23, verbatim): "pipeline commands should be
first displayed in the way that the current feed displays them (as a single
line mimicing how a shell command might look, with syntax highlighting,
color coding of successful/failed/not-executed and still running commands,
with the byte counters displayed after the pipes, etc - it's all in the
spec, right?). I expand the details about a particular command by clicking
on it. Clicking the byte counter expands the bytes that have flown through
the pipe. if they are text only, they expand as text. If they are binary,
they expand as a hex dump plus text column."

- **At rest.** A shell pipeline or chain (`|`, `&&`, `||`, `;`) is one line
  that reads as the shell would, each stage's command colored by its status
  (`ok`, `exit N`, `skipped`, `running`, with the status also as text on
  hover and to screen readers), the operators between them, and the bytes
  that went through each pipe between doubled pipe characters, as the TUI
  draws them: `cargo test 2>&1 |1.2K| grep FAIL |48| head -5`
  ([Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md), Pipeline Byte
  Indicators). The line wraps at operators, never inside a word.
- **A stage is a button.** Clicking a stage's command opens, under the line,
  that stage's details: its argv, working directory, status and exit code,
  start, end and duration, the bytes it wrote to stdout and stderr, and its
  own output (stderr marked), clamped as outputs are (AFP-AREQ5, AFP-AREQ8).
  Clicking it again closes them. Several stages can be open at once, in
  pipeline order.
- **A byte counter is a button.** Clicking `|1.2K|` opens, under the line,
  the bytes that flowed through that pipe, from the recorder's per-step
  byte ranges (`REC_PIPELINE_*`,
  [ah-agent-record.md](ah-agent-record.md)):
  - as text with line numbers when they are valid UTF-8 with no NUL and
    few other control bytes (under 1%, default);
  - otherwise as a hex dump: an offset column, 16 bytes per row in hex, and
    a text column with `.` for unprintable bytes;
  - the first 64 KiB, then **Load more** and **Download** (default limits).
- **What is not recorded is not invented.** Without per-stage records (an
  agent run without the command-trace shim), the stages are parsed from the
  command and are not buttons, no byte counters are drawn, and one quiet
  line says `stage results not recorded`, as the prototype's FST-28 says.
  The per-stage records come from the `tool_result`'s `pipeline_stages`, which
  the command tracer fills ([Command-Execution-Tracing.md CET-AREQ2 – CET-AREQ7](Command-Execution-Tracing.md#pipeline-byte-counts),
  proposed 2026-11-24; nothing fills it yet, so every pipeline is drawn from
  its parsed stages today).
- **Keyboard.** The stages and counters are in the tab order; Enter or
  Space toggles; Escape closes the panel that holds focus.
- _Observed by:_ a component test over a synthetic four-stage pipeline with
  a failing middle stage: the line reads as the command with three counters,
  a click on the second stage shows its exit code, a click on a counter of a
  text pipe shows text with line numbers and on a binary pipe a hex dump
  with a text column; a test over a recording with no pipeline records that
  no counter is drawn.

## AFP-AREQ8: Line numbers, collapsed and expanded, so expanding moves nothing

☐ Proposed (operator, 2026-11-23, verbatim): "Care should be taken to
ensure that expanding an event doesn't move its text around - right now it
moves because line numbers are displayed when expanded and they are not
displayed when not expanded. I suggest displaying them in both modes."

- **Always numbered.** Outputs, file contents, pipe text (AFP-AREQ7) and
  diffs show a line-number gutter whether they are clamped or open. A diff
  numbers by the file's lines, old and new.
- **The gutter is sized for the whole text.** Its width is set from the
  largest line number of the full text, not of the shown lines, so opening
  `… +N lines` does not widen the gutter and shift the text sideways.
- **Opening adds below.** A clamped text shows its first lines and the
  `… +N lines` line; opening replaces that line with the rest, so every line
  already shown stays where it was. A clamp that shows the head and the
  tail numbers the tail with its real numbers (`… lines 6–118 …` between),
  and opening fills the gap without moving the head. The feed keeps the
  reader's place as AFP-AREQ4 does.
- **Copying excludes the gutter.** Selecting and copying text never copies
  the numbers.
- _Observed by:_ a component test that opening a clamped 120-line output
  leaves the first shown line's bounding box (left and top) unchanged and
  the gutter's width unchanged; a test that copied text has no numbers.
