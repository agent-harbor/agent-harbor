# Agent Activity TUI PRD — Product Requirements and UI Specification

## Summary

The Agent Activity TUI provides a terminal-first interface for monitoring and interacting with AI agent execution in real-time. Built with **Ratatui**, it displays agent thoughts, tool calls, file edits, terminal output, and status updates using a unified activity stream design. The interface supports both live agent monitoring during execution and post-facto review of completed sessions.

The TUI leverages the same **Ratatui** ecosystem as the main dashboard:

- **ratatui**: Core TUI framework for rendering and layout
- **tui-textarea**: Advanced multi-line text editing with cursor management
- **tui-input**: Single-line input for modals and forms
- **crossterm**: Cross-platform terminal manipulation and event handling

See [`TUI-PRD.md`](TUI-PRD.md) for the main dashboard design, [`ah-agent-record.md`](ah-agent-record.md) for the SessionViewer UI, and [`TUI-Color-Theme.md`](TUI-Color-Theme.md) for the shared color theme and semantic definitions. The choice of UI (SessionViewer vs Agent Activity TUI vs json-normalized) does **not** change how recording works: `ah agent record` always captures stdout/stderr plus shim streams; UIs simply notify the recorder about snapshots and forward shim data.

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
- **AFID-AREQ3 (no silent drops).** Cards that do not fit the viewport show an
  "N more above/below" marker; the Instructions Card must not displace the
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

## Timeline Activity Layout

The Agent Activity interface is a structured **Timeline View**: one column of
cards, oldest at the top, with the Instructions Card and the status row
docked at the bottom. Cards are separated by **background colour, not by
lines** (AAT-AREQ1 below): each card is a band of `color:surface` rows on the
`color:base` screen, with one `color:base` row between two cards, and its
details are collapsed until the user opens them (AAT-AREQ2).

```
 Agent Activity · Claude session · Compact                         ? help   <- surface
                                                                              <- base
  YOU WROTE  Fix the failing permissions test                         14:20   <- surface
                                                                              <- base
  READ  src/interpose.rs 40–50 · src/main.rs 10–20                 14:22 ▸   <- surface
                                                                              <- base
  RAN  $ cargo test -p interpose | ~1.2 KB grep FAIL         0:42 · 14:23 ▾   <- surface_selected
      test interpose::mode ... FAILED                                         <- (open: the body)
     ┃ thread 'mode' panicked at src/interpose.rs:44                          <- output on code_bg
      … +38 lines                                                             <- (the clamp, AFP-AREQ5)
                                                                              <- base
  THOUGHT  The test asserts a mode the sandbox does not grant…    14:24 ▸   <- surface
                                                                              <- base
  Describe your task…                                                         <- surface (Instructions Card)

   AGENTS claude ▾                                          ⏎ GO   OPTIONS    <- chips: surface_raised / primary
 ? All shortcuts  F4 Switch to Claude TUI    0 halts prevented · 0 MB          <- status row
```

(The `┃` above marks the stderr gutter of the terminal output, a coloured
cell, not a card border.)

### Card Design `[status:proposed]`

Operator, 2026-12-05: "rework the current design and aim for something that
uses less borders, more background colors as logic separators of
cards/content. We should follow the principle of having collapsed, but
expandable event details like in the WebUI version."

<a id="aat-areq1-cards-are-bands-of-background-colour-not-boxes"></a>

#### AAT-AREQ1: Cards are bands of background colour, not boxes

- A card is a run of full-width rows painted `color:surface`, inset by the
  layout margin; one row of `color:base` separates it from the next card. No
  card has a box-drawing border, a floating title box or a segmented control
  box.
