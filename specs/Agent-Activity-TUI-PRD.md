<!-- cspell:words does't Noto Cascadia Menlo Iosevka -->

# Agent Activity TUI PRD — Product Requirements and UI Specification

## Summary

The Agent Activity TUI provides a terminal-first interface for monitoring and interacting with AI agent execution in real-time. Built with **Ratatui**, it displays agent thoughts, tool calls, file edits, terminal output, and status updates using a unified activity stream design. The interface supports both live agent monitoring during execution and post-facto review of completed sessions.

The TUI leverages the same **Ratatui** ecosystem as the main dashboard:

- **ratatui**: Core TUI framework for rendering and layout
- **tui-textarea**: Advanced multi-line text editing with cursor management
- **tui-input**: Single-line input for modals and forms
- **crossterm**: Cross-platform terminal manipulation and event handling

See [`TUI-PRD.md`](TUI-PRD.md) for the main dashboard design, [`ah-agent-record.md`](ah-agent-record.md) for the SessionViewer UI, and [`TUI-Color-Theme.md`](TUI-Color-Theme.md) for the shared color theme and semantic definitions. The choice of UI (SessionViewer vs Agent Activity TUI vs json-normalized) does **not** change how recording works: `ah agent record` always captures stdout/stderr plus shim streams; UIs simply notify the recorder about snapshots and forward shim data.

