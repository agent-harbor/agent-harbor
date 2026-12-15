## TUI — Product Requirements and UI Specification

### Summary

The TUI provides a terminal-first dashboard for launching and monitoring agent tasks, integrated with terminal multiplexers (tmux, zellij, screen). It auto-attaches to the active multiplexer session and assumes all active tasks are already visible as multiplexer windows.

It has two kinds of window ([Window Kinds](#window-kinds-pinned-and-manager)): the **manager window** (`ah tui`), the terminal's counterpart of the WebUI's task details page with the sessions sidebar on the left and the details sidebar on the right, and the **pinned window** (`ah <agent>`, a task's window), one session without the sessions sidebar. Both show the session column of [Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md#the-session-column).

The TUI is built with **Ratatui**, a Rust library for building terminal user interfaces, along with specialized ecosystem crates:

- **ratatui**: Core TUI framework for rendering and layout
- **tui-textarea**: Advanced multi-line text editing with cursor management
- **tui-input**: Single-line input handling for modals and forms
- **crossterm**: Cross-platform terminal manipulation and event handling

See docs/research/TUI for helpful information for developing with Ratatui.

The TUI follows the WebUI's product rules where both show the same data; in particular it shows money as the WebUI does ([WebUI-PRD.md § WUI-AREQ1](WebUI-PRD.md#wui-areq1), operator's decision of 2026-10-13, amended 2026-11-25): where a cost matters, in subscription-equivalent dollars, with API-rate equivalents only in detail popups and labelled as such. The session viewer status row's cost and spending-rate widgets and the cost popup they open ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md) SVSB-AREQ6 and SVSB-AREQ10) are where the TUI shows it; the WebUI shows them too. Other TUI surfaces, such as the inbox, keep time-based signals.

Backends:

- REST: Connect to a remote REST service and mirror the WebUI experience for task creation, with windows created locally (or remotely via SSH) for launched tasks.
- Local: Operate in the current directory/repo using the SQLite state database for discovery and status.

## Terminal State Management

The TUI properly manages terminal state to ensure clean restoration:

- **Keyboard Enhancement Flags**: Uses Crossterm's keyboard enhancement flags for improved input handling
- **State Tracking**: Tracks raw mode, alternate screen, and keyboard flags for proper cleanup
- **Panic Safety**: Implements panic hooks and signal handlers to restore terminal state on crashes
- **Graceful Exit**: Ensures terminal returns to normal state regardless of exit method (ESC, Ctrl+C, panic). All calls to process:exit calls must be wrapped in a helper that performs the necessary state restoration.

### Auto-Attach, Multi-Dashboard Concurrency, and Window Model

- On start, `ah tui` connects to the local resident daemon over local IPC/UDS (triggering auto-daemonization if the daemon is not already running).
- The TUI has two kinds of window ([Window Kinds](#window-kinds-pinned-and-manager)): a **manager window** of all sessions, which `ah tui` starts, and a **pinned window** of one session, which `ah <agent>` and a task launch start.
- **Multiple Concurrent Dashboards**: Users can launch multiple independent manager windows (`ah tui`) across terminal windows, tabs, or tmux sessions. Every instance connects to the local daemon, receiving live events without redundant upstream polling or state divergence.
- The TUI auto-attaches to the configured multiplexer session (creating one if needed) and launches the manager window in a single multiplexer window initially. Existing task windows are left intact.
- The manager window (`ah tui dashboard`, the process `ah tui` runs inside the multiplexer) is the main interface for task management.
- Launching a new task from the manager window opens **one pane per session, running a pinned
  window** (TWK-AREQ2; [Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md)): the
  agent's native TUI and the Agent Activity view, switchable at run time. Where that pane
  goes — a new window, or a split beside the manager window — follows the launch split mode
  (`t`/`s`/`h`/`v`, below). No second pane is opened for a shell or an editor.
- A terminal, a VCS changes viewer and an editor in the task's workspace are one keystroke
  away from the session TUI instead ([Task Window and Workspace Tools](#task-window-and-workspace-tools)).
- The multiplexer provides the windowing environment; the manager window coordinates task creation and monitoring across windows.

### Window Kinds: Pinned and Manager

✓ Approved 2026-12-12 by the operator (relayed by agent-upgrades). The
operator, 2026-12-09: "OK, the current TUI design is a good
enough starting point, so let's make it official. Please note that there will
be two types of TUI windows (pinned to a particular session or acting a
manager of all sessions). The pinned ones will lack the left sidebar.
`ah <agent>` starts a pinned TUI. `ah tui` should start the new design that
resembles the task details page"; and: "When it doubt how something should
work, follow the design of the task details page in WebUI. It would be nice to
have buttons for managing the sidebars with the same behavior as in the
webui". The design's rationale and mockups are
[TUI-Activity-Design-Directions.md §23–§29](Design-System/TUI-Activity-Design-Directions.md#23-round-4-what-changed)
(version (a) "nested" is the pinned window, version (b) "multiplexer" the
manager window) and the Storybook `TUI/Design Directions 4` stories. Both
windows draw the same session column
([Agent-Activity-TUI-PRD.md → The Session Column](Agent-Activity-TUI-PRD.md#the-session-column),
AAT-AREQ6..AAT-AREQ16), the same status bar
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md)) and the same
theme and fallback ladder ([TUI-Color-Theme.md](TUI-Color-Theme.md)
TCT-AREQ3, TCT-AREQ4).

<a id="twk-areq1"></a>

#### TWK-AREQ1: Two kinds of window

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- A **pinned window** shows one session for its whole life: a title bar, the
  session column, the right sidebar, the status bar. It has no left (sessions)
  sidebar and no left sidebar button.
- A **manager window** shows every session the user can see, as the WebUI's
  task details page does: a top bar, the left sessions sidebar, the session
  column of the selected session in the centre, the right sidebar, the status
  bar.
- _Why:_ the operator's decision above. _Observed by:_ TestBackend goldens of
  both windows at 120x40 and 160x48 in which the pinned window draws no
  sessions sidebar and no left button, and the manager window draws both
  sidebars.

<a id="twk-areq2"></a>

#### TWK-AREQ2: How each kind is started

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

| Started by                                                                                                            | Window  |
| :-------------------------------------------------------------------------------------------------------------------- | :------ |
| `ah <agent> …` with a terminal ([CLI/direct-launchers.md](CLI/direct-launchers.md#the-session-viewer))                | pinned  |
| `ah agent start` in interactive mode with a terminal ([CLI/server.md → ah agent start](CLI/server.md#ah-agent-start)) | pinned  |
| a task launched from a manager window or the dashboard (the task's window, [TWT-AREQ1](#twt-areq1))                   | pinned  |
| `ah session attach <SESSION>` ([CLI/session.md](CLI/session.md#ah-session-attach))                                    | pinned  |
| `ah tui`, `ah tui dashboard`, and bare `ah` when `ui = "tui"` ([CLI/tui.md](CLI/tui.md))                              | manager |

- A pinned window opens on the view its launch chose (`--agent-ui-style`:
  `native` the agent's TUI, the default for `ah <agent>`; `ah` the session column;
  [Agent-Activity-TUI-PRD.md → SessionViewer Relationship](Agent-Activity-TUI-PRD.md#sessionviewer-relationship)).
  A manager window opens on the session column (the home state below:
  a new conversation).
- _Observed by:_ a test per row that captures the started process's first
  frame (TestBackend or a recorded PTY) and finds the layout of its kind.

<a id="twk-areq3"></a>

#### TWK-AREQ3: The pinned window

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- **Title bar** (row 0, the chrome surface): the session's static state mark
  (AAT-AREQ13), its title, `∙` the workspace, `∙` the agent; at the right the
  working clock, then the right sidebar button `◨` (TWK-AREQ7) at the row's
  end.
- **The session column** takes the rest of the width above the status bar.
- **The right sidebar** (hidden at first): when shown it takes 46 % of the
  width on the right, the column keeping the rest; its tabs are Context, the
  Changes tabs, then each opened item
  ([Agent-Activity-TUI-PRD.md → The Right Sidebar](Agent-Activity-TUI-PRD.md#the-right-sidebar-context-changes-and-opened-items)).
- **Status bar** (the last row): SVSB's template, with `n New conversation`
  only under Agent Harbor's own multiplexer (SVSB-AREQ18).
- _Observed by:_ a TestBackend golden of the `sidebar` state: a click on a
  path in the column shows the sidebar at 46 % with the path's diff, and the
  column's cells left of it are unchanged in content.

<a id="twk-areq4"></a>

#### TWK-AREQ4: The manager window is the task details page

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- **Top bar** (row 0, the chrome surface): the left sidebar button `◧` at the
  row's start; `agent harbor › workspace › title` (the hamburger menu of
  destinations on `agent harbor`, TDP-AREQ8); the task's static state mark
  with the deliverables as a waterline and `N of M`; the priority pips; the
  agent; `Ctrl+K search`; the right sidebar button `◨` at the row's end.
  Row 1 is empty (no activity strip, AAT-AREQ6).
- **Left sidebar (sessions)**: the fleet tiles (sessions, tok/s) and `+ New`;
  the filter box; Conversations, then Active branches, each row with its
  static state mark, its title and its sub-session count, the selected one on
  the hover surface; History with its count. Its rows and order are the
  WebUI's tree ([WebUI-PRD.md → WHOME-AREQ2](WebUI-PRD.md#whome-areq2-the-left-sidebar-is-a-tree-conversations-then-active-branches);
  [TUI-Dashboard-MVP.md → R13](TUI-Dashboard-MVP.md#r13-conversations-and-active-branches-head-the-tree-decided-2026-11-18-and-2026-11-19)).
  Selecting a row (a click, or `Enter`) shows that session in the centre.
- **Centre**: the selected session's column (AAT-AREQ6); on start, the new
  conversation of [Home: the Conversation Layout](#home-the-conversation-layout).
- **Right sidebar (details)**: the Requirements, Specs, Implementation
  Details, Tests and Code tabs with count pills (RS-AREQ9); the filter; the
  task's state mark; `N files changed +A −D`; each file with `A`, `M` or `D`
  and its counts; the context files; a clicked path opens its diff below the
  list, its file row selected
  ([Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md),
  [Design-System/WebUI/right-sidebar.md](Design-System/WebUI/right-sidebar.md)).
- **Status bar**: SVSB's template; its contextual hints follow the focus
  (send and newline in the composer; open and back in a sidebar; a link's
  hint).
- _Observed by:_ TestBackend goldens of the manager window at 160x48 and
  120x40 in the states of the parity scenario (TWK-AREQ5's map row by row),
  and the Storybook parity stories beside the `mux4` mockups.

<a id="twk-areq5"></a>

#### TWK-AREQ5: Where the specs are silent, the WebUI's task details page decides

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- Where the TUI specs leave a behaviour open, both windows behave as the
  WebUI's task details page does, as its owning specs state:
  [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) (TDP-AREQ1..26),
  [WebUI-PRD.md → Home](WebUI-PRD.md#home-the-conversation-page) (WHOME-AREQ1..9),
  [WebUI-Design-Brief.md → One layout on every page](Design-System/WebUI-Design-Brief.md#one-layout-on-every-page-wui-sh-10-wui-sh-11)
  (WUI-SH-10..12), and the element briefs
  [top-bar.md](Design-System/WebUI/top-bar.md) (TOP),
  [left-sidebar.md](Design-System/WebUI/left-sidebar.md) (LSB),
  [right-sidebar.md](Design-System/WebUI/right-sidebar.md) (RSB),
  [task-details.md](Design-System/WebUI/task-details.md),
  [instruction-card.md](Design-System/WebUI/instruction-card.md),
  [status-bar.md](Design-System/WebUI/status-bar.md) and
  [activity-feed-gui.md](Design-System/WebUI/activity-feed-gui.md).
- **Terminal adaptations**, which hold wherever a WebUI rule is followed:
  - a click is also a keyboard gesture: select the target and press `Enter`
    (a double click: `Shift` with the target's key);
  - a tooltip is the status bar's left hint while the target is pointed at
    or selected;
  - widths in pixels are widths in columns (TWK-AREQ6);
  - a setting saved in the browser is saved in the user's state directory
    (per machine), under the same name;
  - motion follows AAT-AREQ14: a width or a size never animates; what the
    WebUI animates in size happens at once, and what it fades eases in
    colour;
  - a modal dialog is an overlay with a thin border (AAT-AREQ8); `⌘` is
    `Ctrl`;
  - a pinned window has no left sidebar: a WebUI rule about it, or about the
    two sidebars together, applies to the right one alone.
- **The element map.** Every element of the task details page has its
  counterpart:

| WebUI element                                            | Pinned window                                         | Manager window                                      |
| :------------------------------------------------------- | :---------------------------------------------------- | :-------------------------------------------------- |
| Top bar: sidebar toggles                                 | right button `◨` at the title bar's end               | `◧` at the top bar's start, `◨` at its end          |
| Top bar: crumbs, title                                   | title bar: title, workspace, agent                    | `agent harbor › workspace › title`                  |
| Top bar: pie (state and progress)                        | the title bar's static state mark                     | static state mark, deliverables waterline `N of M`  |
| Top bar: priority                                        | (not shown)                                           | `▪▪▫` pips                                       |
| Top bar: active agents                                   | the agent                                             | the agent's name                                    |
| Top bar: search (`⌘K`)                                   | (the outer multiplexer's)                             | `Ctrl+K search`                                     |
| Activity strip                                           | (none)                                                | (none; the row is space)                            |
| Left sidebar: tiles, `+ New`, filter                     | (none)                                                | tiles, `+ New`, filter                              |
| Left sidebar: rows with pie rings                        | (none)                                                | rows with static state marks                        |
| Question strip (TDP-AREQ22)                              | rows at the top of the column, opening into the form  | the same                                            |
| Sticky user message (FST-B-30)                           | the pin, under the questions                          | the same                                            |
| Feed: prose, human messages                              | prose with its time right; the user's band            | the same                                            |
| Feed: work strip, tool rows                              | consecutive `◆ Verb subject` rows, meta and `▸` right | the same                                            |
| Feed: pipelines (FST-B-20..23)                           | AAT-AREQ16                                            | the same                                            |
| Feed: expand one level in place                          | the well: an empty row, the band, an empty row        | the same                                            |
| Feed: running row with elapsed and Stop                  | a dock line: swell, activity, subject, output, secs   | the same                                            |
| Instructions Card: composer (grows upwards)              | the composer under the dock                           | the same                                            |
| Card: view switch GUI / TUI / LLM                        | status bar centre: `TUI` (menu: AH / native), `LLM`   | the same                                            |
| Card: chips (model, cost, rate, context, halts, changes) | status bar right                                      | the same                                            |
| Card: Go / Stop                                          | `⏎ Send` / `Stop` inside the composer                 | the same                                            |
| Right sidebar: tabs with count pills                     | the Changes tabs, beside Context and opened items     | Reqs Specs Impl Tests Code, count pills             |
| Right sidebar: changed files, diff, context files        | the sidebar's tabs                                    | the file list, the diff below it, the context files |
| Clickable identifiers (TLINK, CLK)                       | underlined; `Enter` or a click opens in the sidebar   | the same                                            |
| Status bar: inbox, next, new, shortcuts, hints           | `◉ N`, `Alt+]`, `n`, `?`, the focus's hint            | the same                                            |

- _Observed by:_ the Storybook parity stories (TWK-AREQ5's map is their
  checklist: each row a named capture of the real TUI beside the WebUI
  story), and review of every new TUI requirement against this rule.

<a id="twk-areq6"></a>

#### TWK-AREQ6: Narrow terminals

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

The WebUI's widths (WUI-SH-12: both sidebars beside the centre from 808 px,
one at a time below it, full-screen overlays below 584 px) in columns:

| Columns | Manager window                                                                                                                                                         | Pinned window                           |
| :------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------- |
| ≥ 150   | both sidebars beside the centre: the sessions sidebar 30 columns, the right sidebar 44                                                                                 | the right sidebar takes 46 % when shown |
| 80–149  | one sidebar at a time beside the centre (the right one 38 columns): the window starts with the sessions sidebar folded to its rail, and showing either hides the other | the same as at ≥ 150                    |
| < 80    | a button opens its sidebar as a full-screen overlay under the top bar, named after it (`Sessions`, `Details`) with `Close Esc` at its right; `Esc` closes it           | the same, under the title bar           |

- The width never changes the user's saved choice (TWK-AREQ7): widening the
  terminal shows again the sidebars the user had shown.
- **The sessions rail.** In the manager window at 80 columns or more, a
  hidden sessions sidebar folds to a rail 4 columns wide instead of leaving
  nothing (operator, 2026-12-09: "keep the sidebar with labels displayed on
  mouse over"). The rail has one row per session, in the sidebar's order
  (Conversations, then Active branches), with a blank row between them. Each
  row is the session's static state mark (AAT-AREQ13), and the selected
  session sits on the hover surface. When the rows do not fit, the last one is
  `+N`.
  - When the pointer rests on a rail row, its label shows on that row,
    beside the rail and over the centre: the session's name and state on the
    TUI menu's current-item surface (reverse video without colour). It shows
    at once and goes when the pointer leaves (AAT-AREQ14). Keyboard focus on
    a rail row (`Tab` into the rail, then the arrows) shows the same label.
  - A click on a row selects that session (TWK-AREQ8), and `◧` shows the
    sidebar.
  - The right sidebar and the pinned window have no rail. Under 80 columns
    the table's overlays apply.
- As the room narrows, the status bar gives up widgets by priority
  (SVSB-AREQ15) and the column keeps its order; the smallest supported
  terminal is 80x24.
- _Observed by:_ TestBackend tests that resize one scenario through 160, 120
  and 70 columns and assert each row of the table (at 120: opening the
  sessions sidebar hides the right one, and the right one again hides the
  sessions sidebar), and that widening back restores the saved choice. A
  TestBackend test at 120x40 and 160x48 with the sessions sidebar hidden
  finds the rail: 4 columns, one mark per session, the selected row on the
  hover surface. A mouse move onto a row draws its label, and a move away
  clears it. As a negative control, hiding the right sidebar leaves no
  column of it.

<a id="twk-areq7"></a>

#### TWK-AREQ7: Sidebar buttons that behave as the WebUI's toggles

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

The WebUI's toggles ([WebUI-PRD.md → WHOME-AREQ3](WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it),
[top-bar.md TOP-5, TOP-66, TOP-69](Design-System/WebUI/top-bar.md#22-sidebar-toggles),
LSB-32, LSB-34, RSB-46, RSB-47, WUI-SH-11), with the terminal adaptations of
TWK-AREQ5:

- **Placement.** The manager window draws the left button `◧` at the start of
  its top bar and the right button `◨` at its end; the pinned window draws
  only `◨`, at its title bar's end. Each is three cells (the glyph with one
  cell of padding each side; `[` and `]` in ASCII, AAT-AREQ13) and keeps its
  place at every width.
- **States.** A sidebar is _hidden_, _shown_ (its last width) or _maximized_
  (the window's width beside the other sidebar's button). Its button is off
  while its sidebar is hidden (the meta ink on the bar), on while it is
  shown (bold in the link colour on the hover surface), and on and reversed
  (the hover surface in the link colour) while it is maximized; AAT-AREQ15
  gives the other rungs. A hidden right sidebar leaves no rail, strip or
  border, and the centre takes its columns (RSB-47). A hidden sessions
  sidebar folds to its rail (TWK-AREQ6). This departs from LSB-34 by the
  operator's choice.
- **Gestures.** From hidden, a click shows it. From shown, a click hides it
  and a double click maximizes it. From maximized, a click restores it and a
  double click hides it. A double click acts once: its first click does not
  also toggle. Showing or maximizing one sidebar restores the other to shown
  if it was maximized. Changes happen at once (AAT-AREQ14).
- **Keys.** `keys:toggle-sessions-sidebar` (`F8`) and
  `keys:toggle-changes-pane` (`F9`) are the left and right buttons' click;
  `keys:toggle-sidebar-fullscreen` (`Shift+F8`) and
  `keys:toggle-right-sidebar-fullscreen` (`Shift+F9`) their double click
  ([TUI-Keyboard-Shortcuts.md](TUI-Keyboard-Shortcuts.md)). In the live
  recorder's native view they follow the leader, as its other keys do.
  `F8` in a pinned window says "This window has no sessions sidebar" in the
  status bar and does nothing else.
- **Maximized content.** The maximized sessions sidebar reflows its rows into
  cards (WHOME-AREQ3); the maximized right sidebar gives its diff and lists
  the width (RSB-46).
- **Opening an item shows the right sidebar.** A path or another clickable
  identifier opened from the column shows the right sidebar if it was hidden
  (WUI-SH-11), without changing the saved choice.
- **The choice is remembered** per sidebar (`ui.sidebar.left`,
  `ui.sidebar.right`) in the user's state directory, separately for each
  window kind; only a button or its key changes it. First run: the manager
  window shows both sidebars (WUI-SH-10), the pinned window hides its right
  one.
- _Observed by:_ a unit test of the toggle state machine (every state, click
  and double click, the other sidebar's button while one is maximized); a
  TestBackend test that a click on a path shows a hidden right sidebar; a test
  that the choice survives a restart and a narrow start.

<a id="twk-areq8"></a>

#### TWK-AREQ8: A window keeps its kind; only the manager changes its session

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- A pinned window keeps its session and its kind until it closes. Inbox Next
  in a pinned window focuses the target's own pane or opens one per the
  launch split mode; it never switches the pinned window's session
  ([Agent-Activity-TUI-PRD.md → What Next does to the screen](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line)).
- A manager window shows the session selected in its sessions sidebar; Next
  selects the target there and shows it in the centre, as the WebUI's Next is
  a route change on the same page (TDP-AREQ1, TDP-AREQ14).
- **Between the kinds.** Neither window turns into the other. From a manager
  window, "Open in its own window" (the session row's menu and the command
  palette; no default key) focuses the session's pinned window when one is
  open (its pane marker, `@ah_attach_session` on tmux) or opens one per the
  launch split mode. From a pinned window, `keys:focus-dashboard` (the leader,
  then `F1`) focuses the manager window inside Agent Harbor's tmux layout, as
  it focuses the dashboard today, and opens none elsewhere.
- _Observed by:_ a test that Next in a pinned window under no multiplexer opens
  a new pane and leaves the window's session unchanged; a test that Next in a
  manager window changes the selected sidebar row and the centre.

<a id="twk-areq9"></a>

#### TWK-AREQ9: Both windows show the session's TUI, its LLM traffic or the column

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

- The status bar's centre (SVSB-AREQ21) switches the centre of both windows
  between the session column (Agent Harbor), the agent's own TUI (the native
  view) and the LLM traffic view, as the WebUI's GUI / TUI / LLM switch does
  (TDP-AREQ11, TDP-AREQ24). Switching leaves the sidebars alone (TDP-AREQ16).
- In a manager window the agent's own TUI is rendered from the session's
  recorded terminal stream, as the WebUI's TUI view is, so it needs no local
  process; keys typed into it reach the agent as they do from the WebUI's TUI
  view. A session without a native view
  (a structured-only ACP session) has no native entry in the TUI menu.
- _Observed by:_ a TestBackend test that switches a manager window's centre
  through the three views and compares the sidebars' cells before and after.

### Task Window and Workspace Tools

☐ Proposed (2026-10-23). A task's window shows the session and nothing else, so the
session keeps the whole screen area. The tools a developer reaches for while an agent
works are opened from the session TUI on demand.

The operator's request (2026-10-23, verbatim): "always open just the agent harbor session
TUI, but to offer shortcuts in that TUI for opening a terminal in the task branch, another
shortcut for opening a configured VCS changes viewer (e.g. lazy git), another shortcut for
opening a configured editor … The shortcuts can be listed in the agent harbor session
status bar".

<a id="twt-areq1"></a>

#### TWT-AREQ1: A task window runs only the session TUI

Launching a task opens one pane, running the session TUI; no shell or editor pane is
opened beside it. _Why_: the session keeps the whole screen area, and the tools are a
keystroke away (TWT-AREQ2). _Observed_: `ah task` under tmux creates one pane per task
window, marked `@ah_attach_session`.

<a id="twt-areq2"></a>

#### TWT-AREQ2: One key each for a terminal, a changes viewer and an editor

From the session TUI, `keys:open-workspace-terminal`, `keys:open-workspace-changes` and
`keys:open-workspace-editor` open (or focus, when already open) a terminal, the configured
VCS changes viewer and the configured editor in the task's workspace, in the session's
runtime context, with the user's own rights. They are mnemonic followers of the leader
(`Ctrl+6 t`, `Ctrl+6 g`, `Ctrl+6 e`; [ah-agent-record.md §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)
LRK-AREQ2), so no bare key is taken from the agent; the operator chose `t` for the
terminal on 2026-11-17, and the switch to the AH TUI moved to leader `Tab`. The
post-record viewer has no leader and the `.ahr` replay viewer's leader opens only its
popups (LRK-AREQ9), so both open the tools from their status-bar chips. _Why_: the operator's request above.
_Observed_: pressing the key twice leaves one tool pane, focused; the tool's working
directory is the session's workspace. A tool whose pane opens but cannot be marked, so that a
later press cannot find it again, stays open, and the viewer says so on the status row (the tool
opened but cannot be refocused) as well as in its log (operator, 2026-12-03).

<a id="twt-areq3"></a>

#### TWT-AREQ3: The keys are listed in the status bar

The session viewer's status row shows one clickable chip per configured tool, with its key
from the live keymap ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md),
widget `tools`). _Why_: with no second pane in the window, the status row is where the
tools are discovered. _Observed_: with only `terminal` and `editor` configured the row
shows `t Shell  e Editor` among its contextual shortcuts, the leader named once by the caption
at the row's right end (SVSB-AREQ14), and a click on a chip does what its key does, without the
leader.

The tools:

| Tool               | Opens                                                         | Key (`keys:`)                   | Configured by              |
| ------------------ | ------------------------------------------------------------- | ------------------------------- | -------------------------- |
| **Terminal**       | An interactive shell in the task's workspace                  | `open-workspace-terminal` (`t`) | `workspace-tools.terminal` |
| **Changes viewer** | A VCS changes viewer on the task's branch (e.g. `lazygit`)    | `open-workspace-changes` (`g`)  | `workspace-tools.changes`  |
| **Editor**         | The configured editor on the workspace (e.g. `nvim`, `emacs`) | `open-workspace-editor` (`e`)   | `workspace-tools.editor`   |

The three followers are shown in the session TUI's status bar as clickable chips
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md), widget `tools`); a tool with no
command configured has no chip and its key reports "not configured" with the key to set.

**Where the tool runs.** In the task's workspace — the session's branch checkout — and in
the same runtime context as the session: on the same machine, inside the same devcontainer
or VM, on the same remote executor. It runs with the user's own rights, not under the
agent's sandbox policy: it is the user's tool, opened next to the agent's work. Every
tool runs through one entry, `ah session run <SESSION_ID> -- <command>`
([CLI/session.md → ah session run](CLI/session.md#ah-session-run)), which knows the
session's runtime: a local session runs the command where its agent sees the workspace
(a session whose workspace is bound over the source path — a ZFS or Btrfs clone, or on
Linux an AgentHarborFS branch made through the kernel transport — in the same
path-preserving view, at the source path, where `sudo` is unavailable; any other
AgentHarborFS session, interpose or off Linux, in the branch directory its agent works
in, with no namespace; any other session in its workspace directly), a
devcontainer or VM session inside the container or VM, and a remote session on its
executor over the session's existing terminal channel (the attach WebSocket of
[Self-Hosted-Fleet.md §3.5](Self-Hosted-Fleet.md#35-session-commands-attach-and-multiplexer-placement)),
so no SSH details are needed. The multiplexer pane is always local; the tool runs where
the workspace is. `ah session run` runs a command in a local session today, and refuses
remote, devcontainer and VM sessions as not supported yet; the workspace tools are its
first required use.

**Where it opens.** `workspace-tools.placement`:

- `new-window` (default): under an external multiplexer (tmux, zellij, WezTerm, Kitty,
  …) the tool opens in a new window named after the session and tool, so the session pane
  keeps its size; it goes through the multiplexer abstraction
  ([TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md)).
  With no external multiplexer, or under Agent Harbor's own, it opens as a full-screen
  `ah-mux-ah` view reached through the status-bar view switcher.
- `split`: the tool opens beside the session through the viewer's one split routine
  ([Clickable-Identifiers.md § Split routine](Clickable-Identifiers.md#split-routine),
  CLK-AREQ8), like an opened file or a follower pane: the session keeps half of the window
  and the tool joins the side split, in the direction `session-viewer.side-split-direction`
  sets. The tool never splits the multiplexer itself.

**Pressing the key again focuses the tool already open** for that session rather than
opening a second one. The command palette's "Open another terminal", "Open another
changes viewer" and "Open another editor" (`keys:open-new-workspace-terminal`,
`keys:open-new-workspace-changes`, `keys:open-new-workspace-editor`; no default key)
open another. The opened
pane or window is marked (on tmux the pane option `@ah_workspace_tool=<session>:<tool>`,
elsewhere the multiplexer's pane markers or the window title) so it is found again after
the session TUI restarts.

**When the tool exits.** A tool that exits with status 0 closes its pane or window (or its
in-viewer view). A non-zero exit keeps it open showing the exit status and "press any key
to close", so a failing command is not lost. Tools outlive the session: ending or
cancelling a session does not close tools the user opened for it; their working directory
remains the session's workspace until branch cleanup removes it
([Task-Resource-Management.md](Task-Resource-Management.md)).

**Configuration** (replacing `tui-user-shell`):

```toml
[workspace-tools]
terminal = "$SHELL"                    # default: the user's login shell
changes = "lazygit"                    # default: none (no chip, key reports "not configured")
editor = "{editor} ."                  # default: the `editor` key on the workspace
placement = "new-window"               # new-window | split
```

Commands are templates with `{workspace}` (the workspace path), `{branch}` (the session's
branch), `{session}` (the session id) and `{editor}` (the `editor` key); each runs with its
working directory set to the workspace. The keys follow the standard precedence
([Configuration.md](Configuration.md)). `tui-user-shell`, which named the command of the
former left pane, is read as a deprecated alias of `workspace-tools.terminal` and reported
as such by `ah config`.

<a id="home-the-conversation-layout"></a>

### Home: the Conversation Layout

Decided (operator, 2026-11-18: "So far, I'm describing the WebUI, but the TUI
can have a similar organization as well."; 2026-11-19: "The TUI and WebUI should
use consistent workflows and terminology, so feel free to align the design of the
TUI to the latest changes to the WebUI."). The TUI mirrors the WebUI's home
([WebUI-PRD.md → Home: the Conversation Page](WebUI-PRD.md#home-the-conversation-page),
`WHOME-AREQ1`..`WHOME-AREQ6`), which owns the layout's requirements; this
section says only where the TUI differs.

- **Opens on a new conversation.** `ah tui` opens the manager window
  (TWK-AREQ4) on the conversation layout: the sessions sidebar on the left
  (the tree of live work of
  [TUI-Dashboard-MVP.md → R12](TUI-Dashboard-MVP.md#r12-tree-view-of-live-work--proposed-2026-10-23),
  with Manager conversations at the top as
  [R13](TUI-Dashboard-MVP.md#r13-conversations-and-active-branches-head-the-tree-decided-2026-11-18-and-2026-11-19)
  orders it), the Manager conversation's session column in the centre, and
  the right sidebar on its Changes tabs.
- **Maximizing is not the dashboard.** Maximizing the sessions sidebar
  (a double click on its button, or `keys:toggle-sidebar-fullscreen`;
  TWK-AREQ7) reflows its rows into a card grid, as the
  WebUI's maximized sidebar does (WHOME-AREQ3). The existing TUI dashboard, the
  card grid of [Simplified Task-Centric Layout](#simplified-task-centric-layout)
  with its managers row and filters, stays a screen of its own, opened by
  `keys:open-dashboard` as the WebUI's hamburger menu opens `/dashboard`
  (WHOME-AREQ1).
- **Narrow terminals.** As TWK-AREQ6 states for the manager window.
- **Input.** The composer (AAT-AREQ12) is the Task Entry component in its conversation layout
  ([Task-Entry-TUI-PRD.md → 2.6](Task-Entry-TUI-PRD.md#26-conversation-layout-new-conversation)):
  no repository, branch or agent chips; `≡ OPTIONS` (or
  `keys:show-launch-options`) opens the [Advanced Task Launch Options
  Modal](#advanced-task-launch-options-modal) with its **Send to** choice, and
  the router runs as in the WebUI.
- **Actions are keys.** Edit, Approve, Reject and Comment on a proposed AREQ,
  as on the WebUI's cards (RS-AREQ11), and settle a conversation, are keys in
  the right sidebar and the sessions sidebar
  ([TUI-Keyboard-Shortcuts.md](TUI-Keyboard-Shortcuts.md), the **Conversations
  and AREQs** group, which owns the key assignments). Editing is inline: the
  AREQ's text opens in the composer, and the configured editor on
  `Ctrl+X Ctrl+E`. There is no separate reword step (operator decision,
  2026-11-21, Q6: "AREQ editing in the TUI is inline, like the WebUI
  (RS-AREQ11): no Reword dialog/key"; see
  [Task-Details-Review-Sidebar.md → RS-AREQ11](Task-Details-Review-Sidebar.md#rs-areq11-edit-in-place-approve-with-one-click-comment-to-the-manager)).
- **Same names.** The right sidebar's Changes tabs are Requirements, Specs,
  Implementation Details, Tests and Code (RS-AREQ9); feedback requests are
  Questions in the conversation, not in the pane (RS-AREQ12).
- **The centre's views.** The centre shows the session column, the agent's own
  TUI or the LLM traffic view, as the status bar's `TUI` and `LLM` buttons
  choose (TWK-AREQ9).

#### Operator decisions of 2026-11-21 (session viewer status row)

The session viewer's status row
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md), which owns
the details) follows three operator decisions of 2026-11-21:

- **Q1.** "TUI inbox bell opens an inbox list. Today the bell in the TUI
  status row jumps to the next item. Make it open a list of the inbox items
  (what needs the operator: questions, approvals, feedback requests), as the
  WebUI bell popup does: navigate with arrows, Enter goes to the item, Esc
  closes. Prev/Next (`⌥[` / `⌥]` equivalents) keep jumping item by item."
- **Q2.** "\"Switch to AH TUI\" is hidden in the native live recorder
  (SVSB-AREQ4 stands). Remove the affordance from the recorder's status row
  only; the Agent Activity view and the post-record viewer keep it. It stays
  reachable through the leader key and the command palette."
- **Q3.** "New conversation key in the TUI is `n` only. Replace `Ctrl+N` with
  `n` where the spec says `n` (no text field focused)." `Ctrl+N` (and
  `Cmd+N`) remain the dashboard's Create New Draft Task.

### Simplified Task-Centric Layout

The dashboard screen has the following elements:

- **Header**: Agent Harbor branding with settings access
  - Displays image logo when terminal supports modern image protocols (e.g., Kitty, iTerm2)
  - Falls back to ASCII art logo for terminals without image support
  - **Settings Button**: Located in upper-right corner, accessible via Up arrow from the top draft card
  - Settings dialog provides configuration options
  - **Analytics Button**: A header action (next to Settings) opens the **Analytics screen**,
    which presents per-session, per-project, and global metric views — prevented halts,
    agent wait time, CPU/IO ratio per process, context-size heatmaps per project and per
    agent role, models used per project, tokens per workspace, and snapshot storage. See
    [Session-Analytics.md](Session-Analytics.md) for the data each view presents. The screen
    is also reachable from the [Agent Activity TUI](Agent-Activity-TUI-PRD.md) status-bar
    indicators, which deep-link into the relevant session view.
  - ⚠ **Limits Button**: "Limits F7" in the dashboard's top-right corner (drawn when the
    dashboard has an account limits source) opens the account limits page full-screen, as does
    `keys:open-account-limits` (default `F7`); `keys:dismiss-overlay` returns to the task feed.
    Specified in
    [Account-Limits-Dashboard.md § TUI limits page](Account-Limits-Dashboard.md#tui-limits-page)
    (milestone AL43; the live check is pending).
    ☐ Planned: on open the page asks the local daemon to refresh its no-data, rolled-over and
    stale rows after its first frame (AL53); the 5h and weekly cells print the share coloured by
    severity and the pace word, with no bar, and bold and underline under `NO_COLOR` (AL54);
    retired accounts and logins expired or signed out for 7 days collapse into a last line
    `▸ N dead accounts (d)` (AL55).

- **Tasks**: Chronological list of recent tasks (completed/merged, active, draft) displayed as bordered cards, with draft tasks always visible at the top, sorted newest first.
  - Uses 1 character of padding between screen edges and cards for clean visual spacing.
  - **Scrollable Viewport**: When the number of task cards exceeds available screen space, the task list becomes scrollable with a visible scrollbar indicator. Users can scroll through cards using mouse wheel, arrow keys, or Page Up/Page Down.
  - **Federated Multi-Server Feed**: In Connected Servers Mode, the task feed seamlessly merges tasks across the local workstation and all connected upstream servers (`[servers.<name>]`). Each card displays an origin badge: `[local]`, `[work-server]`, `[lab-server]`.
  - **Multiplexer-Aware Task Inspection vs. Remote Attach**:
    - **Local Sessions**: For tasks spawned locally through the dashboard's multiplexer, pressing Enter or clicking focuses the session's pane (switching to its window), or, when it has none — the window was closed — opens one per the launch split mode.
    - **Remote / External Sessions**: For tasks running on a remote server or external workstation, pressing Enter activates the embedded **remote attach viewer** (powered by `ah session attach` / PTY stream proxied by the local daemon), providing real-time terminal output, prompt submission, and log tailing without requiring a local workspace or process.
  - **Existing Tasks Section**: Below draft tasks, a horizontal line separator with "Existing Tasks" label and filter controls:
    - **Inline Selection Dialogs**: Filter controls use embedded dropdown/selection interface
      - **Filter Controls**: Inline filter buttons for task status (All, Active, Completed, Merged) and time range (Today, Week, Month, All Time)
      - **Search Box**: Inline text input for filtering tasks by title, repository, or description. In Connected Servers Mode, search queries are federated by the local daemon across all connected upstream servers and local storage in parallel, aggregating ranked results.
      - **Sort Options**: Inline dropdown for sorting by date, status, repository, or agent
      - **Characteristics**: No overlay, expand in-place, arrow keys to navigate, Enter/Space to toggle

**Filter Bar Implementation:**

- Single horizontal line with integrated controls: `─ Existing tasks  Repo [all]  Status [all]  Creator [all] ────`
- Three inline filter controls: Repository, Status, Creator
- Each filter shows current value in square brackets
- Clicking a filter opens an inline dropdown (no overlay)
- Remaining horizontal space filled with `─` separator characters
- Focused filter highlighted with `primary` color + bold

- **Footer**: Displays context-specific keyboard shortcuts.

#### Scheduled Tasks View (S.8 IN PROGRESS)

**Status**: the self-contained view module ships in S.8
(`crates/ah-tui/src/scheduled_tasks.rs`) with key→REST dispatch
coverage in `crates/ah-tui/tests/scheduled_tasks_view_tests.rs`.
Wiring it into the dashboard's view selector + filter bar is
deferred to a follow-up that adopts the new module without
runtime / REST changes.

The dashboard exposes a **Scheduled Tasks** view alongside the regular
task feed, reachable via the global menu (default keybinding `S`) or
the filter bar's "View" selector. The view lists `ScheduledTask` rows
with the following per-row layout (similar to the active-task card
but compressed for tabular scanning):

```
─ Scheduled Tasks ──────────────────────────────────────────────────────────────
[●] marketing-hashtag-hourly      Cron 0 * * * * UTC   Next: in 12m   Last: ✓ 3m ago   p/r/t/⏵
[⏸] daily-news-summary-berlin     Cron 0 9 * * * Berlin   Next: in 8h    Last: ✓ 1d ago    p/r/t/⏵
[●] competitor-headlines-2h       Interval PT2H UTC    Next: in 27m   Last: ⚠ 2h ago   p/r/t/⏵
```

Per row, the leading badge shows status (`●` Enabled, `⏸` Paused,
`✕` Disabled), then the row's name, the schedule echo, the next
fire (relative), the last-run outcome with relative time, and the
keyboard shortcut hints `p` (pause), `r` (resume), `t` (trigger),
`⏵` (open run history).

**Keyboard shortcuts** on the highlighted row:

| Key           | Action                                                                  |
| ------------- | ----------------------------------------------------------------------- |
| `Enter`       | Open the **Scheduled Task Detail** view (config + next 5 fires + runs)  |
| `p`           | Pause                                                                   |
| `r`           | Resume                                                                  |
| `t`           | Trigger immediately (subject to concurrency_policy)                     |
| `e`           | Edit — opens the Advanced Task Launch Options Modal pre-populated       |
| `d`           | Delete (soft-delete; confirms before flipping status to `Disabled`)     |
| `R` (capital) | Open **Run History** for the highlighted row                            |
| `n`           | Create new scheduled task — opens a fresh draft card with Scheduling on |

**Scheduled Task Detail view** shows:

- Header bar: name, status, schedule echo (`Cron 0 * * * *`), timezone,
  concurrency policy, misfire policy, jitter.
- Natural-language hint.
- Stored `task_spec` (prompt + agent + sandbox + workspace + delivery)
  rendered as the regular task-card preview.
- **Next 5 Fires** panel.
- **Recent Runs** panel (last 10): per run, the fire time, started /
  finished times, state badge, link to the underlying task ID.
  Pressing `Enter` on a run row navigates to that task's details
  (the regular task-details page).

**Run History view** (`R` from a row, or scrollable on the detail
page) lists scheduled-task runs with paginated loading via
`GET /api/v1/scheduled-tasks/{id}/runs`. Filters: `--state`
(running / succeeded / failed / cancelled / skipped / replaced) and
`--since`. The footer exposes `c` (cancel-run on the highlighted
in-flight row).

#### Task States and Card Layouts

Tasks display in four different states with optimized heights and consistent layout principles:

- **Fixed height for completed/active cards**: Completed and active cards maintain constant height regardless of content to prevent UI jumping
- **Variable height for draft cards**: Draft cards expand/contract with the text area for better editing experience
- **Compact layout**: All metadata (repo, branch, agent, timestamp) fits on single lines
- **Status indicators**: Color-coded icons with symbols controlled by `tui-font-style` config
- **Visual separators** between cards
- **Keyboard navigation**: Arrow keys (↑↓) navigate through the hierarchical UI structure with wrapping. The navigation order is:
  - Settings button (top of screen)
  - Draft task cards (newest first, if any exist)
  - Filter bar separator line (between draft and existing tasks)
  - Existing task cards (active/completed/merged, newest first)
  - Wraps around to settings button when reaching the bottom
- **Visual selection state**: The currently selected element is visually highlighted
- **Index wrapping**: Navigation wraps around the complete navigation hierarchy

The initially focused element is the top draft task card.

##### Completed/Merged Cards (2 lines)

```
✓ Task title in card border
Repository • Branch • Agent • Timestamp • Delivery indicators • Summary of changes
```

The **summary of changes** shows the total impact across all modified files in VS Code-style format:

- Format: `{N} file(s) changed (+{lines_added} -{lines_removed})`
- Example: `3 files changed (+42 -18)`
- Shows net lines added and removed across all files modified during the task

**Delivery indicators** show delivery method outcome with ANSI color coding:

- **Unicode symbols** (default, `tui-font-style = "unicode"`):
  - Branch exists: `⎇` (branch glyph) in `color:branch`
  - PR exists: `⇄` (two-way arrows) in `color:pr`
  - PR merged: `✓` (checkmark) in `color:success`
- **Nerd Font symbols** (`tui-font-style = "nerdfont"`):
  - Branch exists: `` (Powerline branch glyph) in `color:branch`
  - PR exists: `` (nf-oct-git-pull-request) in `color:pr`
  - PR merged: `` (nf-oct-git-merge) in `color:success`
- **ASCII fallback** (`tui-font-style = "ascii"`):
  - Branch exists: `br` in `color:branch`
  - PR exists: `pr` in `color:pr`
  - PR merged: `ok` in `color:success`

**Example output with ANSI color coding:**

```
\033[36m⎇\033[0m feature/payments
\033[33m⇄\033[0m PR #128 — "Add retry logic"
\033[32m✓\033[0m PR #128 merged to main
```

##### Active Cards (5 lines)

```
● Task title • Action buttons
Repository • Branch • Agent • Timestamp • Pause Button • Delete Button
[Activity Row 1 - fixed height]
[Activity Row 2 - fixed height]
[Activity Row 3 - fixed height]
```

**Pause/Delete Buttons Placement**: In the right-most position of the task metadata line. Reachable by pressing the right arrow key when an active task is focused.

**Active Card Row Details:**

- **Row 0**: Repository • Branch (format: `{repo_name} • {branch_name}`, muted color)
- **Row 1**: Status icon + label + timestamp (color-coded by state)
  - State icons: `◌` queued, `●` running, `■` stopped, `✓` completed, `✗` failed, `⏸` paused (animated)
  - State colors: running=accent, completed/merged=success+bold, failed=error+bold, queued/idle=muted
- **Rows 2+**: Toggle between Metrics mode and Activity Log mode:
  - **Metrics mode** (default): Agent name (bold) + elapsed time + token count (`⏱ 2m 34s  ↓12.3K`)
  - **Activity Log mode** (toggled via `Logs` button): Reverse-sorted events with icons (💭 thought, 📝 edit, 📖 read, 🗑 deleted, 👤 user, 🔧 tool, 📋 plan)

**Bottom Action Line** (shown when card is selected):

- Format: `Info  Logs  Open  {Action}`
- Action varies by state: "Interrupt" (running), "Kill" (paused), "Clear" (completed/failed)
- Logs button toggles between metrics and activity log display

##### Draft Cards (Variable height)

Draft cards follow the shared **Task Entry TUI** specification.

> **Reference**: See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md) for detailed behavior, layout, and interaction rules.

- **Context**: In the Dashboard, draft cards appear at the top of the task list.
- **Multiple Drafts**: Users can create multiple draft cards (`keys:draft-new-task`).
- **Navigation**: Arrow keys navigate between draft cards and other dashboard elements.

#### Task Title Generation

When tasks don't have an explicit title, the system generates one from the first meaningful activity:

- **Algorithm**: Extracts first sentence from task prompt or agent activity
- **Processing**: Strips markdown prefixes (##, -, \*, 1.), removes request phrases ("please", "can you")
- **Scoring**: Prefers actionable terms (fix, implement, add, update, refactor, create)
- **Max length**: 60 characters with word-boundary truncation and `…` ellipsis
- **Fallback**: Uses agent name if no meaningful content found

#### Agent Multi-Selector Modal

The agent selection dialog provides advanced agent configuration:

- **Multi-Select Interface**: Select multiple AI agent/model pairs for a single task
- **Instance Counts**: Configure instance counts for each selected model
- **Visual Layout**:
  - At the top of the dialog, there is the [picker's](#picker-dialog) filter box, as in the repository and branch selection dialogs
  - Separator line (as in the other dialogs)
  - The selection menu is enhanced with right-aligned counts (x1, x2, etc)
  - The count editing buttons (described below) are visible in the status bar while the menu is opened
  - When text is typed into the input box, the models are filtered normally. If there are models that don't match the filder, but have non-zero counts, they are displayed below the models that match the filter.
- **Keyboard Controls**:
  - `keys:navigate-up`/`keys:navigate-down`: Navigate between sections and items
  - `Mouse Wheel`: Scroll through model selection menu
  - `keys:increment-value` or `keys:navigate-right`: Increment instance count
  - `keys:decrement-value` or `keys:navigate-left`: Decrement instance count
  - `keys:activate-current-item`: Close the dialog, confirming the current model and count selections:
    - If **any** model in the list has a non-zero count (total selection > 0): confirm all current non-zero count models with their counts as-is, regardless of which row is highlighted
    - If **no** model has a non-zero count (total selection is zero): quick-pick the currently highlighted model — select it with count 1 and remove all other selections
  - `keys:dismiss-overlay`: Close without applying the special logic for the Enter key. Any changes to counts made while the dialog was opened remain in place. Focus returns to the model picker button.

#### Modal Focus Restoration

When modals are dismissed (via ESC, Enter, or apply actions), focus is **always restored to the task description textarea** to optimize the user workflow. This consistent behavior ensures that after making any selection or adjustment via a modal, the user is immediately returned to the primary text editing context where they can:

- Continue editing the task description
- Quickly launch the task with keyboard shortcuts
- Make further adjustments without additional navigation

This unified focus restoration applies to all modal types:

- **Model Selection Modal**: After selecting models, returns to task description
- **Repository/Branch Selection Modals**: After choosing repo/branch, returns to task description
- **Launch Options Modal**: After reviewing or adjusting launch options, returns to task description
- **Settings Modal**: After configuring settings, returns to task description

This consistent focus restoration ensures a smooth editing workflow where dismissing a modal always returns the user to the primary interaction point for task creation.

### Multi-Agent Task Launching

When a user selects multiple agents with instance counts in the draft task card, the system creates separate multiplexer windows/panes for each agent instance:

- **Local Mode**: Each agent instance gets a unique session ID (e.g., `task-$agent-1`, `task-$agent-2` for two instances of the same agent, or `task-$agent` for different agents)
- **Remote Mode**: Multiple sessions are created via the REST API, with each session corresponding to one agent instance
- **Session ID Generation**: Uses global instance indexing to ensure unique IDs across all launched agent instances
- **Persistence**: Draft tasks store the complete `SelectedModel` vector with counts, allowing restoration of multi-agent selections across sessions

### Settings Dialog

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — Settings dialog is fully implemented with 4 tabs (General, Keyboard Shortcuts, Agent, Active Agents), persistence to all configuration scopes, scope selection footer, keyboard shortcut editing (replace/add-additional), and save confirmation dialog. See [TUI-Dashboard-MVP.status.md](../docs/archive/milestone-status/TUI-Dashboard-MVP.md) #45 for details.

The settings dialog provides comprehensive configuration management through a tabbed interface, allowing users to modify all Agent Harbor preferences. Changes are written to the user-home configuration file and take effect immediately.

#### Settings Dialog Activation

- **Access**: Click settings button in header (upper-right corner) or press `keys:navigate-up` from top draft card
- **Modal Layout**: Full-screen overlay with tabbed interface
- **Footer Scope Selection**: Bottom footer allows choosing configuration scope (user, project, global/system)
- **Persistence**: Changes written to the selected scope's configuration file
- **Real-time Updates**: Changes take effect immediately in the current session

#### Tabbed Interface Structure

The settings dialog uses tabs to organize configuration options:

☐ Amended (operator, 2026-11-23): the dialog gains a **GUI styles** tab,
always at user scope: the default GUI style, the Executive trigger and
budget, the GUI style rules, and each style's collapsing behaviour with
Reset ([Executive-Turn-Summary.md → ETS-AREQ15, ETS-AREQ16](Executive-Turn-Summary.md#ets-areq15-the-gui-style-settings-are-personal-configuration)).

##### 1. General Options Tab

**Purpose**: Customize terminal user interface appearance and behavior

- **UI Mode**: Default interface (tui/webui)
- **Logging**: Log level, output format
- **Remote Server Aliases**: Default server configuration
- **TUI Appearance**:
  - Theme selection (Catppuccin variants, Nord, Dracula, etc.)
  - Font style (unicode/nerdfont/ascii)
  - High contrast mode toggle
  - Activity lines count per card
  - Card height preferences
  - Selection dialog style (modal/inline)
  - Word wrap settings
  - Native vs normalized output mode
- **TUI Settings**:
  - Autocomplete behavior
  - Scroll behavior
  - Mouse interaction preferences
  - Default multiplexer selection (tmux/zellij/screen/auto)

##### 2. Keyboard Shortcuts Tab

**Purpose**: Customize keyboard bindings for TUI interactions

- **Key Binding Categories**: Organized by functional groups with human-friendly display names:
  - **Cursor Movement**: Arrow keys, Home/End, word navigation ("Move to Beginning of Line", "Move Forward One Character", etc.)
  - **Editing & Deletion**: Backspace, Delete, kill operations ("Delete Character Forward", "Delete Word Backward", etc.)
  - **Text Selection**: Mark, region, word/line selection ("Select All", "Select Word Under Cursor", etc.)
  - **Application Actions**: Task management, navigation ("Create New Draft Task", "Show Launch Options", etc.)
  - **Search & Replace**: Find operations ("Find Next", "Incremental Search Forward", etc.)
  - **Code Editing**: Comment, duplicate, formatting ("Toggle Comment", "Indent Region", etc.)
  - **Formatting**: Text styling ("Bold", "Italic", "Underline")
  - **Mark & Region**: Selection management ("Set Mark", "Transpose Characters", etc.)

- **Key Binding Input Method**: Settings grab keyboard input directly from the user
  - **Replace Current Key**: Press ENTER on a keyboard operation row to replace the current binding
  - **Add Additional Key**: Press SHIFT+ENTER to add an extra shortcut without removing existing ones
  - **Mouse Alternatives**: Left click to replace, SHIFT+left click to add additional shortcut
  - **Visual Feedback**: Clear indication when key grabbing is active ("Press key combination...")

- **Key Binding Display**: Shows current bindings with human-readable operation names
- **Validation**: Prevent conflicting bindings, warn about overrides
- **Reset Options**: Restore defaults, restore factory defaults
- **Key Binding Examples**:
  ```
  Move to Beginning of Line: Ctrl+A, Home
  Move to End of Line: Ctrl+E, End
  Delete Character Forward: Delete, Ctrl+D
  Activate Current Item: Enter
  Create New Draft Task: Ctrl+N
  ```

##### 2. Agent Settings Tab

**Purpose**: Configure agent execution environment and MCP tools

- **Sandbox Environment** (from `ah agent start` options):
  - **Sandbox Profile**: Default isolation level (local/devcontainer/vm/disabled)
  - **Working Copy Mode**: Filesystem isolation strategy (auto/cow-overlay/worktree/in-place)
  - **FS Snapshots Provider**: Snapshot backend selection (auto/zfs/btrfs/agentharborfs/git/disable)
  - **Network Permissions**: Allow egress, container nesting, VM access
  - **Resource Limits**: Timeout, memory/CPU constraints

- **Execution Options**:
  - **Output Format**: Text vs normalized output modes
  - **Record Sessions**: Persist session recordings toggle
  - **LLM Provider Configuration**: Enabled providers and API keys
  - **Provider Mappings**: Mapping editor for adding tuples (in agent software X, map model X to provider Y's model Z)

- **MCP Tools List**: Available Model Context Protocol tools for agents
  - **Config Path**: Path to the mcp-config.json file which contains MCP server configurations
  - **Filesystem Access**: File reading, writing, directory operations
  - **Git Operations**: Repository management, commit history
  - **Terminal Commands**: Safe command execution with restrictions
  - **Web Access**: HTTP requests, API calls (when permitted)
  - **Database Access**: SQL query execution for supported databases
  - **Tool Enable/Disable**: Toggle individual MCP tools on/off

- **Extensions Management** (see [Extensions.md](Extensions.md)): the persistent per-scope
  Extension configuration (distinct from the per-task toggles in the Advanced Launch
  Options modal):
  - **Default Set Editor with Scope Picker**: A `tenant` / `team` / `workspace` /
    `repo` scope picker plus a checklist of the offered Extensions enabled at that
    scope. Edits write the `extensions.<name>.enabled` keys of the `extensions` config
    fragment; repo-scope enablement propagates to every workspace including the
    repo.
  - **Per-Extension Options Editor**: A **schema-driven form** rendered from the
    selected Extension's `[[options]]` schema, writing the stored option values at
    the chosen scope; a `secret-ref` option resolves to a vault credential.
  - **Disabled-Extension Surfacing**: An Extension whose offered catalog entry was
    removed shows a **disabled badge** with its `disabled_reason` and the
    admin-supplied remediation markdown, never silently dropped.

##### 3. Active Agents Tab

**Purpose**: Select active agent/model pairs available in task creation

- **Agent/Model Selection**: Multi-select interface for available agent types and models
  - **Core Agents**: Claude, Codex, OpenHands, Cursor, Windsurf, Zed, Copilot
  - **Experimental Agents**: Checkbox toggles for experimental features
    - "Enable Gemini (experimental)" - Google Gemini agent
    - "Enable Goose (experimental)" - Block's Goose agent
    - "Enable Jules (experimental)" - Google Jules agent
    - Other experimental agents as they become available

- **Model Availability**: For each agent type, select available models
  - **Claude**: sonnet, haiku, opus (with version selection)
  - **Codex**: gpt-5.3-codex, gpt-5.2-codex, gpt-5.1-codex, gpt-5.1-codex-mini, gpt-5.1, etc

#### Settings Dialog Footer - Configuration Scope Selection

- **Scope Options**: Dropdown or button row at bottom of dialog for scope selection
  - **User**: `~/.config/agent-harbor/config.toml` (personal preferences)
  - **Project**: `<repo>/.agents/config.toml` (project-specific settings)
  - **Repo-User**: `<repo>/.agents/config.user.toml` (project user overrides, VCS-ignored)
  - **Global/System**: `/etc/agent-harbor/config.toml` (admin-enforced, read-only for users)
- **Scope Inheritance**: Changes in higher scopes override lower scopes
- **Visual Indicators**: Current scope highlighted, read-only scopes clearly marked
- **Scope Warnings**: Clear warnings when modifying shared configurations

#### Settings Dialog Navigation

- **Tab Navigation**: `keys:navigate-left`/`keys:navigate-right` or mouse clicks to switch tabs
- **Within Tab**: `keys:navigate-up`/`keys:navigate-down` navigate options, `keys:navigate-left`/`keys:navigate-right` modify values
- **Modal Controls**: `keys:dismiss-overlay` to cancel changes, `keys:activate-current-item` to save, `keys:move-to-next-field` to cycle focus
- **Search**: Global search across all settings (`keys:incremental-search-forward`)
- **Reset**: Per-setting or tab-wide reset to defaults
- **Help**: Context-sensitive help for each setting

#### Settings Persistence

- **File Location**: Follows standard configuration hierarchy (user scope)
- **Atomic Writes**: Changes written atomically to prevent corruption
- **Backup**: Automatic backup of previous configuration before changes
- **Validation**: Schema validation before writing to disk
- **Error Handling**: Clear error messages for invalid configurations
- **Admin-enforced values**: A dialog value that a pin below the selected scope
  covers is not written, and a cleared one (the MCP config path, every default
  agent) is not removed; the file keeps whatever it had for that key, and the
  other values are saved. The dialog then stays open with a notice above the
  scope footer naming each such value, its scope, the pinning scope and the
  pinned path (see
  [Configuration](Configuration.md#admin-enforced-values)).
- **Reload**: Automatic reload of configuration without restart

### Configuration

Default agent selections are loaded from configuration files following the standard [Agent Harbor configuration hierarchy](Configuration.md):

```toml
default-agents = [
  { software = "claude", model = "sonnet", count = 1 },
  { software = "codex", model = "gpt-5", count = 2 }
]
```

Configuration supports:

- **Global defaults**: Agents applied to all repositories
- **Instance counts**: Number of instances to launch for each agent

### Activity Display for Active Tasks

Active task cards show live streaming of agent activity with exactly 3 fixed-height rows displaying the most recent events:

**Activity Row Requirements:**

- Fixed height rows: Each of the 3 rows has fixed height (prevents UI "dancing")
- Scrolling effect: New events cause rows to scroll upward (newest at bottom)
- Always 3 rows visible: Shows the 3 most recent activity items at all times
- Never empty: Always displays events, never shows "waiting" state

**Event Types and Display Rules:**

1. **Thinking Event** (`thought` property):
   - Format: `"Thoughts: {thought text}"`
   - Behavior: Scrolls existing rows up, appears as new bottom row
   - Single line display

2. **Tool Use Start** (`tool_name` property):
   - Format: `"Tool usage: {tool_name}"`
   - Behavior: Scrolls existing rows up, appears as new bottom row

3. **Tool Last Line** (`tool_name` + `last_line` properties):
   - Format: `"  {last_line}"` (indented, showing command output)
   - **Special behavior**: Updates the existing tool row IN PLACE without scrolling
   - Does NOT create a new row - modifies the current tool execution row

4. **Tool Complete** (`tool_name` + `tool_output` + `tool_status` properties):
   - Format: `"Tool usage: {tool_name}: {tool_output}"` (single line with status indicator)
   - Behavior: Sent immediately after last_line event
   - The last_line row is removed and replaced by this completion row

5. **File Edit Event** (`file_path` property):
   - Format: `"File edits: {file_path} (+{lines_added} -{lines_removed})"`
   - Behavior: Scrolls existing rows up, appears as new bottom row

**Visual Behavior Example:**

```
Initial state (empty):
  [Waiting for agent activity...]

After "thought" event:
  Thoughts: Analyzing codebase structure

After "tool_name" event (scrolls up):
  Thoughts: Analyzing codebase structure
  Tool usage: search_codebase

After "last_line" event (updates in place - NO scroll):
  Thoughts: Analyzing codebase structure
  Tool usage: search_codebase
    Found 42 matches in 12 files

After "tool_output" event (replaces last_line row):
  Thoughts: Analyzing codebase structure
  Tool usage: search_codebase: Found 3 matches

After new "thought" event (scrolls up, oldest row disappears):
  Tool usage: search_codebase: Found 3 matches
  Thoughts: Now examining the authentication flow
```

**Implementation Requirements:**

- The number of activity rows is fixed through the configuration variable `tui.active-sessions-activity-rows` (defaults to 3)
- Fixed row height (no dynamic height based on content)
- Smooth scroll-up animation when new events arrive (except last_line)
- Text truncation with ellipsis if content exceeds row width
- Visual distinction between different event types (icons, indentation)

**Command Syntax Highlighting** (in activity cards and tool execution display):

- First word after operators: `primary` color + bold (command name)
- Flags starting with `-`: `accent` color
- Operators (`|`, `&&`, `;`, `>`, `>>`, `||`, `2>`, `2>>`, `&`): `warning` color + bold
- String literals: Default text color

**Symbol selection logic:**

- Auto-detect terminal capabilities (check `$TERM_PROGRAM`, test glyph width)
- Default to Unicode symbols, fall back to ASCII if Unicode support is limited
- Users can override the dashboard's symbols with `tui-font-style`; `[tui]` `glyphs = "ascii"` (TCT-AREQ4) forces its `ascii` value. The pinned and manager windows draw the glyph vocabulary (AAT-AREQ13) and do not read `tui-font-style`
- Always pair symbols with descriptive text for accessibility and grep-ability

#### Footer Shortcuts (Lazygit-style)

Single-line footer without borders showing context-sensitive shortcuts that change dynamically based on application state:

- **Task feed focused**: "keys:navigate-up/keys:navigate-down Navigate • keys:activate-current-item Select Task • keys:quit x2 Quit"
- **Draft card selected**: "keys:navigate-up/keys:navigate-down Navigate • keys:activate-current-item Edit Draft • keys:quit x2 Quit"
- **Draft textarea focused**: "keys:show-launch-options Advanced Options • keys:activate-current-item Launch Agent(s) • keys:open-new-line New Line • keys:indent-or-complete Complete/Next Field"
- **Active task focused**: "keys:navigate-up/keys:navigate-down Navigate • keys:activate-current-item Show Task Progress • keys:quit x2 Quit"
- **Completed/merged task focused**: "keys:navigate-up/keys:navigate-down Navigate • keys:activate-current-item Show Task Details • keys:quit x2 Quit"
- **Modal active**: "keys:navigate-up/keys:navigate-down Navigate • keys:activate-current-item Select • keys:dismiss-overlay Back"

**Shortcut behavior notes:**

- "Agent(s)" adjusts to singular/plural based on number of selected agents
- Enter key launches the task when in draft textarea (calls Go button action)
- Shift+Enter creates a new line in the text area

#### Draft Auto-Save Behavior

- **Request Tracking**: Each save attempt is assigned a unique request ID to track validity
- **Request Invalidation**: When user types while a save request is pending, that request becomes "invalidated"
- **Save Timing**: Save requests are sent only after 500ms of continuous inactivity
- **Concurrent Typing Protection**: Ongoing typing invalidates previous save requests
- **Response Handling**: Save confirmations for invalidated requests are ignored if newer changes exist
- **Local Storage**: Drafts are persisted to local storage with automatic restoration across sessions

### Task Management

- Task list shows draft tasks at the top, then recent completed/merged and active tasks ordered by recency (newest first)
- Each task displays with appropriate visual indicators for its state
- Draft tasks are saved locally and can be resumed later
- New task input supports multiline editing with Shift+Enter for line breaks
- Default values for repository/branch/agent are the last ones used

#### Task Creation Workflow

When a user launches a task from the dashboard, the workflow depends on the backend mode:

##### Local Mode (SQLite Database)

When running in local mode with SQLite database:

1. **Task Creation**: Dashboard collects repository, branch, agent, and task description from draft card
2. **Local Command Execution**: Issues the equivalent of the `ah task` command locally with collected parameters by directly leveraging the `ah-core` crate.
3. **Multiplexer Integration**: Upon successful task creation, TUI creates new multiplexer window with split panes:
   - **Left Pane**: Terminal/editor attached to workspace (may run shell or configured editor)
   - **Right Pane**: Executes `ah agent record` wrapping `ah agent start <task_id>` to launch and record the agent (see [ah-agent-record.md](ah-agent-record.md) for recording details)
4. **Session Monitoring**: Task card in dashboard shows real-time updates via local state and SSE streams
5. **Window Management**: Multiplexer provides windowing environment; TUI coordinates task creation and monitoring across windows

##### Connected Servers Mode (Federated via Local Resident Daemon)

When running in Connected Servers Mode (with one or more servers configured under `[servers.<name>]`):

1. **Daemon-Brokered Task Creation**: Draft cards allow selecting the target server authority (or local workstation). Submitting a task on a remote server calls the local daemon, which dispatches `POST /api/v1/tasks` to the designated upstream server.
2. **Unified Task Feed**: The dashboard queries `TaskManager::get_initial_tasks()` from the local daemon, which aggregates tasks from all connected servers into a single chronological feed tagged with origin badges (`[local]`, `[work-server]`, etc.).
3. **Multiplexer vs. Remote Attach Viewer**:
   - For locally executed tasks: Creates split-pane multiplexer windows (workspace terminal/editor + agent activity).
   - For remote tasks: Attaches to the remote session using the embedded remote attach viewer (`ah session attach <id>` / PTY stream proxied by the local daemon). Keystrokes are relayed back upstream, allowing full interactive terminal control without local checkout.
4. **Adaptive Session Monitoring**:
   - The dashboard relies on the local daemon's adaptive event streaming. While viewing the task feed, only coarse status updates are consumed.
5. **Federated Search & Native Ingestion**: Searching in the filter bar queries the local daemon, which broadcasts the search across connected servers and fans out to enrolled executors ([`Federated-Session-Search.md`](Federated-Session-Search.md)). Search hits distinguish Agent Harbor sessions from third-party native sessions (`[native:claude]`, `[native:codex]`). Selecting a native session streams converted events on the fly, and pressing `F` (Fork) presents a modal with a disclaimer explaining that filesystem snapshots are not available for past turns.

### Commands and Hotkeys

The Agent Activity TUI follows the standard keyboard operations defined in [`TUI-Keyboard-Shortcuts.md`](TUI-Keyboard-Shortcuts.md).

#### Global Help Dialog

A global help dialog is available in all TUI contexts (Dashboard, Agent Activity, Session Viewer) to provide quick access to keyboard shortcuts.

- **Activation**: Press `keys:show-help` (Default: `?` or `Ctrl+?`).
  - **Availability**:
    - `?`: Active whenever input is not being consumed by a focused text editing component.
    - `Ctrl+?`: Active globally, even within text areas.
- **Content**: Displays a well-formatted, scrollable list of all currently active keyboard shortcuts, grouped by category (e.g., Navigation, Editing, Application Actions).
- **Interaction**:
  - `keys:dismiss-overlay` (Esc) or `keys:show-help` (?) closes the dialog.
  - Arrow keys or Page Up/Down scroll the list.

#### Card List Keyboard Shortcuts

While the focus is on a task card, the user can press Ctrl+W (CUA/PC), Cmd+W (macOS), C-x k (Emacs) to delete the task.

Draft and active cards are deleted without leaving a trace. Deleting an active cards aborts any running agents.

Pressing `keys:stop` on an active card pauses/stops the agent execution.

The delete operation is mapped to archiving the card for completed/merged task. Archived tasks are removed from listings and search results by default.

Both Ctrl+N (CUA/PC), Cmd+N (macOS) create a new draft task card.

#### Handling Arrow Keys within text areas

Within text areas, the up and down arrow keys move the caret within the text area.

- **If the text area is empty**: `Up` and `Down` cycle through the prompt history (equivalent to pressing `keys:history-prev` / `keys:history-next`).
- **If the text area is NOT empty**:
  - `Up` moves the caret up one line. If at the top line, it moves to the start of the line.
  - `Down` moves the caret down one line. If at the bottom line, it moves to the end of the line.
  - These keys do **not** bubble focus to the parent context (e.g., they will not move focus to the dashboard list).

The user can navigate away from the text area by pressing `keys:navigate-up` or `keys:navigate-down`.

#### Mouse Support

The TUI provides comprehensive mouse support alongside keyboard navigation:

- **Mouse Wheel Scrolling**:
  - **Task List**: Scroll through task cards when list exceeds screen height
  - **Popup Menus**: Scroll through options in auto-complete menus, repository/branch/model selectors
  - **Text Areas**: Scroll within long text content in draft task descriptions
  - **Activity Display**: Scroll through agent activity history in active task cards

- **Mouse Clicking**:
  - **Card Selection**: Click on any task card to select it
  - **Button Activation**: Click on buttons (Repository, Branch, Model, Go) to activate them
  - **Text Area Focus**: Click in draft text areas to focus and position cursor
- **Single Click Inside Text Area**: Moves the caret to the precise character closest to the pointer location, honoring horizontal padding and wide glyph widths
- **Click and Drag Inside Text Area**: Click at a selection start point, move the mouse while holding the button to see live visual feedback, then release the button to complete the selection. The selection expands from the click position to the current mouse position as the mouse moves
- **Double Click Inside Text Area**: Selects the word under the caret using the same token boundaries as keyboard shortcuts
- **Triple Click Inside Text Area**: Selects the entire logical line containing the caret
- **Quadruple Click Inside Text Area**: Selects the entire textarea contents; timing thresholds ensure slow sequential clicks fall back to single-click behavior
- **Menu Selection**: Click on items in popup menus to select them
- **Scrollbar Interaction**: Click and drag scrollbars when visible

- **Mouse Hover**:
  - **Visual Feedback**: Hover effects on interactive elements (buttons, menu items, cards)
  - **Tooltips**: Context-sensitive tooltips for complex UI elements when applicable

Right click is left for the native terminal UI to handle in order to preserve its native context manus.

#### Global Navigation

- **keys:navigate-up/keys:navigate-down**: Navigate between ALL cards (draft tasks first, then sessions newest first)
- **keys:quit** (twice): Quit the TUI

#### Task Selection and Navigation

- **keys:navigate-up/keys:navigate-down**: Navigate between cards with visual selection state
- **keys:activate-current-item**:
  - When on draft card: Focus the textarea for editing
  - When on session card: Navigate to task details page

#### Advanced Keyboard Navigation

**Draft Cards:**

See [`Task-Entry-TUI-PRD.md`](Task-Entry-TUI-PRD.md) for detailed keyboard navigation within draft cards (text editing and button navigation).

#### Advanced Task Launch Options Modal

The advanced task launch options modal provides comprehensive control over task execution parameters, exposing the full range of options available in the `ah task` and `ah agent start` commands. These options are stored in the draft card and persist for the current TUI lifetime. When you launch a task, the options are preserved for the next draft card, making it easy to launch multiple tasks with the same configuration. Split mode preferences are also remembered for the TUI lifetime. Neither advanced options nor split mode preferences are persisted to disk - they reset when the TUI restarts.

- **Modal Activation**: Click gear button (⚙️) or press `keys:show-launch-options` when in draft textarea
- **Modal Layout**: Two-column layout with options on the left and launch shortcuts/menu on the right

##### Left Column: Task Options

The left column contains grouped configuration options organized by category and is **scrollable** to accommodate all available options:

###### Sandbox & Environment

- **Sandbox Profile**: `default` (no selection: the launched command applies the configured
  `sandbox.profile`, itself `local` unless configured), `local`, `devcontainer`, `vm`, `disabled` -
  Controls isolation level. Only an explicit `disabled` choice launches the agent with
  `--no-sandbox`; the launch options never default to it
- **Working Copy Mode**: `auto` (default), `cow-overlay`, `worktree`, `in-place` - Filesystem isolation strategy. When using isolated modes (cow-overlay, worktree), the task branch is created from the branch selected in the draft card, not from the repository's current HEAD. **Note**: When `in-place` mode is active, the branch selector modal restricts selection to the currently checked-out branch only, since in-place mode works directly on the repository without creating an isolated copy.
- **FS Snapshots**: `auto` (default), `zfs`, `btrfs`, `agentharborfs`, `git`, `disable` - Snapshot provider selection
- **Devcontainer Path/Tag**: Path to devcontainer configuration or image tag
- **Allow Egress**: `yes`/`no` - Permit network access from sandbox (default: `no`)
- **Allow Containers**: `yes`/`no` - Permit nested container execution (default: `no`)
- **Allow VMs**: `yes`/`no` - Permit nested virtualization (default: `no`)
- **Allow Web Search**: Enable web search capabilities for supported agents

###### Agent Configuration

- **Account**: One row per agent of the draft, opening the [account picker](Credentials-Management.md#account-picker) (an instance of the [picker dialog](#picker-dialog)): an account pins the launch to it (as `--account NAME`), an `Auto` entry leaves the choice to a selection strategy (as `--accounts-strategy NAME`). The default is the `balanced` Auto entry, the default strategy (approved by the operator on 2026-11-12; ☐ Planned, milestone M13).
- **Interactive Mode**: `yes`/`no` - Launch agent in interactive mode (default: `no`)
- **Output Format**: `text`, `text-normalized` - Control output formatting
- **Record Session**: `yes`/`no` - Enable session recording (default: `yes`)
- **Timeout**: Duration limit for agent execution
- **LLM Provider**: Select a pre-configured LLM provider preset for this session
  - **Preset Selection**: Dropdown showing configured presets from `[[llm-provider]]` blocks
  - **"New" Option**: Creates a custom one-time or saved preset
    - **URL** (required): LLM API base URL (e.g., `https://api.openai.com/v1`)
    - **API Key File** (optional): Path to file containing API key (e.g., `~/.config/agent-harbor/keys/my-key.key`)
    - **Preset Name** (optional): If provided, saves to user configuration for future use
  - When a named preset is saved, it appears in subsequent preset selections
  - Presets are stored in user scope configuration (`~/.config/agent-harbor/config.toml`)
  - API key files should have restricted permissions (chmod 600)
- **Environment Variables**: Key-value pairs for agent environment

###### Extensions

Per-task selection of [Extensions](Extensions.md) — the unified add-on unit bundling
skills, MCP servers, plugins, credentials, and workspace UI surfaces. This is the
previously-open EX5 launch surface, now over the unified model.

- **Session Extensions Toggle**: A checklist of the session-affecting Extensions
  (`affects_sessions = true`) available in scope, each toggled on/off for **this
  task only**. The initial state reflects the resolved default set — the
  `UNION(tenant, workspace, repo)` defaults. Toggling on maps to `--with
<extension>`, toggling off a defaulted Extension maps to `--without <extension>`; removals
  always win. A `disabled` Extension appears greyed with its remediation text and
  cannot be toggled on.
- **Per-Extension Options Form**: Selecting an enabled Extension expands a
  **schema-driven options form** generated from its `[[options]]` schema (one
  control per option, typed `string` / `bool` / `int` / `enum` / `secret-ref`,
  honoring `required` and `enum` constraints). Values entered here are **per-task
  overrides** layered over the resolved scope options for this launch; a
  `secret-ref` option picks a vault credential rather than a plaintext value.
- **Scope Picker (defaults)**: A `tenant` / `workspace` / `repo` selector for
  editing the **stored** default set + options at a scope (rather than the
  per-task override) — writing the corresponding database default rows. The
  picker makes clear whether an edit affects only this task or the persistent
  per-scope default.
- **Per-Role Extension Selection**: For a multi-role launch, each session-loop role
  (`planning` / `implementation` / `reviewer` / …) and review role exposes its
  own Extension checklist, mapping to `--role-with <role>:<extension>` /
  `--role-without`. A role's effective set is `UNION(task session-affecting set,
role set)`; only `affects_sessions = true` Extensions are selectable per-role.

###### Task Management

- **Delivery Method**: `pr`, `branch`, `patch` - How results should be delivered
- **Target Branch**: Branch where results should be delivered
- **Create Metadata Commits**: `yes`/`no` - Control metadata-only commits (default: `yes`)
- **Notifications**: `yes`/`no` - Enable OS notifications on completion (default: `yes`)
- **Labels**: Key-value labels for task organization
- **Push to Remote**: `true`/`false` - Automatically push created branches (default: `false`) (PLANNED - DON'T IMPLEMENT YET)
- **Fleet**: Named fleet configuration for multi-OS execution

###### Browser Automation (Cloud Agents) (PLANNED - DON'T IMPLEMENT YET)

- **Browser Automation**: `true`/`false` - Enable/disable browser automation (default: `true`)
- **Browser Profile**: Named browser profile for automation
- **ChatGPT Username**: Username for ChatGPT profile discovery
- **Codex Workspace**: Cloud workspace identifier for Codex
- **Workspace**: Generic workspace identifier for cloud agents

###### Scheduling (PLANNED — see [Scheduled-Tasks.md](Scheduled-Tasks.md))

The Scheduling section is collapsed by default. When a schedule is
configured, the launch button label changes to **"Schedule"** and the
task entry creates a `ScheduledTask` record (POST `/api/v1/scheduled-tasks`)
instead of launching a one-off run. All other Advanced Options fields
(prompt, agent, sandbox profile, working copy mode, delivery, etc.)
become the `task_spec` reused on each scheduled run.

- **Enable Scheduling**: Checkbox. When unchecked (default), the
  remaining fields are hidden and the launch button stays at "Go".
- **Schedule Spec**: Text field accepting one of:
  - 5-field POSIX cron (`"0 * * * *"`, `"@daily"`, `"@hourly"`)
  - ISO 8601 duration (`"PT2H"`, `"P1D"`)
  - RRULE subset (`"FREQ=WEEKLY;BYDAY=MO"`)
  - Natural-language hint (`"every hour"`, `"every weekday at 9am"`)
    — the TUI debounces a call to `POST /api/v1/scheduled-tasks/validate-schedule`
    and translates the hint into a canonical spec before saving.
- **Timezone**: IANA timezone selector (default `UTC`). Common
  presets (UTC, host local, `Europe/Berlin`, `America/New_York`,
  `Asia/Tokyo`) plus a free-text autocomplete.
- **Concurrency Policy**: `Allow` (default) | `Forbid` | `Replace`.
- **Misfire Policy**: `RunOnce` (default) | `RunAll` | `Skip`. When `RunAll`
  is selected, a `Catch-up Window (secs)` field appears (default
  21600).
- **Jitter (secs)**: Integer 0..`scheduled_tasks.jitter_cap_secs`.
  Default 0.
- **Max Completed Runs** / **Max Failed Runs**: History-retention
  caps (defaults 100 / 100).
- **Natural-language Hint**: Free-text description stored verbatim
  on the row for display + manager-agent round-tripping.
- **Next 5 Fires Preview**: Read-only multi-line panel showing the
  next 5 wall-clock fires in the configured timezone, refreshed via
  the `validate-schedule` endpoint whenever any scheduling field
  changes.

When scheduling is enabled and the operator presses **Enter**, the
TUI POSTs to `/api/v1/scheduled-tasks` instead of `/api/v1/tasks`;
the dashboard transitions to the **Scheduled Tasks** view focused
on the newly created row.

**Option Navigation**: `keys:navigate-left`/`keys:navigate-right` move between left and right columns. `keys:navigate-up`/`keys:navigate-down` navigate within each column. `keys:move-to-next-field` cycles through all controls in left-to-right, top-to-bottom order.

##### Right Column: Launch Shortcuts & Menu

The right column provides launch action selection with keyboard shortcuts:

- **Launch in new tab** - Type `t` when menu is visible (launches the task in a new tab/window in the multiplexer)
- **Launch in split view** - Type `s` when menu is visible (auto-detects vertical/horizontal split based on longer edge)
- **Launch in horizontal split** - Type `h` when menu is visible (creates horizontal split pane)
- **Launch in vertical split** - Type `v` when menu is visible (creates vertical split pane)
- **Focus variants**: Capital letters `T`, `S`, `H`, `V` launch and automatically focus the new task window/pane

**Launch Menu Navigation**: `keys:navigate-up`/`keys:navigate-down` navigate between launch options. `keys:activate-current-item` selects the highlighted option. Single letters (t/s/h/v) or capitals (T/S/H/V) can be typed directly to select when modal is visible.

- **Modal dismissal and changes**:
  - **'Space' key**: Toggles boolean values and opens enum selection popups for editing option values
  - **'Enter' key**: Applies changes and closes the modal, preserving any modifications made to the launch options (when inside an enum popup, Enter selects the value instead)
  - **'Esc' key**: Discards all changes and restores the original configuration from before the modal was opened
  - **Split launch shortcuts** (t/s/h/v/T/S/H/V): Apply changes, launch the task with the selected split mode, and close the modal
  - **Mouse interactions**: Clickable hint text at the bottom of the modal ("**ENTER** Apply • **Esc** Cancel" on first line, "**SPACE** Edit Value" on second line) provides visual cues and mouse click support for actions
  - **Focus restoration**: After applying changes, canceling, or using split launch shortcuts, focus returns to the task description textarea, allowing the user to immediately continue editing their prompt
- **Default focus**: Left column options when modal opens
- **Visual feedback**: Highlighted selection in both columns, clear keyboard shortcuts displayed, and interactive hint text at bottom with bold key indicators

##### TUI lifetime Persistence Behavior

- **Advanced Options Preservation**: When you configure advanced options and launch a task, those options are automatically applied to the next draft card. This allows you to quickly launch multiple tasks with the same configuration without repeatedly opening the modal. Each draft card maintains its own advanced options, so if you create multiple draft cards (Ctrl+N), each can have different options configured.

- **Split Mode Memory**: The TUI remembers your last selected split mode (t/s/h/v/T/S/H/V) for the current TUI lifetime. When you press Enter or click "Go" without opening the advanced options modal, the task launches using your last selected split mode. This provides a convenient workflow where you can select your preferred split mode once and then launch multiple tasks with the same layout.

- **TUI-Lifetime-Only Storage**: Both advanced options and split mode preferences are stored only in memory during the TUI lifetime. They are not written to configuration files and will reset to defaults when you restart the TUI. This design prevents temporary launch preferences from polluting persistent configuration while still providing convenience within a session.

- **Default Behavior**: If no split mode has been selected in the current TUI lifetime, pressing Enter or clicking "Go" uses the configured default split mode from your settings. The first time you use a split mode shortcut (t/s/h/v/T/S/H/V), that becomes the TUI lifetime default.

##### Configuration Policies as Top-Level Options

To determine its defaults, the advanced launch options modal respects the following configuration policies that can be set as top-level configuration options:

```toml
# Sandbox defaults (CLI.md section reference)
sandbox = "local"
working-copy = "auto"
fs-snapshots = "auto"
allow-egress = false
allow-containers = false
allow-vms = false

# Agent defaults
non-interactive = false
record-output = true
notifications = true
browser-automation = true

# Task management defaults
create-metadata-commits = true
delivery = "pr"
push-to-remote = false

# Browser automation defaults
browser-profile = "default"
chatgpt-username = ""
codex-workspace = ""
workspace = ""

# Fleet defaults
fleet = "default"
```

These policies serve as defaults in the advanced launch options modal but can be overridden per-task. They are stored in the standard Agent Harbor configuration hierarchy (user/system/repo/repo-user scopes).

#### Modal Navigation (Telescope-style)

- **keys:navigate-up`/`keys:navigate-down**: Navigate through options in fuzzy search
- **keys:activate-current-item**: Select current item
- **keys:dismiss-overlay**: Close modal
- **keys:navigate-left`/`keys:navigate-right** or **keys:increment-value`/`keys:decrement-value**: Adjust model instance counts in model selection

#### Advanced Launch Options Modal Navigation

The advanced launch options modal uses a two-column navigation system:

- **Left/Right Arrows**: Move between left column (options) and right column (launch menu)
- **Up/Down Arrows**: Navigate within the current column
- **Tab**: Cycle through all controls in left-to-right, top-to-bottom order
- **Space key**: Toggle boolean values and open enum selection popups in the options column
- **Enter key**: Apply changes and close modal (or select value when inside enum popup), preserving any modifications made to launch options
- **'Esc' key**: Discard changes and restore original configuration, then close modal
- **Mouse clicks**: Clickable hint text at bottom of modal provides visual feedback and mouse interaction support for Apply and Cancel actions
- **Shortcut Keys**: Single letters (t/s/h/v) or capitals (T/S/H/V) directly select launch options and immediately launch the task
- **Focus Behavior**: Modal opens with focus in left column; maintains focus position when switching columns; returns focus to task description textarea after closing
- **Visual Hints**: Single-line hint display at bottom: "ENTER Apply • Esc Cancel • SPACE Edit Value" with semantic color coding (success/error/primary colors for keys, bold styling for emphasis)

#### Task Information Modal

The Task Information modal displays read-only execution metadata for active and completed tasks:

**Access**:

- Keyboard: Press `i` when an active/completed task card is focused
- Mouse: Click the Info button (`╭──────╮` / `┤ Info ├` / `╰──────╯`) in the task card header

**Display Layout**:

- **Title**: "Task Information" (centered)
- **Field Groups** (structured with labels and two-line format: label on top, value below with indentation):
  - Sandbox Configuration (two-column): Working Copy Mode, FS Snapshot Mode
  - Execution Configuration (two-column, conditional): Agent, Model
  - Working Directory (single-column, with line wrapping for long paths and ~ replacement for home directory)
  - Repo (single-column)
  - Working Branch (single-column, displays task ID)
  - `*` Base Branch (single-column, displays source branch)

**Navigation**:

- **`keys:dismiss-overlay`** or click "Esc": Close modal
- **Mouse**: The "Esc" text at the bottom is clickable
- Non-scrollable fixed layout showing all fields

**Visual Design**:

- Bordered modal with rounded corners (charm-style)
- Labels in default text color
- Values in muted color with 3-space indentation
- Icon + label format for each field
- Proper spacing between field groups (blank lines)
- Fixed "Esc close" hint at bottom (left-aligned, with "Esc" in primary bold)

#### Session contraction record

A session started from a named starting point shows its **contraction record**, read from its admitted execution contract (`GET /api/v1/sessions/{id}/execution-contract`, `contract.contraction`; [Named Starting Points](Named-Starting-Points.md) § "A contracted session (NSP4)"): the starting point, its cache mode and artifact, each removed repository with why it was removed (admission's per-repository `removalReasons`, else the record's `reason`), the remaining repositories, and the removed or rebuilt artifacts; a session over the full selection reads "full selection: nothing removed". The text is the contract type's canonical `ContractContraction::display_lines`, which the CLI prints too. `ah_tui::view_model::session_contraction` holds the state and the read (a session without an admitted contract, `404`, shows that it has none), and `ah_tui::view::session_contraction_view::render_session_contraction` draws the **Contraction** panel. No live viewer hosts the panel yet; the Task Information modal is its intended host.

### Real-Time Behavior

#### Live Event Streaming

- Active task cards continuously update with agent activity events
- Events sent and processed one at a time for smooth UI updates
- Reconnect logic with exponential backoff for network interruptions
- Buffer events during connection blips to prevent data loss

### Error Handling and Status

- Inline validation messages under selectors (e.g., branch not found, agent unsupported).
- Status bar shows backend (`local`/`<remote-server-hostname>`), and last operation result.
- **Non-intrusive error notifications**: Temporary status messages for failed operations that don't interrupt workflow

### Remote Sessions

- If the REST service indicates the task will run on another machine, the TUI opens the session's pane locally, running the session TUI attached to the remote session (`ah session attach`); its workspace tools run on the remote executor ([Task Window and Workspace Tools](#task-window-and-workspace-tools)).

### Persistence

The TUI maintains user selections and preferences across sessions using multiple storage mechanisms:

#### Database-Persisted State

The local database stores session-specific selections that change frequently:

- **Agent Selector State**: Last selected agents with counts, used as defaults for new draft task cards
- **Repository and Branch Selections**: Per-repository preferences for branch and repository choices
- **Draft Task Persistence**: Complete draft states with auto-save and restoration across sessions

For detailed technical information about storage mechanisms, database schemas, and persistence implementation, see [State-Persistence.md](State-Persistence.md).

#### Configuration-Persisted State

User configuration files store preferences that are set less frequently:

- **Theme Preferences**: Selected theme preference is persisted in the user home configuration.

For detailed information about configuration file locations, precedence rules, and available configuration options, see [Configuration.md](Configuration.md).

### Data Loading Strategy

To ensure an instantaneous startup experience, the TUI employs a "stale-while-revalidate" pattern for critical data sources, avoiding blocking operations during the initial render loop.

#### Agent Catalog Loading

The list of available agents and their models is loaded using a two-tiered approach:

1. **Instant Cache / Defaults**: On startup, the TUI immediately loads the agent catalog from an in-memory or persisted cache. If no cache exists, it falls back to a hardcoded set of "known good" default agents (e.g., built-in definitions for Claude, Codex) with their default model lists. This ensures the agent selection menus are populated immediately.

2. **Asynchronous Background Refresh**: Concurrently, a background task is triggered to perform dynamic discovery. For agents that support ACP (Agent Client Protocol), the system spawns the agent binary and performs a brief handshake (`initialize` -> `session/new`) to request the authoritative list of supported models, then immediately terminates the session. This probing happens in the background and does not block the UI.

3. **Reactive Update**: Once the background discovery completes, the internal catalog state is updated, and the UI (if looking at an agent list) invalidates its derived state to show the newly discovered models or agents.

##### Unified Agent Model with ACP Support

Agents are represented as single catalog entries regardless of their protocol capabilities. An agent's ACP support is indicated by the presence of an `acp_stdio_launch_command` field in its metadata:

- **Claude Code**: Single `Claude` entry with `acp_stdio_launch_command` set to `claude-code-acp` when installed. Models are probed via ACP to get the actual list (e.g., sonnet, haiku, opus with their variants).

- **Codex**: Single `Codex` entry with `acp_stdio_launch_command` set to `codex-acp` when installed. Models are probed via ACP to get the actual list (e.g., gpt-5.1-codex variants with reasoning levels).

- **OpenCode, Goose**: Native ACP agents where the primary binary itself supports ACP (e.g., `opencode acp`, `goose acp`). These always have `acp_stdio_launch_command` set.

- **Other agents** (Gemini, Cursor CLI, etc.): May or may not support ACP. The catalog reflects their actual capabilities.

The key principle is: **there are no separate "ACP versions" of agents**. Claude is Claude, with or without the ACP wrapper installed. The wrapper simply enables ACP protocol support and dynamic model discovery.

##### Model Discovery Flow

```
┌─────────────────────────────────────────────────────────────────┐
│                     TUI Startup                                  │
├─────────────────────────────────────────────────────────────────┤
│  1. Load cached/default catalog (instant)                       │
│     - Claude: [sonnet, haiku, opus] (defaults)                  │
│     - Codex: [gpt-5.1-codex, gpt-5.1-codex-mini] (defaults)     │
│                                                                  │
│  2. Check for ACP wrappers in PATH                              │
│     - claude-code-acp found? → set acp_stdio_launch_command     │
│     - codex-acp found? → set acp_stdio_launch_command           │
│                                                                  │
│  3. Background: For agents with acp_stdio_launch_command        │
│     - Spawn agent, send initialize + session/new                │
│     - Extract availableModels from SessionModelState            │
│     - Kill session immediately                                  │
│     - Update catalog with discovered models                     │
│                                                                  │
│  4. UI receives catalog update notification                     │
│     - Re-render agent selection dialog with new models          │
└─────────────────────────────────────────────────────────────────┘
```

This architecture ensures:

- **Instant startup**: Default models shown immediately
- **Accurate models**: Actual models discovered in background
- **Single source of truth**: One entry per agent, not separate "native" and "ACP" variants
- **Real-time updates**: TUI reflects discovered models as they become available

#### Repository and Branch Loading

A similar pattern applies to repository and branch lists:

1. **Cached/Local State**: Immediate access to the previously known state.
2. **Background Enumeration**: Asynchronous tasks fetch the latest branch lists from the VCS or remote API.
3. **UI Convergence**: The UI updates to reflect the current reality once data is available, without freezing the interface.

### Visual Design & Theming

#### Charm-Inspired Aesthetics

The pinned and manager windows (their bars, sidebars and session column) follow the round-4 design: plain symmetric bands and no boxes (AAT-AREQ8), the glyph vocabulary (AAT-AREQ13), motion by colour (AAT-AREQ14) and the fallback ladder (AAT-AREQ15). The rules below apply to the dashboard screen's card grid and to modal dialogs.

The TUI follows Charm (Bubble Tea/Lip Gloss) design principles with multiple theme options:

- **Default Theme**: the account's GUI theme in true colour ([TUI-Color-Theme.md → TCT-AREQ3](TUI-Color-Theme.md#tct-areq3-the-tui-follows-the-accounts-theme-in-true-colour-by-default)); Catppuccin Mocha is a named theme the user can pick, a dark theme with cohesive colors
  - Background: `color:bg`
  - Surface/Card backgrounds: `color:surface`
  - Text: `color:text`
  - Primary: `color:primary` (blue for actions)
  - Accent: `color:accent` (green for success)
  - Muted: `color:muted` (secondary text)
- **Multiple Theme Support**: Users can choose from various themes including:
  - Catppuccin variants (Latte, Frappe, Macchiato, Mocha)
  - Other popular dark themes (Nord, Dracula, Solarized Dark, etc.)
  - High contrast accessibility theme
- **Brand Identity**: See [Brand-Style-Guide.md](Brand-Style-Guide.md) for logo, gradient colors, and usage rules
- **Rounded borders**: `BorderType::Rounded` on the dashboard's cards and on modal dialogs (never in the windows' bars, sidebars or session column, AAT-AREQ8)
- **Proper padding**: Generous spacing with `Padding::new()` for breathing room
- **Powerline-style titles**: ` Title ` glyphs for card headers
- **Truecolor support**: 24-bit RGB colors, reduced along the fallback ladder (TCT-AREQ4)

#### Component Styling

- **Cards**: Rounded borders, themed backgrounds, proper padding
- **Buttons**: Background color changes on focus, bold text
- **Modals**: Shadow effects, centered positioning, fuzzy search interface
- **Status indicators**: the state marks of the glyph vocabulary (AAT-AREQ13): `✓` completed, `⠤` working, `◉` waiting, `◦` idle, `✕` failed; a draft is the word `Draft`

#### Selection Dialog Styles

The TUI supports two distinct styles for selection interfaces:

#### Modal Dialog Styling

Modal dialogs use a clean, minimal design:

- **Single Border**: Outer rounded border provides sufficient visual containment
- **Separator Lines**: Horizontal separator lines divide content sections instead of nested rectangles
- **Contextual Instructions**: Clear labels and instructions for user actions
- **Consistent Theming**: Follows Charm-inspired design with proper color usage
- **Shadows**: The dialog drops shadow over the underlying content

#### Input Handling Libraries

The TUI uses specialized Ratatui ecosystem crates for enhanced input handling:

- **tui-textarea**: Multi-line text editing with advanced features
- **tui-input**: Single-line input for modals

##### Picker Dialog

Approved by the operator on 2026-11-12. ◐ Milestone M13 of
[the status-row plan](../milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org):
the picker, the repository and branch dialogs and the agent multi-selector's
filter and list keys are implemented; the account picker and the inline
instances for the existing-tasks filter controls are planned.

One **picker** is the common definition of every single-choice selection
dialog of the TUI: a list of items under a filter box, from which the operator
chooses one item. The repository and branch dialogs of the task entry, the
existing-tasks filter controls ([inline style](#inline-selection-dialogs)) and
the [account picker](Credentials-Management.md#account-picker) are instances of
it. The agent multi-selector
([Agent Multi-Selector Modal](#agent-multi-selector-modal)) is the same dialog
plus instance counts. A section that describes one instance states only what
the instance adds: its items, its match fields, its default order, which items
it disables and why, and what choosing does. It does not restate a rule below.

###### TPK-AREQ1: One picker, two styles

Every instance is drawn and behaves as the picker, in the style chosen by
`tui.selection-dialog-style` ([Configuration option](#configuration-option)): a
modal dialog, or an inline dialog placed over the control that opened it. An
instance supplies its items and its options; it supplies no key handling,
filtering or drawing of its own. _Why_: one definition keeps filtering, key and
mouse handling the same in every dialog. _Observed_: one view model
and one renderer serve the repository, branch and account pickers, and a
behaviour of the list (a key, a click, a disabled item) is changed in one place.

###### TPK-AREQ2: A fuzzy filter at the top

The filter box is at the top of the dialog, above a separator line, and has
focus when the dialog opens. Each typed character refines the list at once; an
empty filter shows every item in the instance's default order.

- Matching is case-insensitive over the item's **match fields**, which the
  instance names (repository: name, path and remote URL; branch: name). An item
  matches when the filter occurs in a field as a substring, or when its
  characters occur in a field in order (a subsequence).
- Ranking: items whose field contains the filter as a substring come first;
  the others follow by how many characters matched, with a bonus for
  consecutive ones; equal scores keep the instance's default order. (The
  scores are 100 for a substring and else 10 per matched character plus 5 per
  consecutive one; the picker orders by them while a filter is typed.)
- The matched characters are highlighted.
- An item that does not match is hidden, except that an instance may name a
  set of **pinned** items that stay visible below the matches (the model
  selector's non-zero counts).
- When nothing matches the dialog says so; while the items load it shows a
  loading state, and a failed load shows its error in place of the list.

_Why_: the operator chooses by typing a few letters of what they mean.
_Observed_: typing `ftr` lists `feature/new-ui` and `fix/tracker`, with `f`,
`t` and `r` highlighted.

###### TPK-AREQ3: Keyboard and mouse

| Input                                              | Effect                                                                                        |
| -------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| printable characters, `Backspace`                  | edit the filter (the filter box has focus)                                                    |
| `keys:navigate-up` / `keys:navigate-down` (arrows) | move the highlight, in either focus                                                           |
| `PageUp` / `PageDown`, `Home` / `End`              | move by a page, or to the first or last item                                                  |
| `Tab`                                              | move focus from the filter box to the list (and back)                                         |
| `j` / `k` (with focus on the list)                 | move the highlight down and up                                                                |
| `/` (with focus on the list)                       | return focus to the filter box                                                                |
| `keys:activate-current-item` (`Enter`)             | choose the highlighted item (an item that is disabled is not chosen: [TPK-AREQ4](#tpk-areq4)) |
| `keys:dismiss-overlay` (`Esc`)                     | close the dialog without choosing                                                             |
| mouse click on an item                             | highlight and choose it, as `Enter` does                                                      |
| mouse wheel                                        | scroll the list                                                                               |

`j` and `k` are navigation only on the list: with focus on the filter box they
are text, so a filter can contain them. Choosing an item closes the dialog and
returns the item's identifier to whatever opened it; focus then returns as
[Modal Focus Restoration](#modal-focus-restoration) says. _Why_: typing, arrows,
Vim-style keys and the mouse all work, and none steals a character from the
filter. _Observed_: with focus on the filter, `j` appears in the filter box;
after `Tab`, `j` moves the highlight; a click on the third row chooses it.

<a id="tpk-areq4"></a>

###### TPK-AREQ4: Items can be disabled, with a reason

An instance can mark an item **disabled** and gives the reason in words. A
disabled item stays in the list, in its place, drawn in the muted color
(`color:muted`) with its reason beside it. The highlight can rest on it, so its
whole reason is readable in the dialog's hint line, but `Enter` and a click on
it choose nothing and leave the dialog open. A disabled item still matches the
filter. _Why_: hiding an item the operator expected makes them wonder where it
went; showing why it cannot be chosen answers that. _Observed_: in the account
picker an account at its limit is listed, muted, with `5-hour limit, resets in
1h12m`, and pressing `Enter` on it does nothing.

###### TPK-AREQ5: An optional confirm step

An instance may declare a **confirm step**, whose text it supplies for the
chosen item (for example the account picker's confirmation of a switch). Choosing
an item then does not close the dialog: the dialog shows the item's name, the
instance's text, and two actions, **Confirm** and **Back**. `Enter` (or a click
on Confirm) completes the choice; `Esc` (or Back) returns to the list with the
filter and highlight as they were, and a second `Esc` closes the dialog. An
instance with no confirm step completes the choice at once. _Why_: some choices
have a price the operator should read before agreeing. _Observed_: the confirm
text of a chosen item is on screen until `Enter` or `Esc`, and nothing has
happened before `Enter`.

###### The dialogs that are picker instances

| Dialog                           | What the picker gives it and what the instance keeps                                                                                                                                                                                 |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Repository selector              | One implementation of the filter ([TPK-AREQ2](#tpk-areq2-a-fuzzy-filter-at-the-top)) and of `Tab` and `j`/`k` ([TPK-AREQ3](#tpk-areq3-keyboard-and-mouse)); the instance keeps its sort orders, pinning and virtual scrolling.       |
| Branch selector                  | The same filter; the instance keeps its state icons and ahead/behind counts. In `in-place` mode the other branches stay listed, disabled, with the reason "in-place mode works on the checked-out branch" ([TPK-AREQ4](#tpk-areq4)). |
| Agent multi-selector, extensions | The filter, list keys and mouse come from the picker; the counts and checkboxes are the instance's.                                                                                                                                  |
| Account picker                   | [Credentials-Management.md § Account picker](Credentials-Management.md#account-picker).                                                                                                                                              |

The picker is a pure view model (items, filter, highlight, focus, confirm
state) with a pure renderer, so it is tested as the other dialogs are
([TUI-Testing-Architecture.md](TUI-Testing-Architecture.md),
[Testing-TUI-with-Ratatui-TestBackend.md](Testing-TUI-with-Ratatui-TestBackend.md)):
state transitions by injected keys and mouse events, and rendered rows by
`TestBackend` snapshots.

##### Modal Selection Dialogs

The modal style of the [picker](#picker-dialog), used by draft task controls
(Repository, Branch, Model selectors):

- **Full-screen overlay**: Dialog appears over existing content with background dimming
- **Focused interaction**: All input goes to the modal until dismissed
- **Clear boundaries**: Distinct visual separation from underlying interface
- **Use cases**: Complex selections requiring focus and search functionality

The filter box, keys, mouse and confirm step are the picker's.

##### Inline Selection Dialogs

The inline style of the [picker](#picker-dialog), used by existing tasks filter controls:

- **In-place expansion**: Options are displayed immediately after selecting the filter control.
- **Relative dialog position**: The dialog is placed on top of the filter control in such a way that the previously displayed filter value falls precisely in the same place as the now editable input box of the selection dialog.
- **Consistent style**: The style of the dialog resembles the style used for the auto-completion menu or the modal dialogs. Use uses rounded corners and a thin separator line between the input box and the selection choices.
- **Rendered last**: In order for the dialogs to be displayed on top of all other screen content, they are rendered last.

##### Configuration Option

The dialog style preference can be configured via `tui.selection-dialog-style`:

- `modal` (default): Use modal dialogs for all selection interfaces
- `inline`: Use inline dialogs for all selection interfaces where possible
- `default`: Each dialog uses the style prescribed by the designers of the Agent Harbor interface.

### Arena Mode

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — Core arena flow, non-interactive mode, opponent auto-selection, keep/collapse semantics, and token display are fully implemented with 60+ automated tests and 28 DS-\* test scenarios. See [TUI-Dashboard-MVP.status.md](../docs/archive/milestone-status/TUI-Dashboard-MVP.md) and [TUI-Dashboard-Test-Scenarios.md](TUI-Dashboard-Test-Scenarios.md) sections P and F for detailed coverage.

Arena Mode enables side-by-side comparison of two AI agents working on the same task simultaneously. Users observe both agents' progress in real time and select a winner once satisfied.

#### Arena Mode Activation

- **Toggle Button**: A dedicated `⚔ ARENA` button appears in the draft card control row, between the model selector and the Go button.
  - Styled with the primary theme color when enabled, muted when disabled, dimmed when unavailable.
  - **Keyboard**: Navigate to `ArenaModeButton` focus element and press Enter to toggle.
  - **Mouse**: Click the `⚔ ARENA` button directly.
- **Availability**: Arena mode requires at least two connected agent providers from different software families (e.g., Claude + Codex). When only one provider is connected, the button is disabled and dimmed.
- **Default**: Arena mode is disabled by default on new draft cards. Multi-agent selections do not implicitly enable arena mode.

#### Opponent Auto-Selection

When arena mode is enabled, the system automatically selects an opponent agent from a different provider:

- **Primary is Codex**: Opponent preference order — Claude (Opus), Copilot, Gemini, Cursor CLI, Opencode, Goose, Qwen, generic ACP.
- **Primary is Claude**: Opponent preference order — Codex (GPT-5.2), Copilot, Gemini, Cursor CLI, Opencode, Goose, Qwen, generic ACP.
- **Other primary**: Opponent preference order — Codex, Claude, Copilot, Gemini, and remaining providers.
- **Model preference**: For each provider, the system selects the most capable model (e.g., `opus`/`default` for Claude, `gpt-5.2-codex` for Codex). Falls back to any available model from the provider.
- **Same-provider rejection**: Arena mode enforces that the primary and opponent must be from different `AgentSoftware` families. Same-provider pairings are rejected with an error.

#### Opponent Model Selector

- **Focus Element**: `ArenaOpponentModelSelector` appears when arena mode is enabled, allowing manual opponent override.
- **Navigation**: Tab from the arena toggle reaches the opponent model selector before the Go button.
- **Auto-update**: When the primary model or available catalogs change, `refresh_arena_state()` recalculates opponent availability and selection.

#### Arena Launch Flow

When a draft card with arena mode enabled is launched:

1. **Agent pairing**: The primary agent (count=1) and opponent agent (count=1) are packaged as a two-element `launch_agents` vector.
2. **Split mode enforcement**: If no split mode is specified, arena launches default to `SplitMode::Vertical` so both agents are visible side by side.
3. **Non-interactive override**: When `arena_non_interactive` is true (the default), the launch forces `AgentUiStyle::Native` (instead of ACP) so agents produce visible terminal output in their panes, and sets `non_interactive: true` so agents run to completion on a single prompt.
4. **Multiplexer layout**: Each agent gets its own tmux pane within a shared task window. The dashboard card tracks both sessions via `ArenaTaskViewModel`.

#### Arena Card Display

Active arena cards render in an expanded format showing both agents side by side:

- **Left pane**: Primary agent — displays agent name, model, status icon, recent output lines, elapsed time, and token counts (`↑in ↓out` format with K/M suffixes).
- **Right pane**: Opponent agent — same layout as left pane.
- **Vertical divider**: 1-column gap between left and right arena panes.
- **Keep buttons**: When the arena is finalized (a winner has been marked), each side shows a "Keep" button as a clickable hit zone.
- **Battle-complete indicator**: Non-interactive arena tasks that reach a terminal state (both sides completed/failed) display a `⚔` prefix in the card title and use the primary theme border color.

#### Non-Interactive vs Interactive Mode

Arena mode supports two operational modes, controlled by the `agent.arena-non-interactive` configuration key:

##### Non-Interactive Mode (`arena-non-interactive = true`)

- Agents receive a single prompt and run to completion without reprompting.
- When a side transitions from `Running` to `Paused` (turn complete), the state is remapped to `Completed` for that side.
- Both panes persist after completion — the loser is **not** killed and the arena is **not** auto-collapsed.
- The user can review both agents' work and select a winner at leisure.
- `battle_complete` is set when both sides reach a terminal state (Completed, Failed, or Cancelled).

##### Interactive Mode (Default: `arena-non-interactive = false`)

- Agents can be reprompted multiple times.
- `Paused` state remains `Paused` (not remapped) — agents show as idle/waiting for reprompt.
- Picking a winner kills the loser and collapses the arena to a single-agent card view.

#### Winner Selection and Arena Collapse

- **Mark winner**: Click "Keep Left" or "Keep Right" (mouse hit zones) to mark the winner. Programmatically via `mark_arena_winner(ArenaSide)`.
- **Collapse**: `try_collapse_arena_to_winner()` converts the arena card to a normal single-agent card:
  - Requires the arena to be finalized (winner marked) and the loser to be in a terminal state.
  - Copies the winner's session ID, display name, agent info, token counts, and timing data to the parent card.
  - Resets `battle_complete` and card state to match the winner's state.
  - Sets `arena = None` — the card renders as a normal task card going forward.
  - `arena_originated` remains `true` so metrics display continues using the arena format.
- **Force collapse**: `force_collapse_arena()` bypasses the loser terminal state check for cases where immediate cleanup is needed.

#### Arena Event Processing

Arena cards route incoming `SessionEvent`s to the correct side using `side_for_session_id()`:

- **Status events**: Update the per-side `TaskState`. Non-interactive mode remaps `Paused` → `Completed`. The overall card state is derived via `derive_arena_card_state()` which considers both sides and winner/loser status.
- **Log events**: Route to the correct side's `recent_output` buffer and accumulate per-side token estimates.
- **RawAcpMessage events**: Route to the correct side for token estimation.
- **After collapse**: Only events from the winning session are processed; loser events are silently dropped.

#### Arena Configuration

```toml
[agent]
# Whether arena mode is non-interactive (default: false).
# When false (the default), agents can be reprompted and picking a
# winner kills the loser and collapses the arena to a single card.
# When true, arena agents run to completion on a single prompt and
# picking a winner does not kill the loser or collapse the arena.
arena-non-interactive = false
```

This setting is exposed in the TUI Settings dialog under the Agent tab and can be overridden per-task in the Advanced Launch Options modal via the `arena_non_interactive` field.

#### Arena Workspace Isolation _(Partial)_

- **Current default**: Arena tasks launch with `WorkingCopyMode::InPlace` (same as normal tasks).
- ⏳ **Planned**: Settings UI toggle for arena-specific workspace isolation mode (CoW overlay, git-worktree) so arena agents don't conflict by modifying the same files. The `working_copy_mode` metadata field exists in the task infrastructure but no settings UI exposes it for arena-specific defaults.

### Tmux Text Selection & Auto-Scroll

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — Commit 8e2ca1658.

The TUI provides native terminal text selection with auto-scroll support when running inside tmux:

- **F2 Mouse Capture Toggle**: On the dashboard screen (the card grid), press `F2` to toggle mouse capture on/off (in the pinned and manager windows `F2` is `keys:toggle-context-sidebar`; there the toggle is a command palette entry). When off, the terminal emulator handles mouse events natively, enabling drag-to-select, native scroll, and clipboard operations.
- **Native Auto-Scroll in Agent Panes**: When a task agent window is open in tmux, the terminal operates without ratatui alternate screen mode. Raw PTY output is mirrored directly to stdout, enabling native terminal scroll behavior:
  - Click and drag to select text in agent panes
  - When the mouse reaches the top or bottom edge of the viewport, the terminal auto-scrolls naturally
  - Release to complete selection; paste works via OSC 52 clipboard
- **Implementation**: tmux mouse mode is disabled globally (`mouse off`) so the native terminal emulator handles selection. Mouse tracking and alternate screen escape sequences are filtered from the PTY output to prevent interference.
- **Status bar feedback**: When F2 toggles mouse capture, a transient status message appears in the status bar (for example: "Mouse capture re-enabled", "Mouse capture enabled", or "Mouse capture disabled (tmux scroll/select enabled)").

### Multi-Dashboard Isolation

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — See DS-211, DS-212, DS-233 in [TUI-Dashboard-Test-Scenarios.md](TUI-Dashboard-Test-Scenarios.md).

Multiple dashboard instances can run side by side without interference:

- **`--name` Flag**: `ah tui --name dev` creates a fully isolated dashboard instance with a separate tmux socket (`agent-harbor-dev`), session name, and log file.
- **Auto-Naming**: When `--name` is not specified but a default session already exists, the TUI auto-generates a unique instance name ("2", "3", ...) so each `ah tui` invocation gets a fresh isolated instance.
- **Instance Validation**: Instance names must be non-empty, alphanumeric (plus hyphens and underscores), and at most 32 characters.
- **Propagation**: The `--name` flag is propagated to the dashboard subprocess so it inherits the instance identity and correctly resolves its tmux socket and log paths.
- **Truecolor Support**: Secondary dashboard instances set `terminal-features` before client attachment (via `install_tmux_truecolor_pre_attach()`) to ensure truecolor works correctly in detached-then-attached sessions.

### Token Usage Display

**Implementation Status**: **PARTIAL** (February 2026) — `token_usage.rs` accumulation is implemented, dashboard footer output totals are implemented, and context-percent wiring remains incomplete.

The TUI tracks token usage for active agent sessions:

- **Data Source**: Token counts are accumulated from `TurnComplete` events, which report per-turn input and output token usage.
- **Display Format (dashboard footer)**: Session-wide output token summary shown as `↓ <count> total out`.
- **Context percentage**: `TokenUsageVM` computes percentage values and threshold colors. The Agent Activity view currently renders a placeholder context percentage and is not yet fully wired to live per-session token updates end-to-end.
- **Color-Coded Thresholds**:
  - **Normal** (<80%): Default text color — context window has ample room.
  - **Warning** (80–94%): Warning color (yellow) — context window nearing capacity.
  - **Critical** (≥95%): Error color (red) — context window nearly exhausted.
- **Default Context Limit**: 200,000 tokens when the model's actual limit is unknown.
- **Arena Support**: Each arena side tracks its own token usage independently, displayed as `↑in ↓out` with K/M suffixes.

### Branch Creation Dialog

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — `branch_creation_model.rs` + `branch_creation.rs`.

An interactive dialog for creating new branches directly from the branch selector:

- **Activation**: Triggered from the branch selector modal when the user opts to create a new branch.
- **Fields**:
  - **Branch Name Input**: Text input with real-time validation feedback.
  - **Base Branch Dropdown**: Select the branch to fork from.
  - **Checkout Toggle**: Option to immediately check out the new branch.
  - **Create / Cancel Buttons**: Confirm or dismiss the dialog.
- **Validation** (`BranchNameValidation`):
  - `Empty` — branch name must not be blank.
  - `InvalidCharacters` — only git-safe characters allowed, with specific feedback on offending characters.
  - `AlreadyExists` — prevents creating a duplicate branch name.
  - `ProtectedPattern` — warns on names matching protected patterns (e.g., `main`, `master`) but does not block creation.
- **Visual Design**: Modal with rounded borders and shadow effect, minimum 70×22 dimensions. Title displayed in the floating box style (`┤ Create Branch ├`).

### Repository Selector

**Implementation Status**: ✅ **IMPLEMENTED (core)** (February 2026) — `repository_selector_model.rs` builds the repository dialog as a picker instance (`repository_picker`; pin metadata wiring is partial in current dashboard integration path).

The repository selector is an instance of the [picker dialog](#picker-dialog) and adds the following to it:

- **Fuzzy Search**: the [picker's](#picker-dialog) filter (TPK-AREQ2) over the repository's name, filesystem path, and remote URL.
- **State Indicators**: Repositories display loading status, error messages, and current selection state.
- **Pinning**: Repositories can be marked as pinned via metadata (`repo.get_metadata("pinned")`). Pin-first sorting is active in metadata-backed selector paths; the current dashboard integration path uses simple repository entries without pin metadata.
- **Sort Orders**: RecentFirst (default), Alphabetical, ByPath, ByRelevance (when search is active).
- **Virtual Scrolling**: Efficient rendering for large repository lists with `scroll_offset` and `visible_count` tracking.
- **Current Repository Highlight**: The currently active repository is visually distinguished in the list.

### Accessibility

- **Theme Selection**: Multiple themes including high-contrast accessibility theme
- **High-contrast theme option**: Enhanced contrast ratios for better visibility
- **Full keyboard operation**: All features accessible without mouse
- **Predictable focus order**: Logical tab navigation through all interactive elements
- **Charm theming**: Provides excellent contrast ratios and visual hierarchy