- The user's cards and the agent's are told apart by background alone: a
  user's card (YOU WROTE, a teammate's message) is a band of
  `color:surface_raised`, every agent card (the Hero Card among them) a band
  of `color:surface`. The flow is one continuous column, as the WebUI feed. The user at the
  keyboard is `YOU`, whatever name the recording gives them (a recorded
  native session's `native-session`).
- The **header row** reads: the kind label (bold, in its role colour: RAN by
  exit status, EDITED/READ/DELETED/THOUGHT as below, YOU WROTE in
  `color:primary`), one space, the summary (the command, the files, the first
  line of the thought), and right-aligned the duration (for timed events),
  the time `HH:MM` (dimmed; only where the event's time is known, a prompt
  and a command today — a card whose row carries no time shows none, never
  a made-up one, AFID-AREQ7), and the disclosure mark: `▸` closed, `▾` open,
  none when the card has nothing more to show. A running command's stop
  mark `■` (`color:dim-error`, clickable) leads the right end. The header
  row is a click target that opens and closes the card.
- The **selected card** is the whole band painted `color:surface_selected`;
  nothing else marks it (no border, no left bar, no inverse label). Copy is
  `y` on the selected card and the mouse's right-click menu, not an icon.
- **Inside an open card**, the body rows keep the card's background. Terminal
  output, code blocks and diffs sit on an inset band of `color:code_bg`
  (2 columns in from the card's text); a code block's language and copy hint
  are on its first row in `color:code_header_bg`.
- **Text wraps at the card's width.** A body line longer than the card's
  inner width continues on the next row, broken after a space where one
  fits, indented as far as its own indentation, list marker or line-number
  gutter; a message's first line fills the header after the label and goes
  on in the body. A message's Markdown paragraph is one line (a single line
  break inside it is a space, as the WebUI renders it); blank lines,
  headings, list items, quotes, tables and code keep their lines. Only the
  header's summary of a non-message card (a command, a path) is cut with `…`.
- A file read in `cat -n` form (Claude Code's `Read`, `1→text` or
  `1<tab>text`) keeps its line numbers in a muted gutter, right-aligned and two
  columns from the text (`1  [project]`); tabs become spaces.
- A tool's card shows what the native client shows of its input before its
  output: a written file's lines, numbered (`Write`); an edit's removed and
  added text (`Edit`); a sub-agent's whole task (Claude Code's `Task`,
  Codex's `spawn_agent`).
- The **Instructions Card** is a `color:surface` band too; its buttons are
  chips: one space of padding each side on a background (`color:primary` with
  `color:base` text for GO, `color:surface_raised` for the others), not boxes.
- The **frame** of the view is the screen itself: the title row and the
  status row are `color:surface` bands, with no outer border.
- Borders stay where an overlay must separate from what is under it: modals
  and popups (the Output Inspection Modal, the help modal, the share popup)
  keep a thin `color:border` line.
- When the theme's `surface` equals its `base` (a theme that cannot tell them
  apart, e.g. the terminal theme on a palette whose colour 0 is its
  background), the separating row is kept and the header row's kind label
  carries the card's start.
- _Observed by:_ TestBackend goldens of every card kind, closed and open,
  selected and not, in which no cell of a card is a box-drawing character
  (a golden check over the cells); and the TUI stories of
  [WTA-AREQ15](WebUI-Testing-Architecture.md#wta-areq15-the-tuis-own-views-are-captured-into-storybook-from-recorded-sessions-by-key-scripts).

<a id="aat-areq2-details-are-collapsed-and-open-in-place"></a>

#### AAT-AREQ2: Details are collapsed and open in place, as in the WebUI

The view follows the WebUI feed's presentation rules
([Activity-Feed-Presentation.md](Activity-Feed-Presentation.md)): the same
four styles (AFP-AREQ4) and the same two-step disclosure (AFP-AREQ1: **rest**,
then **open**).

- At rest a card shows its header row and at most the style's clamp of
  body lines, ending in `… +N lines` (AFP-AREQ5); a coalesced group shows
  its one summary row.
- `Enter` or `Space` on the selected card opens it in place (its full output,
  text, diff, a group's members, a pipeline's stages); `Escape` or `Enter`
  again closes it (`Escape` on a closed card leaves the view, as before).
  `Tab` moves between the timeline and the Instructions Card; the cards have
  no controls of their own to tab through.
- Which cards fit and where each header sits is decided with every card at
  rest; an open card's extra rows push the cards after it down (they may
  leave the screen), so nothing above it moves. Opening moves no text that was already on screen
  (AFP-AREQ8): the header row and the rest lines keep their rows.
- A click on a card's header row toggles it.
- The style knob (the four styles) sets the defaults everywhere at once;
  opening a card is local and outlives a style change.