Both kinds of TUI window show this view as their centre: the **pinned
window** of one session (`ah <agent>`) and the **manager window** of all
sessions (`ah tui`); [TUI-PRD.md → Window Kinds](TUI-PRD.md#window-kinds-pinned-and-manager)
owns the windows, and this document owns the session column they share
([The Session Column](#the-session-column)).

> **Presentation (2026-11-19).** The Agent Activity view hides, coalesces and
> merges events, and offers a verbosity knob, by the rules it shares with the
> WebUI's GUI view: [Activity-Feed-Presentation.md](Activity-Feed-Presentation.md).
> Since 2026-11-23 the knob is the four GUI styles, and Executive renders a
> turn's executive summary as text
> ([Executive-Turn-Summary.md → ETS-AREQ13](Executive-Turn-Summary.md#ets-areq13-executive-in-the-tui)).

## Implementation Notes

The Agent Activity TUI has two runtime implementations:

- **PTY Passthrough** (`session_viewer_model.rs`): Used for live agent sessions. The agent's terminal output is mirrored directly via PTY passthrough, providing a live terminal experience. This is the primary path for all interactive agent monitoring in the dashboard.
- **Structured Activity Cards** (`agent_session_model.rs`): Used for recorded/mock sessions and the normalized output mode. Displays the structured timeline view described below with thought cards, tool call cards, file edit cards, etc.

The PTY passthrough mode is simpler but provides the native terminal experience users expect when interacting with live agents. The structured activity card view is used for post-facto review and when ACP protocol events provide structured data.

**Fork support**: The `agent_session_model.rs` includes fork point tracking and instructions card positioning infrastructure, but full fork-and-replay functionality (creating a new session branch from a historical point) is not yet connected to the backend. The UI elements (fork tooltips, instructions card positioning) are implemented.

## Fidelity Requirements

Authoritative requirements, operator request R19 (2026-11-05), `[status:proposed]`
until a human confirms the wording. The full text, the per-state design tables
and the checklist format are in [Activity-View-Fidelity.md](Activity-View-Fidelity.md).
They bind this view as follows:

- **AFID-AREQ1 (preservation).** At every moment, the Agent Activity view carries
  every fact the agent's native TUI shows at that moment: header (model, plan,
  cwd), user prompt, thinking, status line (elapsed, tokens), tool calls,
  outputs, diffs, sub-agents, questions, permission prompts, errors, compaction,
  plan, todos, cost/context, idle.
- **AFID-AREQ2 (power-user posture).** Full tool arguments for every tool, full
  output behind the card's expand control and the Output Inspection Modal, exact
  durations and token counts. Compact first, complete one gesture away.
- **AFID-AREQ3 (no silent drops).** Items that do not fit the viewport show an
  "N more above/below" marker; the composer must not displace the
  timeline until nothing is left to show. Truncated lines wrap or carry an
  expand marker.
- **AFID-AREQ4 (order and attribution).** Native order; user prompts stay in the
  timeline; the final reply is an assistant reply, not a THOUGHT; sub-agent
  events appear under their sub-agent; a tool result sits in its call's card.
- **AFID-AREQ5 (goldens assert preservation).** Every golden under
  `crates/ah-tui/tests/__goldens__/` and `agent_session/` that corresponds to a
  native state is paired with a checklist; matching the last accepted output is
  not a pass; missing goldens fail in CI.
- **AFID-AREQ6 (coverage).** Each native state has a scenario for each supported
  agent or a dated waiver in the coverage table.
- **AFID-AREQ7 (truthful indicators).** Card timestamps come from event times;
  unknown context or cost is shown as unknown; a finished command is not
  `RUNNING`.

## The Session Column

The Agent Activity view is the **session column**: the centre of both kinds of
TUI window ([TUI-PRD.md → Window Kinds](TUI-PRD.md#window-kinds-pinned-and-manager),
TWK-AREQ1). It is the pinned window's whole width under its title bar and the
manager window's centre between its sidebars, drawn by the same code at both
widths. Top to bottom (120x40, a pinned window, while the agent works and a
question waits):

```text
 ◉ Fix the failing permissions test  ∙  demo-project  ∙  claude       1m 12s   ◨   <- title bar (TWK-AREQ3)
  Question  claude  Where should the changelog entry go?                    ▸      <- question row (AAT-AREQ9)
  Fix the failing permissions test and add a changelog entry      you 14:20       <- the pin (AAT-AREQ10)

  I'll start with the failing test and the sandbox's mode table.          14:21    <- prose, time right
  ◆ Read src/interpose.rs                                             40 lines ▸   <- calls (AAT-AREQ7)
  ✕ Ran cargo test -p interpose | ~1.2 KB grep FAIL            exit 1  0:42 ▾   <- an open row
                                                                                   <- one empty row
      test interpose::mode ... FAILED                                              <- its well (AAT-AREQ2)
    ! thread 'mode' panicked at src/interpose.rs:44
                                                                                   <- one empty row
  ◆ Asked you Where should the changelog entry go?                     open ▸

                                                                                   <- dock padding row
  ⡐ Running cargo test --workspace   test sandbox::paths ... ok              12s   <- the dock (AAT-AREQ11)
  ◆ Watching cargo test output                                               12s
                                                                                   <- dock padding row
  › Describe the next step                                             ⏎ Send     <- the composer (AAT-AREQ12)
 ? All shortcuts  ◉ 1  Alt+] Next in inbox      TUI  LLM       sonnet  $0.42  31% ctx  <- status bar (SVSB)
```

(The arrows and their notes are not drawn. The well, the dock and the composer
are bands of their own surfaces; the composer and the dock read as one unit.)

### Requirements

Operator, 2026-12-05: "rework the current design and aim for something that
uses less borders, more background colors as logic separators of
cards/content. We should follow the principle of having collapsed, but
expandable event details like in the WebUI version." On the round-4 design,
2026-12-09: "OK, the current TUI design is a good enough starting point, so
let's make it official." The design's rationale and its mockups are
[TUI-Activity-Design-Directions.md §23–§29](Design-System/TUI-Activity-Design-Directions.md#23-round-4-what-changed)
and the Storybook `TUI/Design Directions 4` stories; the requirements are the
ones below.

<a id="aat-areq1-cards-are-bands-of-background-colour-not-boxes"></a>

#### AAT-AREQ1: Retired

Replaced by AAT-AREQ7 (the feed's rows) and AAT-AREQ8 (surfaces). The ID is
not reused.

<a id="aat-areq2-details-are-collapsed-and-open-in-place"></a>

#### AAT-AREQ2: Details are collapsed and open in place, as in the WebUI

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

The view follows the WebUI feed's presentation rules
([Activity-Feed-Presentation.md](Activity-Feed-Presentation.md)): the same
four styles (AFP-AREQ4) and the same two-step disclosure (AFP-AREQ1: **rest**,
then **open**).

- At rest an item is its row (AAT-AREQ7) and at most the style's clamp of
  body lines, ending in `... +N lines` (AFP-AREQ5); a coalesced group shows its
  one summary row. A row with more to show ends in a chevron at the right
  edge, in the meta ink: `▸` closed, `▾` open; a row with nothing more to show
  has none.
- `Enter` or `Space` on the selected row, or a click on it, opens it in place
  (its full output, text, diff, a group's members, a pipeline's stages);
  `Escape` or `Enter` again closes it (`Escape` on a closed row leaves the
  view). `Tab` moves between the feed and the composer; the rows
  have no controls of their own to tab through, except an open pipeline's
  stages and counters (AAT-AREQ16).
- **The well.** An opened row keeps its row; under it come one empty row, the
  well, and one empty row before the next item. The well is a band of the
  inset surface (`color:code_bg`), indented by the column's margin plus two
  cells on both sides, with one padding row above and one below its lines.
  It appears at once (no unrolling); its surface starts at the hover tint and
  eases to the inset surface over 400 ms (at once with `ui.motion = reduced`).
- Which items fit and where each row sits is decided with every item at
  rest; an open item's extra rows push the items after it down (they may
  leave the screen), so nothing above it moves. Opening moves no text that
  was already on screen (AFP-AREQ8): the row and the rest lines keep their
  rows.
- Inside a well: terminal output and code keep a line-number gutter (muted,
  right-aligned, two columns from the text); stderr lines are marked by a
  `!` in the gutter as well as by colour; a code block's language and copy
  hint are on its first row in `color:code_header_bg`. A file read in
  `cat -n` form (Claude Code's `Read`, `1→text` or `1<tab>text`) keeps its
  numbers in that gutter; tabs become spaces. A tool's well shows what the
  native client shows of its input before its output: a written file's lines
  (`Write`), an edit's removed and added text (`Edit`), a sub-agent's whole
  task (Claude Code's `Task`, Codex's `spawn_agent`).
- **Text wraps at the well's or the column's width.** A line longer than the
  room continues on the next row, broken after a space where one fits,
  indented as far as its own indentation, list marker or gutter. A message's
  Markdown paragraph is one line (a single line break inside it is a space,
  as the WebUI renders it); blank lines, headings, list items, quotes, tables
  and code keep their lines. Only a call row's subject (a path, a long
  argument) is cut with `...`; a command wraps (AAT-AREQ16).
- The style knob (the four styles) sets the defaults everywhere at once;
  opening an item is local and outlives a style change.
- _Observed by:_ TestBackend tests of rest and open for each row kind; the
  AFP-AREQ8 no-move check on the open; a cell check of the well's geometry
  (the empty rows, the padding rows, equal left and right insets); and the
  Storybook parity stories (WTA-AREQ15).

<a id="aat-areq3-two-card-styles-the-same-information"></a>

#### AAT-AREQ3: Retired

The column has one style (AAT-AREQ7, AAT-AREQ8). `[tui] activity-card-style`
and `ah agent replay --card-style` are not read; `ah config` reports the key
as obsolete. The ID is not reused.

<a id="aat-areq4-the-activity-view-shows-what-the-native-client-shows"></a>

#### AAT-AREQ4: The Activity view shows what the native client shows

`[status:proposed]`

Operator, 2026-12-05: "Care should be taken to prove that our design matches
what the original client puts on screen information-wise."

- For a recorded session, every fact the native client put on its screen is
  in the Activity view with every card open at the Everything style, unless
  it is listed below with the reason it is left out.
- The facts are drawn from the session's own events, one or more per event:
  the user's prompt; the agent's message; a tool's primary argument (the
  command, the pattern, the URL or query, a path's file name, a sub-agent
  task's description; else its first text argument, else its name); the
  first line of its outcome (the
  agent's framing of a command's output skipped); a file read, edited or
  written (its file name) and an edit's description; a diff's first added
  line; each plan entry; an error; a question and each of its options; a
  sub-agent's inner event's facts. A fact counts as on the native screen
  when the native client's terminal (every line the replay holds,
  scrollback and screen) contains it, compared without case, whitespace and
  punctuation, by its first 40 characters; a fact of 4 to 7 such characters
  (a file name) counts only as a whole token of the raw screen; shorter
  facts are not compared. Facts the native screen does not show are
  reported and not required. The native client's own chrome (spinners,
  status lines, key hints) is never a fact, as no event states it. What the
  native screen shows without an event stating it is outside this proof.
- Every kind of session event the recording holds is covered: a kind a
  native client draws as text (`user_input`, `thought`, `agent_message`,
  `tool_use`, `tool_result`, `file_edit`, `file_read`, `file_write`, `diff`,
  `plan`, `agent_question`, `error`, `sub_agent`) yields at least one fact,
  and every other kind is listed here as not drawn, with why:
  - `log`: the recorder's and importer's diagnostics and the importer's raw
    transcript records; their content reaches the screen through the typed
    events.
  - `llm_request`, `llm_usage`, `llm_traffic`: the LLM proxy's capture,
    token accounting and captured request and response bodies.
  - `orchestration`: Agent Harbor's own session metadata (agent, model,
    monitoring profile).
  - `session_activity_observation`: Agent Harbor's activity heartbeat.
  - `session_resumed`, `session_awaiting_input`,
    `session_awaiting_input_kind`: Agent Harbor's lifecycle records.
  - `agent_session_report`: the agent's native session id, reported to
    Agent Harbor.

  A kind in neither list, or a drawn kind that yields no fact, fails the
  proof. The report lists every fact (its event kind, text, and whether
  each screen shows it) and the per-kind counts. A user turn both screens
  leave out because it is the harness's own (AAT-AREQ5) is reported as
  `hidden_by_both`, not as a gap.

- The reverse direction: every line the native client drew over the whole
  recording (its screen after each output record, and its scrollback at the
  end; each distinct line once, a line that only starts a longer one left
  out) is either its own chrome, shown in the Activity view (compared like
  a fact, without a leading line number or a trailing timer such as `· 8s`), or
  listed below as shown in our own words; a line is compared without
  Codex's verb before a command it ran (`• Ran cmd`), which the card's
  label says. Any other line fails the proof;
  the report gives the share of content lines shown and lists the chrome,
  the reworded and the missing lines. Lines of fewer than 8 letters and
  digits are not compared. The chrome:
  - the clients' start banners (Claude Code's logo, version, plan and
    working directory; Codex's box with its model, directory and
    permissions), Codex's start tip and its model-metadata warning;
  - spinners, timers and key hints (`Working (5s • esc to interrupt)`,
    `✻ Imagining… (5s · ↓ 154 tokens)`, `Thought for 3s`,
    `Cogitated for 32s`, `ctrl+o to expand`,
    `Waiting for 1 background agent to finish`);
  - the clients' mode line
    (`⏵⏵ bypass permissions on (shift+tab to cycle)`), shortcut hint, tips
    and shutdown notice, and Claude Code's
    background-agent tray (`◯ general-purpose  <task>  12s · ↓ 630 tokens`);
  - the composers and their status lines and menus
    (`› Ask Codex to do anything`, the model and session line, Claude Code's
    slash-command
    menu, Codex's queued-input hint), rules between turns;
  - the farewell on exit (`Resume this session with:`, `codex resume …`,
    `Token usage: …`).
- Shown in our own words (listed):
  - Codex lists a `cat FILE` it ran as `Explored · Read FILE`; the card
    shows the command (`$ cat FILE`) and its output.
  - Claude Code names the Edit tool `Update` and the Task tool `Agent`; the
    card names the tool as its event does (`RAN Edit`, `RAN Task`) with the
    same subject.
  - Claude Code's own count of what a tool did (`Wrote 13 lines to …`,
    `Added 7 lines`, `Read 1 file`, `Searched for 1 pattern`); the card shows
    the tool's input and result themselves.
  - Codex names a spawned agent's model
    (`Spawned <id> (gpt-5.1-codex medium)`); the recording carries the
    agent's id and nickname, which the
    card shows (`Spawned <id> (Darwin)`).
- Listed omissions (none today).
- _Observed by:_ the parity proof of `tests/e2e-tests/acp-client-runs-scenario`
  (`tui_capture.rs`, `parity_report`;
  `scripts/capture-tui-stories.sh --parity`) on the session-format parity recordings, which fails naming
  each unlisted omission or missing native line and writes the report
  (facts both ways, per-kind counts, the native lines' coverage) for the TUI
  stories.

<a id="aat-areq5-what-the-timeline-shows"></a>

#### AAT-AREQ5: What the timeline shows

`[status:proposed]`

Operator review of the TUI stories, 2026-12-07: lifecycle records rendered
as THOUGHT cards, and harness-internal inputs shown as the user's cards.

- The timeline draws the session's content, not Agent Harbor's bookkeeping:
  a session awaiting input (and the kind of wait), a session resumed and the
  activity heartbeat are no row (no native client draws them; the dock and
  the status row say whether the session waits).
- What the agent's harness sends as the user's turn is shown as the native
  client shows it. Claude Code's own turns are hidden: a background task's
  `<task-notification>`, the
  `[Your previous response had no visible output…]` nudge, a local
  command's `<local-command-caveat>` and
  `<local-command-stdout>`, a `<system-reminder>`. A slash command
  (`<command-name>/exit</command-name>…`) is the user's message as typed:
  `/exit`.
- A background task's notification is shown under its task, as Claude Code
  shows `Agent "…" finished`: the line ends the task's card body.
- A sub-agent's task, which a recording also carries as the sub-agent's
  first user turn, is shown on the tool that gave it (its body), not as the
  user's message.
- The recorder's own acknowledgement of a tool it snapshots
  (`protocol tool result accepted for snapshot`) is no output; a Codex
  `spawn_agent`'s reply
  reads as Codex shows it, `Spawned <id> (<nickname>)`.
- _Observed by:_ the tests of `crates/ah-tui/tests/agent_activity_bands.rs`
  (the harness turns, the spawned agent, the lifecycle records, the gutter,
  the wrapping), and the parity proof of AAT-AREQ4, which reports the hidden
  turns as `hidden_by_both`.

<a id="aat-areq6"></a>

#### AAT-AREQ6: The column's regions, and nothing under the composer

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- The column is, top to bottom: the question rows (AAT-AREQ9), the pin
  (AAT-AREQ10), the feed (AAT-AREQ7), the dock (AAT-AREQ11) and the composer
  (AAT-AREQ12). The window's status bar
  ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md)) is the row
  under it; the column ends at the composer.
- The WebUI Instructions Card's bottom row has no TUI counterpart: its view
  switch is the status bar's centre (SVSB-AREQ21), its indicator chips are the
  status bar's right group, the focus's hints its left group (SVSB-AREQ14),
  and its Go and Stop are the composer's button (AAT-AREQ12).
- No timeline is drawn above the feed: neither window has an activity strip
  or tide strip (the WebUI's TDP-AREQ7 strip has no TUI counterpart).
- The feed is bottom-anchored. It ends one blank row above the dock, and gives
  up the rows the question rows, the pin, the dock and the composer take;
  opened question forms grow over it (AAT-AREQ9).
- Every element of the WebUI's task details page that the session column
  shows has its counterpart here, per the map in
  [TUI-PRD.md → TWK-AREQ5](TUI-PRD.md#twk-areq5).
- _Observed by:_ TestBackend goldens of the column at 120x40 and 160x48 in the
  states `start`, `composer grown`, `question`, `dock several`, `pinned`,
  `open` and `end`, asserting each region's rows; and the Storybook parity
  stories (WTA-AREQ15).

<a id="aat-areq7"></a>

#### AAT-AREQ7: The feed is a calm log: prose, and one row per call

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- **Agent prose** has no mark: its Markdown, with the time `HH:MM` at the
  right of its first row (and the model's name before the time on the first
  message of a run by that model), in the meta ink.
- **The user's message** is a band in the user's tint (AAT-AREQ8) holding what
  was typed or said, with the author and time at the right of its first row:
  `you` for the user at the keyboard, whatever name a recording gives them;
  a teammate's name in a collaborative session (in the format the
  configuration sets), its band in the teammate tint. Until the server
  acknowledges a sent message (optimistic UI), its time reads `sending`.
- **A call** is one row: `◆ Verb subject  meta ▸` (the meta at the right edge). The bullet `◆` is in the
  kind's colour (AAT-AREQ13), `✕` in the failure colour when the call failed.
  The verb, in the past tense and bold in the text colour, names the kind in
  words (`Read`, `Searched`, `Fetched`, `Wrote`, `Edited`, `Deleted`, `Ran`,
  `Dispatched`, `Thought`, `Watched`, `Asked you`), so no rung of the fallback
  ladder needs colour to tell kinds apart. The subject is in secondary text: a
  path underlined as a link ([Clickable-Identifiers.md](Clickable-Identifiers.md)),
  a pattern, a URL or query, a sub-agent task's description, the first line of
  a thought; a command as AAT-AREQ16 draws it. The right column holds the
  meta (a size, a line count, `+A −D`, a duration, `exit N`) and the chevron
  (AAT-AREQ2).
- **A failure** says so in words: `exit N` in the failure colour, bold, in the
  right column, and the first stderr line on the row under the call after
  `!`, in secondary text.
- **Calls follow one another** as consecutive rows, with no surface, frame or
  guide line around a run of them. One blank row separates every other pair
  of items (prose, a message, a run of calls, a question row, the turn's end).
- **The turn's end** is one row: `✓ Done ∙ 1m 12s ∙ N tools ∙ +A −D`.
- **The right column is dimmer.** Times, counts, `+A −D`, chevrons and states
  on the right are in the meta ink: 80 % of the secondary text's contrast with
  the surface, never under 4.6:1. `exit N` keeps the failure colour.
- **Selection.** The selected row is on the hover tint across the column with
  `›` in its first cell; nothing else marks it (no border, no left bar, no
  inverse label). `y` copies the selected item; the right-click menu offers
  the same.
- **Landing.** A call that finishes leaves the dock and lands in the feed as
  its row, whose background starts at the hover tint and fades to the page
  over 400 ms (none with `ui.motion = reduced`). Nothing changes size.
- _Observed by:_ TestBackend goldens of every row kind, at rest and selected,
  whose cells are checked: the bullet's glyph and colour, the verb bold, the
  right column in the meta ink; a contrast test of the meta ink in every GUI
  theme; and the parity proof of AAT-AREQ4, which still finds every fact.

<a id="aat-areq8"></a>

#### AAT-AREQ8: Surfaces are plain, symmetric bands

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- Every surface in the column, the sidebars and the TUI menu (a question row,
  the pin, a user's message, a well, the dock, the composer, a sidebar's
  selected row) is a plain band: it spans the column less one cell on each
  side, keeps two cells of padding inside on each side, and has square ends.
  Nothing in them is a box-drawing border, a rounded corner, a half-cell cap
  or a left bar.
- The title bar, the manager's top bar and the status bar are full-width
  bands of the chrome surface, with no outer border.
- Borders stay only where an overlay must separate from what is under it:
  modals and popups (the Output Inspection Modal, the help modal, the share
  popup, the status row's popups) keep a thin `color:border` line. The TUI
  menu has none (SVSB-AREQ21).
- Where a rung of the fallback ladder has no surfaces (AAT-AREQ15), the blank
  rows and `›` separate what the surfaces did.
- _Observed by:_ a cell check over the goldens and the casts: every band's
  left and right margins are equal and so are its paddings; no box-drawing or
  block-element character is drawn outside a modal and the waterline.

<a id="aat-areq9"></a>

#### AAT-AREQ9: Questions are rows at the top of the column

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

The terminal counterpart of the WebUI's question strip
([WebUI-Task-Details-Page.md → TDP-AREQ22](WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).

- Each open question of the shown session is one row on the waiting tint at
  the very top of the column, in the inbox's order: the label `Question`
  (`Notice` for an information request) in the waiting ink (reverse video
  without colour), who asks, the question's title in the heading weight, and
  `▸` (`▾` when open). A question the agent blocked its own turn on (a
  synchronous `agentQuestion`, [Agent-Question-Automation.md](Agent-Question-Automation.md))
  is a row like the others; its label reads `Question ∙ agent stopped`.
- At most three rows. With more, the first row reads `Questions 1–3 of N`
  with `‹` and `›` that page by three.
- A click, or `Enter` on the selected row, opens it in place: its row stays
  and its form grows down over the pin and the feed, which do not move, and
  stops above the dock. The form carries everything the native question
  screen shows (AFID-AREQ1): the question, every option numbered with its
  description and preview, the recommended option, single or multiple
  choice, the free-text field, "or write another answer in the composer",
  and a `⏎ Send` button. `1`–`9` pick, `Esc` or the row again closes it.
- Sent, the row goes, and the answer lands in the feed as the user's message.
  The feed keeps an `◆ Asked you <question>` row (the bullet in the waiting
  colour) where the question was asked, its right column `open` or
  `answered`.
- While a question is open and nothing runs, the dock reads
  `◉ Waiting for you ∙ N questions, at the top` (AAT-AREQ11).
- _Observed by:_ TestBackend tests that a question row is at row 0 of the
  column, that opening it moves no feed cell, that `1` picks the first option
  and that sending removes the row and adds the user's message and the
  `answered` state; the `question` and `answer form` parity stories.

<a id="aat-areq10"></a>

#### AAT-AREQ10: The message being answered is pinned under the questions

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

The terminal counterpart of the WebUI's sticky user message
([activity-feed-gui.md FST-B-30](Design-System/WebUI/activity-feed-gui.md)).

- While the first row of the latest user message is above the top of the
  feed, that message is one row under the question rows: its text on one
  line in the user's tint (reverse video where the theme has no tint), cut
  with `...`, with its author and time at the right. A click on it scrolls the
  feed to the message.
- While the message itself is visible at the top, no copy is shown.
- The pin takes the feed's first row; the feed is bottom-anchored, so nothing
  visible moves when it appears or goes.
- _Observed by:_ a TestBackend test that scrolls a long turn: the pin appears
  once the message's first row leaves the top, shows nothing while it is
  visible, and a click on it scrolls the message into view.

<a id="aat-areq11"></a>

#### AAT-AREQ11: The dock shows what runs now

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- **Place.** A raised band directly on top of the composer, with no gap: the
  two read as one unit. The feed ends one blank row above it.
- **Height.** While anything runs (a call, the thought, a background command,
  a monitor, the agent writing) or the session waits for the user, the dock
  is its lines plus one padding row of the band above and one below. At rest
  (`◦ Ready` before the first prompt, `✓ Turn complete ∙ your turn` after a
  turn) it is its one line, unpadded. Its height changes only when the number
  of running things does, or between rest and running.
- **Lines.** One line per running thing, in start order: the swell
  (AAT-AREQ14), the activity in the present tense (`Running`, `Reading`,
  `Writing`, `Editing`, `Thinking`; a monitor `Watching` with a static `◆`
  instead of the swell), the subject in secondary text, its latest output
  line, and its seconds at the right. A running command's line ends with
  `Stop`, which stops that command (the WebUI's stop button; `keys:stop`
  stops the turn). At most four lines; past that the fourth reads `+N more`.
- **When nothing runs** the dock is one line of the session's state: `◦ Ready`,
  `⠤ Writing ∙ N tokens`, `◉ Waiting for you ∙ N questions, at the top`,
  `✓ Turn complete ∙ your turn`. The turn's totals are the feed's `Done` row
  and are not repeated.
- **Hidden monitors.** Monitors that run in every session are not listed:
  `[tui]` `dock.hidden_monitors`, a list of command prefixes, by default
  `ah agent monitor` ([Agent-Notification-Channel.md](Agent-Notification-Channel.md)).
- **Forking.** When the composer moves up into the feed to pick a fork point
  (below), the dock stays at the bottom of the column.
- _Observed by:_ TestBackend tests that drive a scenario with a background
  command and a monitor: the dock goes from one line to two and back, with
  the padding rows exactly while something runs, no gap above the composer,
  and the `ah agent monitor` line absent; a test that a fifth running thing
  shows `+2 more` on the fourth line.

<a id="aat-areq12"></a>

#### AAT-AREQ12: The composer wraps, grows upwards and holds the send button

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- The composer is a band under the dock with one padding row above and one
  below its lines, `›` its prompt. Its lines wrap and it grows upwards with
  its bottom edge fixed, to the cap of
  [Design-System.md → Composers wrap and grow upwards](Design-System/Design-System.md#ds-composer-grow)
  (half the terminal's rows), then scrolls inside itself.
- Its send button is inside it, at the right of its last line: `⏎ Send`
  (`Send` in ASCII), and `Stop` while the agent works and the composer is
  empty. `Enter` sends; `Shift+Enter` adds a line, which the status bar's
  hint says while the user types; no "Enter send" hint is shown anywhere.
- Its cursor does not blink.
- It is the Task Entry component in its session form
  ([Task-Entry-TUI-PRD.md](Task-Entry-TUI-PRD.md)) for editing, history and
  completion; `keys:show-launch-options` opens the launch options.
- _Observed by:_ the Design-System TestBackend test (a line three times the
  width wraps, the bottom row stays, sending shrinks it back); a cell test
  that `⏎ Send` sits on the composer's last line and turns to `Stop` after a
  send; a test that no frame in a scenario's capture carries SGR 5 or a
  blinking cursor style.

<a id="aat-areq13"></a>

#### AAT-AREQ13: The glyph vocabulary

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

This table is authoritative: Agent Harbor draws no other non-ASCII glyph in
its windows' chrome, column and sidebars (the agent's own text and its
native TUI are drawn as they are). The Storybook `GlyphTable` story is
generated from it (`design/vocabulary4.json`, which a test compares with this
table).

| Glyph       | Name            | Meaning                                                             | ASCII form                    | Missing from (checked)                         |
| :---------- | :-------------- | :------------------------------------------------------------------ | :---------------------------- | :--------------------------------------------- |
| `⡐⠌⠊⠑⠡⢂⢄⡠`  | the swell       | something runs now: two dots ride a wave across one braille cell    | `_ . - ' ' - . _` (per frame) | Liberation Mono                                |
| `⠤`         | level water     | something runs, motion reduced; working, outside the dock           | `-`                           | Liberation Mono                                |
| `◉`         | waiting         | the session waits for the user                                      | `@`                           | Liberation Mono                                |
| `◦`         | idle            | nothing runs and nothing waits                                      | `o`                           |                                                |
| `✓`         | done            | a turn or step finished                                             | `v`                           | Liberation Mono, Noto Sans Mono                |
| `✕`         | failed          | a call failed (non-zero exit, error)                                | `x`                           | Cascadia Mono, Liberation Mono, Noto Sans Mono |
| `◆`         | bullet          | a call, thought, monitor or question, in its kind's colour          | `*`                           | Liberation Mono                                |
| `›`         | prompt, pointer | the composer's prompt; the selected row; a crumb separator          | `>`                           |                                                |
| `▸` / `▾`   | chevrons        | a row that opens: closed / open (the right column)                  | `>` / `v`                     | Liberation Mono                                |
| `‹` / `›`   | pager           | the previous / next page of question rows                           | `<` / `>`                     |                                                |
| `∙`         | separator       | between items of one line                                           | `.`                           |                                                |
| `▪` / `▫` | priority pips   | priority as lit pips of three                                       | `*` / `.`                     |                                                |
| `▐`         | half cell       | half a cell of the deliverables' waterline                          | a full cell                   |                                                |
| `−`         | minus           | lines removed                                                       | `-`                           |                                                |
| `⏎`         | enter           | the Enter key on the send button                                    | omitted                       | Liberation Mono, Noto Sans Mono                |
| `◧` / `◨`   | panel toggles   | the left (sessions) and right (details) sidebar buttons (TWK-AREQ7) | `[` / `]`                     | to be checked                                  |

- **Width.** Every glyph is East-Asian-width Neutral, except the bullet `◆`
  (Ambiguous). Under a CJK locale (`LC_CTYPE` naming `zh`, `ja` or `ko`), or
  with `[tui]` `ambiguous_wide = true`, the bullet takes its ASCII form so
  the grid holds.
- **Fonts.** Each glyph is in JetBrains Mono, DejaVu Sans Mono (and Menlo,
  derived from it), Cascadia Mono and Iosevka, unless the last column says
  otherwise; a terminal that draws block elements and braille itself needs no
  font. In ASCII a mark whose form is a letter (`o`, `v`, `x`) is bold in the
  text colour.
- **Kind colours.** The bullet's colour per kind, from the theme's status
  tokens: read, search and monitor `--status-active`; write and edit
  `--status-success`; delete `--status-warning`; run and a question
  `--status-waiting`; sub-agent and thought `--status-queued`; failed
  `--status-error`; done `--status-success`.
- A file's change in a sidebar is its letter, `A`, `M` or `D`, with `+A −D`.
- _Observed by:_ a test that every non-ASCII character in every golden and
  cast is in this table and none but `◆` is East-Asian Ambiguous; a test that
  `vocabulary4.json` and this table agree; a font-coverage check over the
  named fonts.

<a id="aat-areq14"></a>

#### AAT-AREQ14: Indicators move by colour, and only the dock moves its glyphs

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- **Nothing blinks or flashes.** No frame carries the blink attribute
  (SGR 5); the cursor is steady.
- **One moving glyph per running thing, only in the dock.** The title, the
  sidebars and the feed's marks are static. Every other change is a colour
  easing in place, never a change of size or symbol: a landing row, an
  opened well, the expiring TUI menu. Wells, menus and sidebars open at once.
- **Timing.** The base intervals below are scaled by `ui.motionSpeed` (×1.5,
  ×1, ×0.6) on a 20 ms grid. `ui.motion = reduced` keeps data and clocks and
  drops the movement: each indicator takes its Reduced form.

| Indicator       | What it tells                    | How it is drawn                                                                                           | Motion                                   | Reduced        |
| :-------------- | :------------------------------- | :-------------------------------------------------------------------------------------------------------- | :--------------------------------------- | :------------- |
| **Swell**       | this runs now                    | one braille cell in the working colour, first on its dock line                                            | 8 frames × 110 ms                        | `⠤`            |
| **State marks** | a session's or turn's state      | `◦` idle, `⠤` working (static outside the dock), `◉` waiting, `✓` done, `✕` failed; the shape alone tells | none                                     | same           |
| **Waiting**     | the session waits for the user   | the status bar's `◉ N` (the inbox)                                                                        | its colour eases toward the bar's, 2.4 s | steady         |
| **Landing**     | this just finished               | the landed row's background starts at the hover tint                                                      | fades to the page over 400 ms            | none           |
| **Dock**        | what runs now, and for how long  | AAT-AREQ11                                                                                                | the swell; the seconds tick              | seconds tick   |
| **Questions**   | the agent asked the user         | rows at the top of the column (AAT-AREQ9)                                                                 | none                                     | same           |
| **Pin**         | the message the feed answers     | one row in the user's tint under the questions (AAT-AREQ10)                                               | none                                     | same           |
| **TUI menu**    | where the TUI button switches to | SVSB-AREQ21                                                                                               | fades out in its last 400 ms             | closes at once |
| **Bullets**     | what a call does                 | `◆` in the kind's colour (`✕` failed); the verb names the kind                                            | none                                     | same           |
| **Chevrons**    | a row opens / is open            | `▸` / `▾` at the right edge, in the meta ink                                                              | none                                     | same           |
| **Waterline**   | bounded progress (deliverables)  | a bar of background cells with a half-cell step (`▐` in the track's colour over the fill)                 | grows with the value                     | same           |

- **The swell's frames** are two dots, the right one two steps behind the
  left, on the heights 3 2 1 0 0 1 2 3 of a braille cell (`⡐ ⠌ ⠊ ⠑ ⠡ ⢂ ⢄ ⡠`):
  a wave passing, not a rotation. Its ASCII form follows the left dot's
  height.
- _Observed by:_ a TestBackend test over a scenario's frames: the only cells
  whose glyph changes between frames with no new event are the dock's swell
  cells; no frame carries SGR 5; with `ui.motion = reduced` no glyph changes
  without an event.

<a id="aat-areq15"></a>

#### AAT-AREQ15: Every indicator at every rung of the fallback ladder

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

[TUI-Color-Theme.md → TCT-AREQ4](TUI-Color-Theme.md#tct-areq4-every-indicator-has-a-form-at-each-rung-of-the-fallback-ladder)
defines the rungs and how one is picked; each indicator is drawn at each rung
as follows:

| Indicator    | True colour (theme)                                          | 256 colours          | 16 colours (palette)                                                                                          | No colour                                                                 | ASCII                     |
| :----------- | :----------------------------------------------------------- | :------------------- | :------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------ | :------------------------ |
| Swell        | braille in the working colour                                | nearest cube colour  | ANSI 6 (dark) / 4 (light)                                                                                     | braille, bold                                                             | `_.-''-._`                |
| State marks  | `◦ ⠤ ◉ ✓ ✕` in the state colours                             | nearest cube colours | ANSI 6 / 3 / 2 / 1 (dark)                                                                                     | the shapes, `◉ ✓ ✕` bold                                                  | `o - @ v x`               |
| Waiting ease | colour toward the bar                                        | steady               | steady                                                                                                        | steady, bold                                                              | as its colour rung        |
| Bullets      | `◆` in the kind colours                                      | nearest cube colours | ANSI accents                                                                                                  | `◆` bold; the verb names the kind                                         | `*`                       |
| Chevrons     | `▸ ▾` in the meta ink                                        | nearest cube colour  | ANSI 7 dim (dark); default                                                                                    | `▸ ▾`                                                                     | `> v`                     |
| Right column | the meta ink                                                 | nearest cube colour  | ANSI 7 dim on the page                                                                                        | default                                                                   | as its colour rung        |
| Failure      | `✕` red, `exit 1` red bold                                   | the same, nearest    | ANSI 1                                                                                                        | `✕` and `exit 1` bold, the `!` line                                       | `x`                       |
| Surfaces     | square bands: raised, input, tints                           | nearest cube colours | ANSI 0 bands (dark); none                                                                                     | none: blank rows and `›` separate                                         | the same bands            |
| Selection    | hover tint and `›`                                           | the same, nearest    | `›` (bold)                                                                                                    | `›` (bold)                                                                | `>`                       |
| User's turn  | the user's tint                                              | the same, nearest    | ANSI 0 (dark); `›` (light)                                                                                    | `›` in column 2                                                           | `>`                       |
| Pin          | one row in the user's tint                                   | the same, nearest    | ANSI 0 (dark); reverse                                                                                        | reverse video                                                             | as its colour rung        |
| Question row | waiting tint, label in the waiting ink                       | the same, nearest    | ANSI 0, label ANSI 7 bold                                                                                     | label in reverse video                                                    | as its colour rung        |
| TUI button   | hover surface, bold                                          | the same, nearest    | reverse video                                                                                                 | reverse video                                                             | as its colour rung        |
| TUI menu     | the button's surface, the current item on a link tint        | the same, nearest    | ANSI 0; current reversed                                                                                      | current item reversed                                                     | as its colour rung        |
| Panel toggle | on: link colour bold on the hover surface; off: the meta ink | the same, nearest    | on: reverse video                                                                                             | on: reverse video                                                         | `[` `]`                   |
| Links        | underline, the link colour                                   | the same             | underline                                                                                                     | underline                                                                 | underline                 |
| Diff         | `+` and green rows                                           | the same, nearest    | `+` in ANSI 2                                                                                                 | `+` / `−` signs                                                           | `+` / `-`                 |
| Pipeline     | stage names in status colours; counts on a subtle band       | the same, nearest    | names ANSI 2 / 1, strings ANSI 5, counts on ANSI 0 with ANSI 7 (no band on a light palette, the count italic) | the words on the right, a stage not run italic, names bold, counts italic | the same, `...` for a cut |

- The 256-colour rung picks each cell's nearest cube colours, moving the
  foreground to the next nearest that keeps its contrast floor on the reduced
  background. The no-colour rung writes no colour SGR at all. With
  `ui.motion = reduced` every rung draws the static forms (`⠤` or `-`, no
  ease, no fades).
- _Observed by:_ TestBackend tests per rung over one scenario: the ASCII
  captures hold no non-ASCII character, the no-colour captures no colour SGR,
  the 256-colour captures no 24-bit colour, and no capture SGR 5; the
  Storybook `FallbackLadder` stories show the real output per rung beside the
  mockups.

<a id="aat-areq16"></a>

#### AAT-AREQ16: Commands and shell pipelines as the WebUI draws them

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

The operator, 2026-12-09: "Something that does't look quite finished is how
shell pipelines are rendered. These need to have the sophistication of the
WebUI". A command row reaches parity with the WebUI's
[activity-feed-gui.md FST-B-20..FST-B-23](Design-System/WebUI/activity-feed-gui.md#35-pipelines-as-production-shows-them-operator-point-5)
(as amended by FST-B-29, FST-B-32 and FST-B-33) and
[activity-feed.md FEED-23..FEED-25](Design-System/WebUI/activity-feed.md), with
the terminal adaptations stated here. The terminal form is drawn in
[TUI-Activity-Design-Directions.md §30](Design-System/TUI-Activity-Design-Directions.md#30-shell-commands-pipelines-and-the-sidebar-toggles).

- **Unified Command Display.** A command is shown exactly once, as its row's
  subject after `Ran`: `$` in the meta ink, then the command line, syntax
  highlighted (flags in the secondary text, quoted strings in the string
  ink, operators `|`, `&&`, `||`, `;` and redirections bold in the text
  colour; [Theme Colors](#theme-colors)). The line itself conveys every
  status: no separate pipeline badges, stage list or exit-code line at rest.
  Each stage's command name is bold in its status colour: succeeded the
  success ink, failed the failure ink, not executed italic in the secondary
  text, running the working colour easing (steady with motion reduced;
  AAT-AREQ14). The overall state is also said in words in the right column,
  so colour is never the only cue (FEED-1): `exit N` when the exit is
  non-zero (a chain stops at its failed command, whose successors are not
  run), `stage N failed` when a middle stage of a pipe failed and the last
  succeeded (the bullet then in the warning colour, as the WebUI's recovered
  pipeline), `running`, else the output's size; `exit N` and `stage N failed`
  in the failure ink, bold.
- **Pipeline Byte Indicators.** After each `|`, drawn normally, the bytes that
  flowed through that pipe follow as an inlay hint: one space, the count in
  the meta ink on a subtle band one cell wider on each side (the page mixed a
  few percent toward the text; no border, no doubled pipes), one space, then
  the next command. The count is the WebUI's one format (FST-B-32, FST-B-33:
  exact below 1 KB, about two significant digits above, `~` when rounded:
  `213 B`, `~1.2 KB`, `~14 KB`, `~3.4 MB`). Pointed at or selected, the status
  bar's left hint gives the exact bytes, lines and estimated tokens (the
  WebUI's tooltip).
- **Wrapping.** A command longer than the room wraps before an operator, its
  continuation lines starting with the operator at the first command's
  column; a single stage longer than a line wraps between its words (a
  quoted string between its words) four cells in. The right column stays on
  the first row, and the column never scrolls sideways.
- **Stages and counters are click targets.** Each stage's command name and
  each byte counter is a click target, underlined under the pointer; the open
  one is underlined on the hover surface (reverse video without colour). With
  the keyboard, the selected row holds a cursor over its targets: `Left` /
  `Right` (or `Tab` / `Shift+Tab`) move it and `Enter` does what a click
  does.
- **One panel per command.** A stage or a counter opens its panel in the
  row's well (AAT-AREQ2), under a header row and an empty row; the same
  target again, or `Esc`, closes it, and opening another replaces it.
- **A stage's panel** (FST-B-21): `stage N` and its command; at the right its
  state (`exit N`, `not executed`, `running`), its duration and its bytes in
  and out; then its own output (stdout and stderr, stderr marked `!` in the
  failure colour) with line numbers as wide as the largest number. A stage
  that did not run says which command stopped the chain
  (`not run: test exited 1`).
- **A pipe's panel** (FST-B-22): `pipe N` and `writer | reader`; at the right
  the exact bytes and `text` or `binary`. The bytes show as numbered text
  when they decode as UTF-8 with no control characters other than tab,
  newline, carriage return and SGR colour sequences; otherwise as a hex dump
  with an 8-digit hex offset, 16 bytes per line in two groups of 8, two
  spaces and an ASCII column with `.` for a byte outside printable ASCII.
  When the panel's inner width is under 78 cells the dump shows 8 bytes per
  line, so nothing scrolls sideways. The panel shows at most eight lines at a
  time and scrolls inside itself over the first 4 KiB, ending
  `... N more bytes`, which opens the
  [Output Inspection Modal](#output-inspection-modal) on the whole.
- **Running.** A running command is a dock line (AAT-AREQ11): the swell,
  `Running` and its command line on one row, cut at the dock's width, every
  stage name easing in the working colour and every counter growing as the
  bytes flow, and `Stop`, which stops it. It lands in the feed with its final
  state.
- **Fixture.** The TUI's pipeline scenario carries real per-stage results for
  a text pipe of several hundred bytes, a binary pipe (`gzip -c … | base64`
  or `xxd`-style data), a failed middle stage, a stage that was not executed
  (a chain after a failure), a running stage, and a long pipeline that wraps
  (FST-B-23's cases plus the wrap).
- _Observed by:_ TestBackend tests over that scenario: each stage name's
  foreground is its status colour and the words are in the right column;
  the counters follow each `|` in the meta ink; the long pipeline breaks only
  before operators; `Enter` on a failed middle stage shows its exit code,
  duration, bytes and numbered output; `Enter` on the binary counter shows
  offsets and the ASCII column, 16 bytes per line at 160 columns and 8 at 80;
  and the
  Storybook parity story shows the real rows beside the WebUI's
  `pipeline`, `stage` and `binary` captures.

### Rows by Kind

Design detail of AAT-AREQ7 and AAT-AREQ16 per event kind.

1. **Layout**: the column keeps one cell of margin on each side and two of
   padding inside each band (AAT-AREQ8); every row is painted, filling the
   margins and empty spaces with the page (`color:base`).

2. **What runs now is the dock.** What the agent does now is the dock
   (AAT-AREQ11), outside the scrollable feed, directly on the composer; it is
   not rendered in the feed. A running command's elapsed seconds are its dock
   line's; when it finishes, its feed row's right column shows its duration.

3. **Rows**, the verb in bold, the subject in secondary text:
   - **Tool execution** (`Ran`): the subject is the command per AAT-AREQ16
     (**Unified Command Display**, **Pipeline Byte Indicators**) for a shell
     tool; any other tool's subject as it is: the pattern it searched for, the
     file or path it touched, the URL or query, a sub-agent task's description
     or the first line of its message, the agent an `interrupt_agent` stops
     (as the native clients show `Search(pattern: "pub fn")`,
     `Read(src/utils.rs)`; AAT-AREQ4); nothing when its event carries none, as
     the verb names the tool already (never `Ran spawn_agent $ spawn_agent`).
     A shell tool without a command shows its name after the `$` prompt.
     Clicking a counter, or `... N more bytes` in its well, opens the
     [Output Inspection Modal](#output-inspection-modal).
   - **File edits** (`Edited`, `Wrote`): the path (a link), and `+A −D` in the
     right column.
   - **File reads** (`Read`): the path (a link) and its line ranges.
   - **Deleted** (`Deleted`): the paths, and `−D`.
   - **Search** (`Searched`, `Fetched`): the pattern, URL or query, and the
     match count.
   - **Thought** (`Thought`): its first line; opened, its Markdown, including
     bullet lists and code blocks.
   - **Sub-agent** (`Dispatched`): its task's description; opened, its inner
     rows under it (AFID-AREQ4).
   - **Monitor** (`Watched`): the watched command; its lines while it runs are
     the dock's.
   - **User instructions**: the user's band (AAT-AREQ7); a spoken message reads
     `said` after the author in its right column. Collaborative sessions name
     the teammate (full name, first name or handle, as configured), on the
     teammate tint.
4. **Wells** (AAT-AREQ2):
   - **Commands**: the full command on the first line after `$`, highlighted
     (command `color:primary`, operators `color:command-operator`, flags
     `color:command-flag`, arguments `color:text`), then the output in
     `color:terminal:stdout`, stderr in `color:terminal:stderr` with its `!`.
   - **Code blocks** (in Markdown): the language on the first row in
     `color:code_header_bg` with the `y copy` hint at its right; the code
     syntax highlighted, one padding row above and below.

### Composer (Task Entry)

The composer (AAT-AREQ12) is where the user gives feedback or new
instructions, or branches the task. It follows the shared **Task Entry TUI**
specification.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md) for detailed behavior, layout, and interaction rules.

- **Submission.** When the user sends a prompt (`Enter` or the `⏎ Send`
  button):
  1. The user's message is added to the feed at once, its time reading
     `sending` until the server acknowledges it (AAT-AREQ7).
  2. The composer is cleared and returns to one line.
  3. Its button reads `Stop` while the agent works and the composer is empty;
     a click on it (or `keys:stop`) stops the agent's turn. When the turn
     ends or is stopped, it reads `⏎ Send` again.
- **Forking.** Moving the composer up or down
  (`keys:move-to-previous-snapshot` / `keys:move-to-next-snapshot`) changes
  the fork point of the new instructions: the composer is drawn between two
  feed items, and the dock stays at the bottom of the column (AAT-AREQ11).
  - **Forking hint.** When the pointer rests over the blank row between two
    items, the status bar's left hint reads `Click here to fork` (in
    `color:tooltip` on `color:tooltip-bg`) and hides after 5 seconds without
    pointer movement. A click on that row moves the composer to that
    insertion point, as the keys do.

### Footer

The footer is the session viewer's status bar, the same row in this view and
in the native view:
[Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md) specifies its
segments, labels, colors, drop order, the centre section with the `TUI` and
`LLM` buttons and the TUI menu (SVSB-AREQ21), the overlays that replace it
(the incremental-search footer, the fork hint) and the popups its segments
open.

### The Right Sidebar: Context, Changes and Opened Items

The window's right sidebar (its button, keys, widths and narrow-width rules:
[TUI-PRD.md → TWK-AREQ6 and TWK-AREQ7](TUI-PRD.md#twk-areq6)) shows the
session's details and what the user opens from the column:

- **Context.** `keys:toggle-context-sidebar` (`F2`) shows the sidebar on its
  Context tab: the files loaded into the agent's context, grouped by why they
  were loaded (`agents_md`, `referenced_guide`, `requested`), and the context
  breakdown of
  [LLM-Request-Capture.md § LRC-AREQ4](LLM-Request-Capture.md#lrc-areq4),
  fetched when the tab opens (never pushed): the same content as the status
  bar's `N% ctx` popup, with its files and their line ranges replacing that
  grouping once the answer arrives.
- **Changes.** The Requirements, Specs, Implementation Details, Tests and Code
  tabs of the WebUI's changes sidebar
  ([Task-Details-Review-Sidebar.md → RS-AREQ9..RS-AREQ14](Task-Details-Review-Sidebar.md#rs-areq9-requirements-are-a-tab-of-their-own-and-come-first)
  own their content), in the scope of the session: `Tab` / `Shift+Tab` move
  between them. On the Requirements tab, `keys:approve-areq`,
  `keys:edit-areq` (an inline edit in the composer), `keys:reject-areq` and
  `keys:comment-areq` act on the selected proposed AREQ, and
  `keys:cycle-changes-grouping` cycles the grouping (per milestone, per
  commit) in a branch session; the keys are assigned in
  [TUI-Keyboard-Shortcuts.md](TUI-Keyboard-Shortcuts.md) (the **Conversations
  and AREQs** group).
- **Opened items.** A path, a diff or another clickable identifier opened from
  the column (a click, or `Enter` on a selected link) opens in the right
  sidebar ([Clickable-Identifiers.md](Clickable-Identifiers.md), CLK-AREQ8):
  a file this session changed opens at its diff, with old and new line
  gutters. Opening an item shows the sidebar if it was hidden (the WebUI's
  WUI-SH-11). `Esc` in the sidebar returns the focus to the column.

### Real-Time Behavior

- A finished call lands in the feed with the landing ease (AAT-AREQ7); nothing
  slides or grows.
- The feed follows new content only while it is at the bottom (the WebUI's
  TDP-AREQ25); scrolled up, it stays where the user put it and the status
  bar's hint reads `End latest`. Scrolling back to the bottom follows again.
- The dock always shows what runs now, wherever the feed is scrolled.

### Blocking Questions

> **Fidelity (AFID-AREQ1, AFID-AREQ4):** the question's form must carry
> everything the native question screen shows: question text, every option
> with its description and preview, the recommended option, single/multi-select,
> and the free-text field. Permission prompts get the same treatment (action,
> command or path, choices, and the recorded decision). See
> [Activity-View-Fidelity.md](Activity-View-Fidelity.md#native-states).

A synchronous, blocking `agentQuestion` (the third-party agent asked the user
a question through its own mechanism and **blocked its own turn** until
answered — see [Agent-Question-Automation.md](Agent-Question-Automation.md)),
whose category is **not** in the task's `--auto-answer` set, is a question
row at the top of the column (AAT-AREQ9), labelled `Question ∙ agent
stopped`, keyed off the proposed `SessionEvent::AgentQuestion` event. Its
form offers, per the question kind, a selectable option list (single or
multiple choice), a free-text input or a yes/no confirmation. On send the
answer is delivered through `Session::deliver`, the agent unblocks and
continues, and the answer lands in the feed as the user's message. A
dedicated input minor mode governs focus while a form is open (analogous to
`MODAL_NAVIGATION_MODE`; see §4 Input Minor Modes).

**Inbox-on-stop.** If the session **stops / goes dormant** on an unanswered blocking question,
it is routed to the **Input-Required inbox** exactly like a session whose agent **ended its
turn** awaiting user action — reusing the `SessionAwaitingInput` → blocked-bucket / `WebUiInbox`
routing in [Notification-Routing.md](Notification-Routing.md). It sorts into the **blocked
(agent stopped)** bucket ahead of async feedback requests. Answering it (in its form once reopened,
or from the inbox surface) delivers through the same `Session::deliver` path, resuming the
session if dormant.

### Dimmed / Discarded Events

When a session is forked (by moving the composer up), the items below the fork point are rendered in a "Dimmed" state:

- **Text and marks**: `color:dim-text`, the verbs and bullets included.
- **Surfaces**: the user's bands and the wells keep their surfaces (AAT-AREQ8); only their content loses its colour.
- **Purpose**: Visualizes that these events are part of a discarded timeline branch.

### Theme Colors

The Agent Activity TUI uses the shared color theme defined in [`TUI-Color-Theme.md`](TUI-Color-Theme.md). The following mappings define how specific UI elements use these semantic roles:

#### Syntax Highlighting (TUI Specific)

- **Commands**: `color:primary`
- **Arguments**: `color:text`
- **Flags**: `color:accent`
- **Operators**: `color:warning`

#### Standard Syntax Highlighting

- **Keyword**: `color:syntax:keyword`
- **String**: `color:syntax:string`
- **Function**: `color:syntax:function`
- **Type**: `color:syntax:type`
- **Variable**: `color:syntax:variable`
- **Constant**: `color:syntax:constant`
- **Comment**: `color:syntax:comment`

#### Terminal Output

- **Stdout**: `color:terminal:stdout`
- **Stderr**: `color:terminal:stderr`
- **Command**: `color:terminal:command`
- **Success**: `color:terminal:success`
- **Failure**: `color:terminal:failure`
- **Warning**: `color:terminal:warning`
- **Info**: `color:terminal:info`

#### Specific Functional Roles

- **Keyboard Shortcuts**:
  - **Key**: `color:primary`
  - **Action Name**: `color:muted`
- **File Operations**:
  - **Added/Modified**: `color:accent`
  - **Deleted**: `color:error`
  - **Read**: `color:accent`
- **Command Elements**:
  - **Flag**: `color:accent`
  - **Operator**: `color:warning`
  - **Confirm Action**: `color:accent`
- **UI Elements**:
  - **Tooltip Text**: `color:tooltip`
  - **Tooltip Background**: `color:tooltip-bg`
  - **Stderr Gutter Background**: `color:gutter:stderr:background`
  - **Stderr Gutter Foreground**: `color:gutter:stderr:foreground`

## Reference Implementation

To visualize the intended design and behavior, we provide Python reference scripts that render the UI states in a terminal. These scripts demonstrate the layout, color palette, and animation concepts.

- `tui_mockup.py`: Renders a static mockup of the Agent Activity interface, adapting to the current terminal size.

### Output Inspection Modal

A dedicated modal for examining large or complex command outputs, triggered by clicking the **Output Size Indicator**.

This modal reuses the standard **`tui-textarea`** component **in read-only mode**. Its core behavior (scrolling, selection, search, keybindings) is described in [`TUI-PRD.md`](TUI-PRD.md).

- **Content View**:
  - **Text**: Displayed using `tui-textarea` with syntax highlighting.
    - **Stderr**: Lines containing at least one character of stderr output are indicated by a `color:gutter:stderr:background` colored gutter.
  - **Binary**: Displayed as a two-column hex viewer (Hex bytes | ASCII representation).
    - **Stderr**: Individual bytes/characters from stderr are color-coded in `color:error`.

### Snapshot Management Modal

A modal for inspecting and reclaiming the disk space consumed by a session's filesystem
snapshots, triggered by activating the status bar's changes segment (or via the
session viewer's `Ctrl+Shift+S`, see [`ah-agent-record.md`](ah-agent-record.md)).

```
   ╭─ Snapshots — 5 snaps · 412 MB ──────────────────────── reclaimable: 268 MB ─╮
   │  [ ] 14:02  M1 baseline                 88 MB   (40 MB reclaimable)          │
   │  [x] 14:09  after cargo build          156 MB  (156 MB reclaimable)          │
   │  [x] 14:18  pre-test                     72 MB   (72 MB reclaimable)         │
   │  [ ] 14:24  ▶ current (active)           96 MB   — pinned                    │
   │  [ ] 14:21  branch point (2 children)    —       — pinned                    │
   ├──────────────────────────────────────────────────────────────────────────────┤
   │  Selected: 2 · frees 228 MB                          [ Delete Selected ] [Esc]│
   ╰──────────────────────────────────────────────────────────────────────────────╯
```

- **Snapshot list**: one row per snapshot showing timestamp, label, on-disk size, and the
  **reclaimable** bytes (what is actually freed if deleted — less than nominal size when the
  provider shares CoW blocks). The methodology is defined in
  [`Session-Analytics.md`](Session-Analytics.md) §Snapshot Disk Accounting & Reclamation.
- **Selection**: multi-select with checkboxes; a header line shows total count, total size,
  and total reclaimable across the session.
- **Pinned snapshots**: the current/active snapshot and branch points with live descendants
  are **pinned** (non-deletable) to protect time-travel and branch flows; their rows are
  rendered with `color:muted` and cannot be checked.
- **Delete & reclaim**: `Delete Selected` removes the checked snapshots, then recomputes and
  live-updates the footprint in the footer indicator and the modal header. A confirmation
  step precedes irreversible deletion.
- **Footer**: shows the selected count and bytes that will be freed.
- **Color**: reclaimable bytes in `color:text`; pinned rows in `color:muted`; the destructive
  action in `color:error`.

> The same data and reclamation operation back the WebUI snapshot management surface; see
> [`WebUI-PRD.md`](WebUI-PRD.md) (AgentHarborFS Snapshot Browser). The full Analytics screen is
> reachable from the dashboard — see [`TUI-PRD.md`](TUI-PRD.md) and
> [`Session-Analytics.md`](Session-Analytics.md).

### Share Popup

The terminal counterpart of the WebUI top-bar Share control. Triggered by
`keys:share-session` (Default: `Ctrl+Alt+S`) while viewing a session, it lets a
terminal user share the running (or completed) session without leaving the TUI. The
popup mirrors the [WebUI Share menu](Session-Sharing.md#the-share-control-webui-top-bar):

- **Share mode**: a segmented choice — **View only**, **Can suggest**, or **Can
  drive**. For a completed session only **View only** is offered.
- **Who can open the link**: a scope choice gated by the tenant policy — _Anyone
  with the link_, _Signed-in users_, or _People in {org}_. Scopes the caller may not
  mint are disabled; picking _Anyone with the link_ requires an explicit confirm.
- **Expiry**: a TTL selector — _1 hour / 24 hours / 7 days / no expiry_.
- **Copy link**: mints the permalink via `POST /api/v1/sessions/{id}/shares` (if not
  already minted for this mode+scope+TTL) and yanks it into the kill ring / system
  clipboard. The origin is resolved from the server's `service-base-url` /
  `sharing.share-base-url`, so self-hosted servers produce links under their own
  domain.
- **Manage**: a second page listing active links (mode/scope/expiry) with per-link
  **Revoke**, and the live **participant roster** (viewing / suggesting / driving)
  with per-participant **Remove** and **Downgrade to suggest / view**.

While any share is active, the status bar shows the **shared** badge with the
current external-viewer count, matching the WebUI badge
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)). The popup drives the same
[REST surface](Session-Sharing.md#rest-surface) and origin resolution as the
[`ah session share`](CLI.md#ah-session-share) CLI command.

## Inbox and Progress in the Status Line

Approved as written by the operator (operator decision, 2026-11-10; proposed
2026-10-23); not yet built. The window that follows a session is the terminal's
equivalent of the WebUI task-details page, and offers the same means to decide
(FM-AREQ17 in [Manager-Agent.md](Manager-Agent.md#fm-areq17-the-session-window-is-the-task-details-page-of-the-terminal)):

- **Inbox controls.** Two widgets at the start of the status row's left group
  (the global shortcuts, placed per
  [Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments),
  SVSB-AREQ14): the inbox mark with its count, `◉ N` (no blinking: its colour eases, AAT-AREQ14), the count of inbox items
  waiting for the operator, then `Alt+] Next in inbox`. They walk the server's
  inbox order with the user's
  default cursor ([Inbox-Prioritization.md → CLI and Streaming](Inbox-Prioritization.md#cli-and-streaming));
  the count takes the blocked accent while any item's agent is stopped. Keys:
  `keys:inbox-next` (`Alt+]`) and `keys:inbox-prev` (`Alt+[`). `Next in inbox`
  is a click target doing what its key does; Prev stays a key, with no button.
  In the live recorder's native view these two keys are the only Agent Harbor
  keys that need no leader; the widgets and their keys are present only while
  inbox navigation is available ([`ah-agent-record.md` §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)
  LRK-AREQ7). Under an external multiplexer, Next focuses the target's own
  pane and this window keeps its session (the 2026-11-19 amendment under **What Next does to the screen**,
  below).
- **Progress trackers.** For a session working on a plan, `M4/9` with the current
  milestone's deliverables done/total, as the WebUI breadcrumb's progress bar.
  Activating it opens the **progress popup** — an `ah-mux-ah` overlay with the
  Milestones and Sessions views of the WebUI's Task Progress Viewer — and, from a
  milestone, its review record (Spec Changes, Tests, Implementation Details;
  [Milestones-Files.md → Review Record](Milestones-Files.md#review-record)). All of
  it is parsed from the plan, never generated
  ([WebUI-PRD.md → No LLM-generated screens](WebUI-PRD.md#no-llm-generated-screens)).
- **The item on arrival.** When Next brings a waiting session to this window, its
  question's form is shown open at the top of the column (AAT-AREQ9; TDP-AREQ26), with the manager's draft when
  there is one, and the session's executive summary leads when the operator is
  unfamiliar with it, exactly as on the task-details page
  ([Inbox-Prioritization.md → The Operator's Memory of a Session](Inbox-Prioritization.md#the-operators-memory-of-a-session)).

**What Next does to the screen.** It brings the target session to the front through
Agent Harbor's multiplexer abstraction (FM-AREQ18), in this order:

1. If a window or pane of the enclosing multiplexer already shows that session — it
   carries the session's pane marker (`@ah_attach_session` on tmux; the backend's
   marker or window title elsewhere) — focus it.
2. Otherwise this window switches to following the target session itself: the
   session TUI renders any session's live terminal and activity from the server's
   recorded stream, as the WebUI task page does, so it needs no local process, no
   workspace and no SSH. `Alt+[` returns to the previous one.
3. With `inbox.navigation = "open"`, step 2 instead opens a new window or pane for
   the target per the launch split mode.

**The window's kind decides step 2**
([TUI-PRD.md → TWK-AREQ8](TUI-PRD.md#twk-areq8)): a manager window follows the
target in its centre and selects it in its sessions sidebar, as the WebUI's Next
is a route change on the same page (TDP-AREQ14); a pinned window never changes
its session, so for it step 2 is always step 3's new window or pane.

☐ Amended (operator, 2026-11-19): "Under an external multiplexer, moving to the
next input focuses the external multiplexer instead of switching the current
window. Perhaps the external multiplexer configuration should be flexible
enough to be able to express my current fleet setup with the bastion, the
focus pane operation, etc. Agent Harbor should clearly not ship anything
that's coupled with my personal setup, but it can feature configuration knobs
such as multiplexer switching commands that can allow my custom setup to be
properly integrated."

- **An external multiplexer focuses, and the window stays.** When the session
  TUI runs inside an external multiplexer, Next brings the target's own pane
  to the front. This window keeps showing its session. Step 2 (following the
  target in this window) applies only when no pane can be focused: no
  external multiplexer, or step 1 and the focus command below both fail.
- **A focus command for setups Agent Harbor cannot see.** A pane on another
  host, or on another multiplexer server behind nested clients, is invisible
  to step 1. Between steps 1 and 2 Agent Harbor runs the user's
  `focus-command`
  ([TUI-Multiplexers-Overview.md → External focus commands](Terminal-Multiplexers/TUI-Multiplexers-Overview.md#external-focus-commands)),
  with the target's host, window and pane as recorded when the session was
  launched. Agent Harbor ships no such command and nothing specific to one
  person's layout. It ships only the setting and the placeholders it fills.

The tree of live work and the inbox groups that navigation walks are provided per the
multiplexer's tier
([TUI-Multiplexers-Overview.md → the three navigation tiers](Terminal-Multiplexers/TUI-Multiplexers-Overview.md#optional-capabilities-and-the-three-navigation-tiers)).

This works for every session the server knows — including agents started outside a
task with the direct `ah <agent>` launchers, which register their sessions and
stream their recordings like any other.

## Keyboard Shortcuts

The Agent Activity TUI follows the standard keyboard operations defined in [`TUI-Keyboard-Shortcuts.md`](TUI-Keyboard-Shortcuts.md).

### Global Help

Press `?` to open the keyboard-shortcut help modal, which lists the
session-viewer controls — `F1 Dashboard`, `F2 Context`, `Alt+↑↓ Select`,
`Ctrl+↑↓ Fork`, the sidebar buttons' keys `F8` and `F9` (TWK-AREQ7) — plus
the runtime view-switch controls `F4` (switch native ⇄ Agent Activity UI), the
leader then `l` (the LLM view, SVSB-AREQ21), `F6` (view switcher), and
`Ctrl+Shift+T` (sandbox execution follower). Key labels are
sourced from the live keymap so user overrides are reflected. `?` opens the
modal from the feed's focus (while the composer is focused,
`?` is a literal character); any key dismisses it. The same `?` help modal is
available in both the native SessionViewer view and the Agent Activity view,
except in the **live recorder's native view**, where a bare `?` is the agent's
and leader `?` opens the command palette instead
([`ah-agent-record.md` §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder),
LRK-AREQ1 and LRK-AREQ4).

### Context-Specific Bindings

The following bindings are specific to the Agent Activity view:

### Global Navigation

Since the "Up" and "Down" keys are reserved for cycling through the prompt history in the Input Field (standard shell behavior), the TUI uses specific modifiers for navigation:

- **Timeline Scrolling**:
  - **keys:scroll-up-one-screen / keys:scroll-down-one-screen**: Scroll the timeline view page by page.
  - **keys:scroll-line-up / keys:scroll-line-down**: Scroll the timeline view line by line.
  - **keys:scroll-to-top / keys:scroll-to-bottom**: Jump to the first/last activity event.

- **Row Selection**:
  - **keys:navigate-up / keys:navigate-down**: Move selection focus between the feed's items (AAT-AREQ7).
    - **Off-screen Behavior**: If the currently selected item is outside the visible viewport, pressing `keys:navigate-down` selects the **topmost visible item**, and pressing `keys:navigate-up` selects the **bottommost visible item**. This ensures the selection "enters" the screen from the appropriate edge.
  - **keys:activate-current-item** (Enter) or Space: Open or close the selected item in place (AAT-AREQ2); Escape closes it. In an open command's well, `Left` / `Right` move between its stages and byte counters and Enter opens one (AAT-AREQ16).

- **Forking (Composer)**:
  - **keys:move-to-previous-snapshot / keys:move-to-next-snapshot**: Move the **composer** up or down in the feed to select a fork point.
    - **Off-screen Behavior**: If the composer is currently docked or positioned outside the visible viewport, pressing `keys:move-to-next-snapshot` moves it to the **topmost visible insertion point**, and pressing `keys:move-to-previous-snapshot` moves it to the **bottommost visible insertion point**.

### Search and Filtering

- **keys:incremental-search-forward**: Open incremental search mode.
  - **Behavior**: Temporarily replaces the status bar (footer) content with the incremental search input box.
  - **Navigation**: While search is active:
    - Pressing `keys:incremental-search-forward` again navigates to the **next** match.
    - Pressing `keys:incremental-search-backward` navigates to the **previous** match.
    - Pressing `keys:dismiss-overlay` exits incremental search mode and returns to viewport position before starting the search.
    - Pressing `keys:activate-current-item` selects the current match and exits incremental search mode. The viewport stays at the selected match.
  - **Footer Help**: Aligned to the right edge of the screen: "keys:incremental-search-forward Next • keys:incremental-search-backward Prev • keys:activate-current-item Select • keys:dismiss-overlay Cancel"

## 4. Input Minor Modes

These modes map precise `KeyboardOperation`s to the interaction model. The following lists reflect the exact operations defined in the implementation, using the `keys:operation-name` notation.

### 4.1 `ACTIVITY_STREAM_MODE`

Active when the feed is focused (default state).

- **Navigation**:
  - `keys:move-to-previous-line`, `keys:move-to-next-line`: Select previous/next item.
  - `keys:scroll-up-one-screen`, `keys:scroll-down-one-screen`: Scroll the timeline view page by page.
  - `keys:move-to-beginning-of-document`, `keys:move-to-end-of-document`: Jump to the first/last activity event.
  - `keys:move-to-previous-snapshot`, `keys:move-to-next-snapshot`: Move the composer up/down to select a fork point.
- **Disclosure** (AAT-AREQ2):
  - `keys:activate-current-item` (Enter), Space: Open or close the selected item in place.
  - Escape: Close the selected item.
  - `Left` / `Right`, `Tab` / `Shift+Tab`: in an open command's well, move between its stages and byte counters (AAT-AREQ16).
- **Search**:
  - `keys:incremental-search-forward`: Open the forward direction incremental search overlay.
  - `keys:incremental-search-backward`: Open the backward direction incremental search overlay.
- **System**:
  - `keys:copy`: Copy the content of the selected item.
  - `keys:stop`: Pause/Stop the agent execution.
  - `keys:show-llm-view`: Show the LLM traffic view in place of the column (SVSB-AREQ21); `T` or the `TUI` button returns.
  - `keys:share-session`: Open the [Share Popup](#share-popup) for this session.

### 4.2 `DRAFT_TEXT_EDITING_MODE`

Shared with Task Entry. Active when the composer is focused.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#41-draft_text_editing_mode) for the complete list of text editing operations.

**Note**: Operations not handled by this mode (e.g., `keys:move-to-previous-snapshot` for forking) fall through to `ACTIVITY_STREAM_MODE`.

### 4.3 `DRAFT_TEXTAREA_TO_BUTTONS_MODE`

Shared with Task Entry. Handles the transition from the text area to the composer's send button (AAT-AREQ12).

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#42-draft_textarea_to_buttons_mode).

### 4.4 `DRAFT_BUTTON_NAVIGATION_MODE`

Shared with Task Entry. Active when the composer's send button is focused.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#43-draft_button_navigation_mode).

### 4.5 `CONTROL_BOX_MODE` (removed)

Rows have no control box (AAT-AREQ7); their disclosure and copy are keys of
`ACTIVITY_STREAM_MODE`. The section number is kept so the
modes below keep theirs.

### 4.6 `SEARCH_MODE`

Active when the incremental search overlay is visible.

- `keys:incremental-search-forward`: Jump to next match.
- `keys:incremental-search-backward`: Jump to previous match.
- `keys:activate-current-item`: Select current match and exit search mode.
- `keys:dismiss-overlay`: Cancel search and return to original position.

### 4.7 `MODAL_NAVIGATION_MODE`

Shared with Task Entry. Active when a selection modal (Agent, Repository, Branch) is open.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#44-modal_navigation_mode).

### 4.8 `MODEL_SELECTION_MODE`

Shared with Task Entry. Active specifically for the Model Selection dialog.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#45-model_selection_mode).

### 4.9 `SNAPSHOT_MANAGEMENT_MODE`

Active when the [Snapshot Management Modal](#snapshot-management-modal) is open. Follows the
same conventions as `MODAL_NAVIGATION_MODE`.

- `keys:navigate-up` / `keys:navigate-down`: Move selection between snapshot rows (pinned rows are skipped for toggling but remain visible).
- `keys:activate-current-item`: Toggle the checkbox on the focused row.
- `keys:dismiss-overlay`: Close the modal without deleting.
- A confirmation prompt guards the destructive delete action; `keys:activate-current-item` confirms, `keys:dismiss-overlay` cancels.

### 4.10 `QUESTION_FORM_MODE`

Active while a question's form is open (AAT-AREQ9).

- `1`–`9`: pick that option (toggle it in a multiple choice).
- `keys:navigate-up` / `keys:navigate-down`: move between the options and the free-text field.
- `keys:activate-current-item` on `⏎ Send`, or `Enter` in the free-text field: send the answer.
- `keys:dismiss-overlay`: close the form back into its row.

## Footer Shortcuts (`?` help modal)

The status bar shows only its shortcut widgets: the global shortcuts at the
left and the contextual ones at the right
([Session-Viewer-Status-Bar.md → SVSB-AREQ14](Session-Viewer-Status-Bar.md#svsb-areq14);
see [Footer](#footer)).
Pressing `?` opens the keyboard-shortcut help modal, which lists the
context-sensitive shortcuts with key labels sourced from the live keymap:

- **Navigation**: `keys:navigate-up`/`keys:navigate-down` Select Card •
  `keys:move-to-previous-snapshot`/`keys:move-to-next-snapshot` Fork •
  `F1` Dashboard • `F2` Context sidebar
- **View switching**: `F4` switch native ⇄ Agent Activity UI • leader `l`
  the LLM view (`keys:show-llm-view`) • `F6` view switcher • `Ctrl+Shift+T`
  sandbox execution follower
- **Sidebars**: `keys:toggle-sessions-sidebar` (`F8`, manager window only) and
  `keys:toggle-changes-pane` (`F9`) show or hide the left and right sidebars,
  with `Shift` maximizing them (TWK-AREQ7)
- **Workspace tools**: `keys:open-workspace-terminal` terminal •
  `keys:open-workspace-changes` changes viewer • `keys:open-workspace-editor`
  editor in the task's workspace (leader `t`, `g`, `e`); the command palette's
  "Open another …" commands open a second one instead of focusing the open one ([TUI-PRD.md § Task Window and Workspace Tools](TUI-PRD.md#task-window-and-workspace-tools)).
  These are also listed in the status row (Session-Viewer-Status-Bar.md
  SVSB-AREQ13), as contextual shortcuts.
- **Search Mode** footer: `keys:incremental-search-forward` Next •
  `keys:incremental-search-backward` Prev • `keys:activate-current-item` Select •
  `keys:dismiss-overlay` Cancel

## Configuration

The Agent Activity TUI is configured through the same settings system as the main dashboard:

### Activity Display Settings

```toml
# Number of visible terminal output rows when collapsed
agent-activity-collapsed-terminal-height = 5
agent-activity-collapsed-diffs-height = 5
```

## Integration Points

### ACP Protocol Events

The activity display consumes ACP protocol events and translates them to the unified activity stream:

- `session/update` notifications with `thought`, `tool`, `log`, `file`, `terminal` content
- Tool call lifecycle events (`tool_use`, `tool_result`)
- Status change notifications
- Error and completion events

### SessionViewer Relationship

The Agent Activity TUI is a full alternative to the standard SessionViewer UI (described in [`ah-agent-record.md`](ah-agent-record.md)). It covers all functionality of the SessionViewer while providing a specialized experience for ACP-based agents with structured data (thoughts, tools, files).

**Runtime switching (not a start-up choice).** The Agent Activity TUI and the
native-terminal SessionViewer are two views of the **same running session**, and
the user flips between them at run time — via a keyboard shortcut
(`keys:toggle-agent-activity-ui`, `F4`) or through the status bar's `TUI`
button and the menu it opens
([Session-Viewer-Status-Bar.md → SVSB-AREQ21](Session-Viewer-Status-Bar.md#svsb-areq21)) —
without restarting the session. Both views stay consistent while the
other is hidden: the SessionViewer keeps ingesting PTY bytes into its vt100
`TerminalState`, and the Agent Activity TUI keeps ingesting the structured
`SessionEvent` stream.

**The switch is offered only when there is a native view to switch to.** A
session has a native SessionViewer to flip to when it carries a recorded
third-party-agent terminal — the record/replay path (`ah agent record`, `.ahr`
replay), which seeds the vt100 `TerminalState` from the recorded terminal (this
includes recordings of an unrecognized agent, whose affordance names the
generic `Native` destination). **Structured-only sessions have no native
view** — most notably the ACP interactive path, which produces only a structured
`SessionEvent` stream and never feeds a PTY into the native `TerminalState`, so
that view would be permanently empty. For those sessions the switch
affordance is **not drawn on either view**, the `keys:toggle-agent-activity-ui`
toggle and the affordance's click are **inert** (the user cannot land on the
empty native view), and the status-bar view switcher **omits the native entry**
so its cycle can never reach it. The Agent Activity UI is simply the whole UI in
that case. A structured-only **ACP** session shows the passive `<agent> (ACP)`
label in the affordance's place
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)).

When the Agent Activity view is opened for a session that
has already been running (or for a recorded `.ahr`), it **catches up from the
recorded session events** — reconstructing the timeline from the AHR event stream
(or the daemon's paginated events API, see
[`Auto-Daemonization.md`](Auto-Daemonization.md)) and then following live —
exactly the way the WebUI catches up with an existing session (see
[`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)).

`ah agent record` and the direct launchers choose only the **initial** active
view:

- **SessionViewer UI** is the initial view for `--agent-ui-style=native` (the
  default) and for `--output text`.
- **Agent Activity TUI** is the initial view for `--agent-ui-style=ah` and for
  ACP-based agents; `--output normalized-text` selects the non-interactive
  normalized stream, which has no runtime switch.

The json-normalized / non-interactive output path is unaffected by the switch.

### Filesystem Integration

- **Snapshot Creation**: Automatic snapshots on file edits (when enabled)
- **Workspace Navigation**: Quick file opening from activity events. Clicking a
  file path in an activity card opens the file per
  [`Clickable-Identifiers.md`](Clickable-Identifiers.md) — in the configured `$EDITOR`
  via the active multiplexer, or as an in-viewer split view when no multiplexer
  is present.
- **Diff Viewing**: Inline diff display for file changes
- **Branch Operations**: Create branches from activity points

## Performance Considerations

- **Event Buffering**: Efficient buffering of high-frequency events
- **Lazy Rendering**: Only render visible activity items
- **Memory Management**: Bounded history with configurable limits
- **Smooth Scrolling**: Optimized scrolling animations
- **Background Processing**: Non-blocking event processing

## Error Handling and Status

- **Connection Status**: Clear indicators for ACP connection state
- **Event Processing Errors**: Graceful handling of malformed events
- **Terminal Resize Handling**: Proper layout adaptation

## Future Extensions

- **Collaborative Sessions**: Multiple users viewing the same activity stream
- **Activity Recording**: Save and replay activity sessions
- **Real-time Collaboration**: Live cursor and annotation sharing

This Agent Activity TUI PRD provides the foundation for a rich, real-time agent monitoring experience that integrates seamlessly with Agent Harbor's existing UI patterns and the ACP protocol requirements.