- _Observed by:_ TestBackend tests of rest and open for each card kind, the
  AFP-AREQ8 no-move check on the open, and the TUI stories' `open-one` and
  `full` steps (WTA-AREQ15).

<a id="aat-areq3-two-card-styles-the-same-information"></a>

#### AAT-AREQ3: Two card styles, the same information

Operator, 2026-12-05: "If it's easy, we can offer multiple styles perhaps."

- `[tui] activity-card-style = "bands" | "outlined"` (and
  `ah agent replay --viewer --card-style`) picks how cards are drawn; `bands` (AAT-AREQ1) is
  the default.
- `outlined` draws each card's same rows inside a rounded box on
  `color:base`, two rows taller; the box is `color:border_focused` when the
  card is selected, `color:warning` for an unanswered question,
  `color:accent` for the Hero Card, `color:border` otherwise.
- The style decides only this chrome: both styles lay out, clamp, open and
  close the same cards with the same header and body rows.
- _Observed by:_ the TUI stories' card style picker (WTA-AREQ15), whose
  captures are made in both styles.

<a id="aat-areq4-the-activity-view-shows-what-the-native-client-shows"></a>

#### AAT-AREQ4: The Activity view shows what the native client shows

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

Operator review of the TUI stories, 2026-12-07: lifecycle records rendered
as THOUGHT cards, and harness-internal inputs shown as the user's cards.

- The timeline draws the session's content, not Agent Harbor's bookkeeping:
  a session awaiting input (and the kind of wait), a session resumed and the
  activity heartbeat are no card (no native client draws them; the status
  row says whether the session waits).
- What the agent's harness sends as the user's turn is shown as the native
  client shows it. Claude Code's own turns are hidden: a background task's
  `<task-notification>`, the
  `[Your previous response had no visible output…]` nudge, a local
  command's `<local-command-caveat>` and
  `<local-command-stdout>`, a `<system-reminder>`. A slash command
  (`<command-name>/exit</command-name>…`) is the user's card as typed:
  `YOU WROTE /exit`.
- A background task's notification is shown under its task, as Claude Code
  shows `Agent "…" finished`: the line ends the task's card body.
- A sub-agent's task, which a recording also carries as the sub-agent's
  first user turn, is shown on the tool that gave it (its body), not as the
  user's card.
- The recorder's own acknowledgement of a tool it snapshots
  (`protocol tool result accepted for snapshot`) is no output; a Codex
  `spawn_agent`'s reply
  reads as Codex shows it, `Spawned <id> (<nickname>)`.
- _Observed by:_ the tests of `crates/ah-tui/tests/agent_activity_bands.rs`
  (the harness turns, the spawned agent, the lifecycle records, the gutter,
  the wrapping), and the parity proof of AAT-AREQ4, which reports the hidden
  turns as `hidden_by_both`.

### Visual Structure

1. **Layout**: The content is centered with margins (e.g., 2-4 spaces) from the container edges.
   - **Purpose**: Reduces visual clutter and focuses attention on the content.

2. **Hero Card (Active State)**: The active state is highlighted as a "Hero Card".
   - **Purpose**: Displays the **current, ongoing activity** of the agent (e.g. "Running tests...", "Thinking..."). It acts as a "Now Playing" indicator, ensuring the user always knows what the agent is doing right now, regardless of where they are in the history.
   - **Position**: Always docked immediately above the Instructions Card, outside the scrollable timeline area. Not rendered inline in the timeline.
   - **Forking Behavior**: When the Instructions Card is moved up into the timeline to fork the session, the Hero Card remains docked at the very bottom of the view.
   - **Style**: A band of `color:surface` like every agent card (AAT-AREQ1), with no border, no left bar and no "ACTIVE" badge — the card's position outside the scroll area and its spinner are sufficient to indicate it's the current action.
   - **Time Indicator**: Elapsed duration (e.g. `00:45`) at the right end of its header row (AAT-AREQ1). Upon completion, freezes to show the static **end time**.

3. **Activity Cards**: Events are shown as cards, bands of background colour
   (AAT-AREQ1), not boxes.
   - **Background**: The entire screen uses a controlled background color (`color:base`), applied to **entire rows**, filling margins and empty spaces; each card is a band of `color:surface`.
   - **Header**: The card's first row shows the Event Type (RAN, EDITED, THOUGHT, READ, DELETED, TASK COMPLETED) as a bold label in its role colour, followed by the summary (AAT-AREQ1).
     - **Categories**: Uses specialized category labels.
     - **Tool Execution**:
       - **Title**: "RAN" label, colored by final exit code (`color:success` for 0, `color:failure` for non-zero).
       - **Subject**: a shell tool's command line after the `$` prompt; any other tool's subject as it is: the pattern it searched for, the file or path it touched, the URL or query, a sub-agent task's description or the first line of its message, the agent an `interrupt_agent` stops (as the native clients show `Search(pattern: "pub fn")`, `Read(src/utils.rs)`; AAT-AREQ4); nothing when its event carries none, as the label names the tool already (never `RAN spawn_agent $ spawn_agent`). A shell tool without a command shows its name after the `$` prompt.
       - **Unified Command Display**: The command line itself conveys all status information — no separate pipeline badges or exit code lines. The command is displayed exactly once.
         - **Command Name Coloring**: Each command name in the command line is colored by its exit status:
           - **Success**: `color:success` (green) if the command's exit code is 0.
           - **Failure**: `color:failure` (red) if the command's exit code is non-zero.
           - **Skipped**: `color:muted` (gray) if the command was not executed (pipe broken by prior failure).
           - **Running**: `color:accent` with pulse animation if the command is currently executing.
         - **Pipeline Byte Indicators**: For pipelines (`cmd1 | 1.2 KB cmd2`), the pipe symbol `|` is drawn normally and is immediately followed by the byte count as a dim inlay hint (as IDEs inject inlay hints into code: smaller or dimmer than the command, at most a subtle background, no border, no doubled pipes), then the next command follows with normal spacing. This inline placement works correctly with multi-line pipelines. The operator (2026-11-23): "It was drawing the pipe symbol normally followed by a relatively dim text for the byte count (in human-friendly notation that rounds it to a reasonable unit and approximation when necessary). After the counter, the next command follows naturally. It looks a bit like the inlay hints that some IDE inject in code."
           - **Content**: Shows the output size in human-friendly units rounded to about two significant digits, marked `~` when rounded (e.g., `213 B`, `~1.2 KB`, `~14 KB`, `~3.4 MB`); the exact count is in the tooltip.
           - **Tooltip**: On mouse hover, displays detailed counts for **bytes**, **tokens**, and **lines**.
           - **Interaction**: Clicking the indicator opens the **Output Inspection Modal** (see [Output Inspection Modal](#output-inspection-modal)).
         - **Stop Button**: A stop button `■` is displayed for running commands.
           - **Style**: `color:dim-error` (idle/completed) or `color:error` (active/hover).
           - **Interaction**: Clicking the button terminates the designated command.
     - **File Edits**:
       - **Title**: "EDITED"
       - **Color**: `color:success` to indicate successful modification.
       - **Content**: Filename (optionally prefixed with a **Nerd Font icon**) and a git-style summary `+A -D`.
     - **File Reads**:
       - **Title**: "READ"
       - **Color**: `color:success` to indicate information retrieval.
       - **Content**: Filename (optionally prefixed with a **Nerd Font icon**) and line ranges.
     - **Deleted**:
       - **Title**: "DELETED"
       - **Color**: `color:success` to indicate successful deletion.
       - **Content**: Filenames (optionally prefixed with a **Nerd Font icon**) and a git-style summary `-D`.
     - **Thought**:
       - **Title**: "THOUGHT"
       - **Color**: `color:success`.
       - **Content**: Markdown content, including bullet lists and code blocks.
     - **User Instructions**:
       - **Title**: "YOU WROTE" for text prompts, "YOU SAID" for audio messages.
       - **Collaborative Mode**: In collaborative sessions, "YOU" is replaced by the developer's name (e.g., "JOHN WROTE", "ALICE PARKER SAID"). The display format (full name, first name, handle) is controlled by configuration.
       - **Collaborative Mode**: In collaborative sessions, "YOU" is replaced by the developer's name (e.g., "JOHN WROTE", "ALICE PARKER SAID"). The display format (full name, first name, handle) is controlled by configuration.
       - **Color**: `color:primary` for the current user. Third-party messages (teammates) use a distinct color (e.g., `color:teammate`) to distinguish them from the user's own actions.
       - **Optimistic State**:
         - When the user submits instructions, a card is immediately created in an **Unconfirmed** state.
         - **Indicator**: A small spinner indicator appears in the lower-right corner of the card.
         - **Confirmation**: Once the server acknowledges the input (via a `TaskEvent`), the card transitions to the **Confirmed** state, and the indicator is removed.
   - **Header controls**: The right end of the header row holds the duration, the time (`HH:MM`, dimmed) and the disclosure mark (`▸`/`▾`) as plain text on the card's background (AAT-AREQ1). The mark and the header row are clickable (open/close); copy is `y` on the selected card.
   - **Body**: Content is nested within the card.
     - **Commands**: For tools, the full command is displayed on the first line, prefixed with `$`.
       - **Syntax Highlighting**:
         - **Command**: `color:primary`.
         - **Operators** (`|`, `&`, etc.): `color:command-operator`.
         - **Flags** (`-help`): `color:command-flag`.
         - **Arguments**: `color:text`.
       - **Background**: The command line does not use a distinct background color, keeping it clean.
     - **Output**: Command output follows, using the same background color as the card/app to maintain the seamless look.
       - **Colors**: Standard output lines use consistent text color (`color:terminal:stdout` or `color:dim-text`) across all card types. Errors use `color:terminal:stderr`.
     - **Code Blocks** (in markdown cards):
       - **Header**: Header displaying the Language name (left) and a **Copy Button** `❐` (right).
         - **Background**: `color:code-header-bg`.
       - **Background**: Uses distinct, slightly lighter background color (`color:code-bg`) to separate code from text.
       - **Padding**: 1 line of vertical padding (top/bottom) and 1 column of horizontal padding (left/right) around the code content.
       - **Highlighting**: Code content is syntax highlighted.

### Instructions Card (Task Entry)

The Instructions Card allows the user to provide feedback, new instructions, or branch the task. It follows the shared **Task Entry TUI** specification.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md) for detailed behavior, layout, and interaction rules.

- **Context**: In the Agent Activity TUI, this card is inserted into the timeline.
- **Submission Behavior**:
  - When the user submits a prompt (via Enter or the GO button), the following sequence occurs:
    1. A **User Instructions** card is immediately created in the timeline in an **Unconfirmed** state (optimistic UI).
    2. The task entry text area is **cleared** to prepare for the next input.
    3. The action bar buttons (GO, OPTIONS) are replaced with a **STOP** button to allow canceling the agent's execution.
  - The STOP button remains visible while the agent is processing. Once the agent completes its turn or is stopped, the action bar returns to showing GO and OPTIONS buttons.
- **Forking**: Moving the card up/down (`keys:move-to-previous-snapshot`/`keys:move-to-next-snapshot`) changes the fork point for the new instructions.
  - **Forking Tooltip**:
    - **Trigger**: Displayed immediately when the mouse hovers over the whitespace between two activity cards.
    - **Content**: "Click here to fork".
    - **Style**:
      - **Text**: `color:tooltip`
      - **Background**: `color:tooltip-bg`
      - **Position**: Appears on top of other content, positioned relative to the card's right-side buttons as shown in the `Terminal Activity Layout` example above.
    - **Behavior**:
      - **Expiration**: The tooltip automatically hides after **5 seconds** of mouse inactivity.
      - **Interaction**: Clicking the tooltip moves the **Instructions Card** to the insertion point between the two cards, enabling the user to fork the session from that specific point (equivalent to keyboard positioning).

### Footer

The footer is the session viewer's status bar, the same row in this view and
in the native view:
[Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md) specifies its
segments, labels, colors, drop order, the overlays that replace it (the
incremental-search footer, the fork tooltip) and the popups its segments open.

### Context Sidebar

`keys:toggle-context-sidebar` (`F2`) toggles a sidebar on the right listing the
files loaded into the agent's context, grouped by why they were loaded
(`agents_md`, `referenced_guide`, `requested`), and,
(2026-11-04), the context breakdown of
[LLM-Request-Capture.md § LRC-AREQ4](LLM-Request-Capture.md#lrc-areq4), fetched
when the sidebar opens (never pushed): the same content as the status bar's
`N% ctx` popup, with its files and their line ranges replacing that grouping
once the answer arrives.

### Changes Pane

Decided (operator, 2026-11-18; aligned with the WebUI 2026-11-19). In a Manager conversation and in a branch
session, `keys:toggle-changes-pane` shows the changes sidebar on the
right, as the WebUI's
([Task-Details-Review-Sidebar.md → RS-AREQ9..RS-AREQ14](Task-Details-Review-Sidebar.md#rs-areq9-requirements-are-a-tab-of-their-own-and-come-first)
own its content): the Requirements, Specs, Implementation Details, Tests and
Code tabs (`Tab` / `Shift+Tab`; renamed and reordered and the "Needs you" strip
removed on 2026-11-18/19, RS-AREQ9 and RS-AREQ12), in the scope of the session.
On the Requirements tab, `keys:approve-areq`, `keys:reword-areq` (an inline edit
in the Task Entry text area), `keys:reject-areq` and `keys:comment-areq` act on the selected
proposed AREQ, and `keys:cycle-changes-grouping` cycles the grouping (per
milestone, per commit) in a branch session; the keys are assigned in
[TUI-Keyboard-Shortcuts.md](TUI-Keyboard-Shortcuts.md) (the **Conversations and
AREQs** group). The pane and the Context Sidebar share the right column; opening
one closes the other.

### Real-Time Behavior

- Cards slide in from the bottom.
- The view automatically tracks the newest event when the user hasn't scrolled up.
- Scrolling to the bottom of the activity stream automatically activates the auto-follow behavior.
- "Hero Status" (current action) can stick to the bottom of the view if the user scrolls up to review history.

### Inline Blocking-Question Card

> **Fidelity (AFID-AREQ1, AFID-AREQ4):** the card must carry everything the native
> question screen shows: question text, every option with its description and
> preview, the recommended option, single/multi-select, and the free-text
> field. Permission prompts get the same treatment (action, command or path,
> choices, and the recorded decision). See
> [Activity-View-Fidelity.md](Activity-View-Fidelity.md#native-states).

A synchronous, blocking `agentQuestion` (the third-party agent asked the user a question through
its own mechanism and **blocked its own turn** until answered — see
[Agent-Question-Automation.md](Agent-Question-Automation.md)) is rendered as an **inline,
answerable card in the activity timeline** when the question's category is **not** in the task's
`--auto-answer` set. There is precedent for interactive answering in the sudo-approval flow, but
that is a modal prompt; this card is **inline in the timeline**, in place, keyed off the
proposed `SessionEvent::AgentQuestion` event:

- Header label **"AGENT QUESTION"** in the **blocked** accent (`color:warning`), on a band of
  `color:surface_attention` rather than `color:surface` (AAT-AREQ1: no border, no left bar) —
  the agent is **stopped** waiting for this answer, not merely reporting progress.
- The card body renders the prompt and, per the question kind, a selectable option list
  (single/multi-choice with the cursor/selection model used elsewhere in the TUI), a free-text
  input line, or a y/n confirmation.
- The user answers **in place** (arrow/enter for choices, typed text + enter for free-form, y/n
  for confirmation); on submit the answer is delivered through `Session::deliver` and the agent
  **unblocks and continues**. The submitted answer then renders as a normal "YOU RESPONDED"
  entry in the timeline.
- A dedicated input minor mode governs focus while the card is active (analogous to
  `MODAL_NAVIGATION_MODE` but scoped to the inline card); see §4 Input Minor Modes.

**Inbox-on-stop.** If the session **stops / goes dormant** on an unanswered blocking question,
it is routed to the **Input-Required inbox** exactly like a session whose agent **ended its
turn** awaiting user action — reusing the `SessionAwaitingInput` → blocked-bucket / `WebUiInbox`
routing in [Notification-Routing.md](Notification-Routing.md). It sorts into the **blocked
(agent stopped)** bucket ahead of async feedback requests. Answering it (inline once reopened,
or from the inbox surface) delivers through the same `Session::deliver` path, resuming the
session if dormant.

### Dimmed / Discarded Events

When a session is forked (by moving the Instructions Card up), events below the fork point are rendered in a "Dimmed" state:

- **Text/Icons**: `color:dim-text`, kind labels included.
- **Background**: The card keeps its `color:surface` band (AAT-AREQ1), but content lacks vibrant coloring.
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
  SVSB-AREQ14): the bell with its count, `🔔 N`, the count of inbox items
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
  question card is shown above the Instructions Card, with the manager's draft when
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
session-viewer controls that were previously shown as inline footer chips —
`F1 Dashboard`, `F2 Context`, `Alt+↑↓ Select`, `Ctrl+↑↓ Fork` — plus the
runtime view-switch controls `F4` (switch native ⇄ Agent Activity UI), `F6`
(view switcher), and `Ctrl+Shift+T` (sandbox execution follower). Key labels are
sourced from the live keymap so user overrides are reflected. `?` opens the
modal from the timeline/control focus (while the Instructions input is focused,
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

- **Card Selection**:
  - **keys:navigate-up / keys:navigate-down**: Move selection focus between Activity Cards.
    - **Off-screen Behavior**: If the currently selected card is outside the visible viewport, pressing `keys:navigate-down` selects the **topmost visible card**, and pressing `keys:navigate-up` selects the **bottommost visible card**. This ensures the selection "enters" the screen from the appropriate edge.
  - **keys:activate-current-item** (Enter) or Space: Open or close the selected card in place (AAT-AREQ2); Escape closes it.

- **Forking (Instructions Card)**:
  - **keys:move-to-previous-snapshot / keys:move-to-next-snapshot**: Move the **Instructions Input Card** up or down in the timeline to select a fork point.
    - **Off-screen Behavior**: If the Instructions Card is currently docked or positioned outside the visible viewport, pressing `keys:move-to-next-snapshot` moves it to the **topmost visible insertion point**, and pressing `keys:move-to-previous-snapshot` moves it to the **bottommost visible insertion point**.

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

Active when the activity timeline is focused (default state).

- **Navigation**:
  - `keys:move-to-previous-line`, `keys:move-to-next-line`: Select previous/next activity card.
  - `keys:scroll-up-one-screen`, `keys:scroll-down-one-screen`: Scroll the timeline view page by page.
  - `keys:move-to-beginning-of-document`, `keys:move-to-end-of-document`: Jump to the first/last activity event.
  - `keys:move-to-previous-snapshot`, `keys:move-to-next-snapshot`: Move the Instructions Card up/down to select a fork point.
- **Disclosure** (AAT-AREQ2):
  - `keys:activate-current-item` (Enter), Space: Open or close the selected card in place.
  - Escape: Close the selected card.
- **Search**:
  - `keys:incremental-search-forward`: Open the forward direction incremental search overlay.
  - `keys:incremental-search-backward`: Open the backward direction incremental search overlay.
- **System**:
  - `keys:copy`: Copy the content of the selected card.
  - `keys:stop`: Pause/Stop the agent execution.
  - `keys:share-session`: Open the [Share Popup](#share-popup) for this session.

### 4.2 `DRAFT_TEXT_EDITING_MODE`

Shared with Task Entry. Active when the Instructions Card text area is focused.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#41-draft_text_editing_mode) for the complete list of text editing operations.

**Note**: Operations not handled by this mode (e.g., `keys:move-to-previous-snapshot` for forking) fall through to `ACTIVITY_STREAM_MODE`.

### 4.3 `DRAFT_TEXTAREA_TO_BUTTONS_MODE`

Shared with Task Entry. Handles the transition from Text Area to Action Bar.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#42-draft_textarea_to_buttons_mode).

### 4.4 `DRAFT_BUTTON_NAVIGATION_MODE`

Shared with Task Entry. Active when an Action Bar button is focused.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md#43-draft_button_navigation_mode).

### 4.5 `CONTROL_BOX_MODE` (removed)

Cards have no control box since AAT-AREQ1 (2026-12-05); their disclosure and
copy are keys of `ACTIVITY_STREAM_MODE`. The section number is kept so the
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
- **View switching**: `F4` switch native ⇄ Agent Activity UI • `F6` view
  switcher • `Ctrl+Shift+T` sandbox execution follower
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
(`keys:toggle-agent-activity-ui`) or by clicking the switch affordance in the
status bar, which names its destination
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)) —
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
