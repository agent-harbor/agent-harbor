---
title: Session Viewer Status Bar
status: Approved (operator, 2026-11-05)
last_updated: 2026-12-08
---

# Session Viewer Status Bar

<!-- cspell:ignore natuve -->

The status bar is the one-row strip at the bottom of the session viewer. This
spec is its single source: which segments it shows in which view and when,
their labels, colors and places, what each click target and key opens, how the
row degrades when narrow, which overlays replace it, the row leader mode
shows, and the popups its segments and that row open.

It defines no data. What each figure means is defined by the spec that owns
the data, linked from each segment:

| Figure                                                   | Owner                                                                                                                                                                     |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Prevented halts                                          | [Prevented-Halts-Metric.md](Prevented-Halts-Metric.md)                                                                                                                    |
| Recorded changes and their disk footprint                | [Session-Analytics.md § Snapshots & disk footprint](Session-Analytics.md)                                                                                                 |
| Context occupancy and the context breakdown              | [LLM-Request-Capture.md § Context occupancy](LLM-Request-Capture.md#lrc-areq3) and [§ The context breakdown](LLM-Request-Capture.md#lrc-areq4)                            |
| Session cost and spending rate (API-equivalent and real) | [LLM-Request-Capture.md § The session cost ledger](LLM-Request-Capture.md#lrc-areq2) and [Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost) |
| Runway to rotation                                       | [Account-Limits-Dashboard.md § Runway](Account-Limits-Dashboard.md#al-areq13)                                                                                             |
| Inbox count                                              | [Agent-Activity-TUI-PRD.md § Inbox and Progress in the Status Line](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line)                                      |
| Relay notices                                            | [ah-agent-record.md § Relay guarantees](ah-agent-record.md)                                                                                                               |
| A hub's Agent Harbor version                             | [REST-Service/API.md § Health and Version](REST-Service/API.md#health-and-version)                                                                                        |

The leader key, its followers and the command palette are specified in
[ah-agent-record.md §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder);
this spec places the leader caption (LRK-AREQ5) and the inbox segment
(LRK-AREQ7). The dashboard TUI's footer ([TUI-PRD.md](TUI-PRD.md)) is
another surface and is not covered here. The WebUI offers the cost, spending
rate, context, runway and account features of this spec with similar
interaction, on its task details page
([WebUI-PRD.md § WebUI parity with the status row](WebUI-PRD.md#webui-status-row-parity),
WPAR-AREQ1 to WPAR-AREQ4); it references the requirements here and does not
restate them.

## Views

The session viewer has three presentations, and one shared renderer draws the
status bar for all of them (`crates/ah-tui/src/view/status_bar.rs`), so the bar
stays put across a runtime UI switch
([ah-agent-record.md §6.0.2](ah-agent-record.md#602-runtime-ui-switch-native-tui--agent-activity)):

- **Native live recorder**: the native view of `ah agent record` and every
  recorded `ah <agent>` launch, where keys are the agent's
  ([ah-agent-record.md §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)).
- **Native post-record viewer**: the native view of `ah session view` and
  `.ahr` replay. The `.ahr` replay viewer (`ah agent replay --viewer`) has
  the leader ([ah-agent-record.md §6.0.5 LRK-AREQ9](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)),
  its caption and its own [leader-mode row](#leader-mode); the post-record
  viewer has none of them.
- **Agent Activity view**: [Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md),
  live or recorded.

## Authoritative requirements

Operator decisions of 2026-11-04 and 2026-11-05, approved 2026-11-05
(SVSB-AREQ1 to SVSB-AREQ10), and of 2026-11-15, approved 2026-11-15
(SVSB-AREQ11, SVSB-AREQ12), with SVSB-AREQ12's replay-viewer and
attach-viewer parts approved 2026-11-17; and of 2026-11-19, refined
2026-11-21 (SVSB-AREQ14, implemented); and of 2026-12-02 (SVSB-AREQ15 to
SVSB-AREQ18, and SVSB-AREQ7 and SVSB-AREQ14 amended by them); and of
2026-12-04 (SVSB-AREQ19, with its TUI destination decided 2026-12-07); and of 2026-12-09 (SVSB-AREQ20, amending
SVSB-AREQ14). SVSB-AREQ13 is
still proposed; its widget is live in the live recorder and the post-record
viewer (the replay viewer is given no port that configures a tool yet).
SVSB-AREQ21 (the TUI and LLM buttons in the centre, operator feedback of
2026-12-08) is approved (2026-12-12) and amends SVSB-AREQ14.

<a id="svsb-areq1"></a>

> **One status row for both renderings (operator, 2026-11-19).** "the status
> line is shared between our own agent activity and the third-party TUI (and we
> have the shortcuts that switch between them). The TUI and WebUI should use
> consistent workflows and terminology, so feel free to align the design of
> the TUI to the latest changes to the WebUI." The Agent Activity view and the
> agent's native TUI show the same row, from the same template and
> SVSB-AREQ14 groups. Its leader caption (`Ctrl+6 then`, SVSB-AREQ20) is shown in both,
> and only the switch affordance's destination differs. Where this document's
> per-view templates or "Shown when" rules differ between the two, they are to
> be aligned to this rule. The TUI follows the WebUI's workflows and terms:
> Questions, Next in inbox, New conversation, All shortcuts, GUI/TUI/LLM,
> and the indicator order.

### SVSB-AREQ1: The changes segment follows the snapshot mode

A session that runs with filesystem snapshots disabled (`--fs-snapshots
disable`) shows no changes segment in any view, and the recorded-changes
command is not offered. With snapshots enabled the segment is shown.
_Why_: with snapshots disabled the count can only be 0. _Observed_: an
`ah claude --fs-snapshots disable` session's row contains no `changes
recorded`.

<a id="svsb-areq2"></a>

### SVSB-AREQ2: No scroll position in the row

The row shows no scroll position (such as `42/61 ↕`) in any view. _Why_: it
carries nothing the operator uses. _Observed_: no `↕` in any rendered row.

<a id="svsb-areq3"></a>

### SVSB-AREQ3: `N% ctx`, clickable

The context figure reads `N% ctx` and is shown whenever a usage source is
attached, including the native live recorder of a session launched through
the remote LLM proxy. Clicking it, or the leader followed by `c` in the
native live recorder and the `.ahr` replay viewer, opens the
[context breakdown](#context-breakdown).
_Why_: the long label wasted width and the figure was not explorable.
_Observed_: a remote-proxy Claude Code session shows a nonzero `N% ctx` that
opens the breakdown.

**As implemented (M3, 2026-11-09).** The usage source is the session's
usage records (LLM-Request-Capture.md LRC-AREQ1), which reach every view as
session events (`llm_usage`, bridged into the core session event
`LlmUsage`) and feed one usage ledger per view:

- the native live recorder attaches its feed from the first frame, so the
  segment reads `0% ctx` until the first main request completes;
- the native post-record viewer reads the records of the recording it just
  finalized, and the `.ahr` replay viewer (`ah agent replay --viewer`, which
  the dashboard opens for a finished session) those of the recording it
  replays;
- `ah session view` reads them from the session's event stream (its history,
  then live), from the daemon or the hub.

A view with no records (a recording made before the recorder wrote them, a
structured-only ACP session, which runs outside the recorder) shows no
segment. The `.ahr` replay viewer, which is not a switchable view, opens the
same popup from its row's `N% ctx` cells and as its leader followed by `c`
(ah-agent-record.md §6.0.5 LRK-AREQ9), and closes it on `Esc` or a click
outside.
`ah session attach` draws its own one-line
chrome (Live-Upgrades-M3-Snapshot-Attach-Design.md § The viewer), not this
row; its leader followed by `Tab` or `F4` opens the AH TUI, and followed by `v`
the [version popup](#the-version-popup-in-the-attach-viewer).

The follower is `c` (`keys:show-context-breakdown`, ah-agent-record.md
§6.0.5 LRK-AREQ2), in either view of the live recorder and in the `.ahr`
replay viewer (LRK-AREQ9). `F2`
(`keys:toggle-context-sidebar`) is the Agent Activity view's own key for its
context sidebar (Agent-Activity-TUI-PRD.md § Context Sidebar), which shows the
same content; it opens no popup in the native view, the post-record viewer or
the replay viewer. The command palette lists the popup as "Show the context
breakdown" (`Ctrl+6 c`). A click on the segment opens the popup in either view
of the live recorder.

<a id="svsb-areq4"></a>

### SVSB-AREQ4: No switch affordance in the native live recorder

The native live recorder's row shows no `Switch to AH TUI` affordance. The
switch remains reachable as the leader followed by
`keys:toggle-agent-activity-ui` and from the command palette. The Agent
Activity view and the post-record viewer keep their affordance. _Why_: the
leader already reaches it, and the row needs the width. _Observed_: the
native live row contains no `Switch to AH TUI`.

Operator decision (2026-11-21, Q2): "\"Switch to AH TUI\" is hidden in the
native live recorder (SVSB-AREQ4 stands). Remove the affordance from the
recorder's status row only; the Agent Activity view and the post-record viewer
keep it. It stays reachable through the leader key and the command palette."

<a id="svsb-areq5"></a>

### SVSB-AREQ5: The row's gutter matches the agent's

In the native views the blank columns at the two ends of the row are measured
from the session's third-party agent's own screen: the left gutter is the
inset of the agent's bottom-most text row, and the right gutter is that row's
right inset when the row reaches the right side and the left gutter otherwise
([Gutters](#gutters) gives the rules). The row keeps the gutter table's inset
until a gutter has been measured, and `tui.status-bar.gutter`
([Configuration](#configuration)) can set the gutter instead. _Why_: the row
should line up with the agent's own footer, whatever agent it is. _Observed_:
in a Claude Code session the row's first glyph is in the same column as
Claude Code's `⏵⏵ bypass permissions` line; in an agy session it is in the
first column, where agy's `? for shortcuts` footer starts. _Amended 2026-11-12 (approved by the operator 2026-11-12;
the measurement rules are the manager's design, delegated)._

<a id="svsb-areq6"></a>

### SVSB-AREQ6: The session cost, switchable between real and API-equivalent

The row shows the session's cost in dollars. Clicking it opens the
[cost popup](#cost-popup), which breaks the cost down and has a **Show real
cost** checkbox choosing which figure the row shows: the real cost or the
API-equivalent cost. The popup always shows the other figure too. The choice
persists across sessions. _Why_: the operator wants to see what a session
costs in money and how that compares with API list prices. _Observed_: the
row's figure changes when the checkbox is toggled, survives a restart of the
viewer, and the popup shows both figures.

<a id="svsb-areq7"></a>

### SVSB-AREQ7: Runway to rotation, with Switch Account

The `runway` widget shows how long the session's current account lasts before
a rotation is needed. A template may name it; the default templates do not
(SVSB-AREQ17, operator 2026-12-02), and the cost popup names the account, its
limits and their resets instead. Clicking the widget, or the cost popup's
account line, opens the [account popup](#account-popup), which shows
the active account and has a **Switch Account** button. The button opens the
[account picker](Credentials-Management.md#account-picker) (ACCP-AREQ1,
ACCP-AREQ3); choosing an item opens a confirmation that names the target and
states what the switch costs, and confirming performs the operator-initiated
switch. _Why_: the operator wants to anticipate and steer rotations, and to
choose either an account or how Agent Harbor chooses one. _Observed_: in a
template that names it, the segment counts down with the fleet's burn rate;
**Switch Account**, an account
chosen and the confirmation accepted, moves the session's next request to that
account, and an **Auto** entry moves it to the account its strategy picks.
The Switch Account design is approved by the operator on 2026-11-12.

<a id="svsb-areq8"></a>

### SVSB-AREQ8: The row is a user-configurable template of named widgets

What the row shows, and in what order, is a template the user sets in
configuration, naming each widget by its name
([Configuration](#configuration)). The defaults are the
[default templates](#layout). A template can omit any widget except the relay
notice and the leader-mode row, which Agent Harbor always shows because the
operator must not lose them. A template that names an unknown widget is a
configuration error that names it, except that a contributed widget no
enabled Extension declares is a warning in `ah config` (operator, 2026-11-23;
[Configuration](#configuration)); the row shows the rest. _Why_: users want
different things in the row, and extensions add their own. _Observed_: a
template of `{cost} {spacer} {context}` renders exactly those two widgets.

<a id="svsb-areq9"></a>

### SVSB-AREQ9: Extensions contribute widgets

An [Extension](Extensions.md) can contribute status-bar widgets, which a
template names as `<plugin-id>.<widget-id>`. A contributed widget behaves like a
built-in one: it is placed by the template, gives up its space by the same
[narrow-row rules](#when-the-row-is-too-narrow), and its click opens what the
Extension declares. It cannot draw outside its cells or take keys while the
agent has them. _Why_: the row is where session-level signals live, and
Agent Harbor cannot ship every signal a team wants. _Observed_: an Extension's
widget named in the template renders, updates, shortens and opens its panel.

<a id="svsb-areq10"></a>

### SVSB-AREQ10: The spending rate, next to the total, by default

The row shows the session's spending rate in dollars per hour (`$4.20/h`) next
to its total cost, and the default templates show both. The rate follows the
same **Show real cost** choice as the total (SVSB-AREQ6). Clicking it opens the
cost popup. _Why_: the total says what the session has cost; the rate says
what it is costing now. _Observed_: in a busy session the rate rises, in an
idle one it falls toward `$0.00/h`, and toggling the checkbox switches both
figures.

<a id="svsb-areq11"></a>

### SVSB-AREQ11: Every status-row popup is the one shared popup

Approved by the operator 2026-11-15.

Every popup that the status row or its leader-mode row opens is drawn and
driven by one shared status-row popup in `ah-tui`: the context breakdown, the
cost popup, the account popup, the version popup, a contributed widget's
panel popup, and every popup added later. The shared popup owns the frame
(border, title, padding), the placement (anchored to the item that opens it
and clamped to the screen), closing (`Esc` or a click outside), the focus,
keyboard scrolling of content longer than the popup, and redrawing on resize.
Each popup supplies only its content.
[The shared status-row popup](#the-shared-status-row-popup) gives the rules.
_Why_: the popups must behave the same way, and one abstraction is what keeps
them the same. _Observed_: the context breakdown and the cost popup have the
same frame, open above their segments by the same rule, scroll with the same
keys and close on `Esc` and on a click outside, and one test of that
behaviour passes against every popup.

<a id="svsb-areq12"></a>

### SVSB-AREQ12: The Agent Harbor version in the leader-mode row, and the version popup

Approved by the operator 2026-11-15; its replay-viewer and attach-viewer
parts approved by the operator 2026-11-17.

While leader mode is active, the rightmost item of the leader-mode row is the
Agent Harbor version (`Agent Harbor 0.6.17`), flush with the row's right end.
When the row is short of space it is the last item to give way, by the rule
in [The version item](#the-version-item). A click on it opens the
[version popup](#version-popup), which lists the local Agent Harbor version,
then each hub this machine is connected to with its Agent Harbor version,
then the agentic software the session runs under with its versions. Every
value comes from a real source, and one that cannot be found reads `unknown`,
never a guess. `Esc` or a click outside closes the popup (SVSB-AREQ11). This
applies in the live recorder and in the `.ahr` replay viewer, whose leader
([ah-agent-record.md §6.0.5 LRK-AREQ9](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder))
opens a leader-mode row that ends in the same item
([Leader mode](#leader-mode)). In a replay the popup notes that its agent
rows are the recording's and its Agent Harbor and hub rows are the versions
in use now ([Version popup](#version-popup)). The attach viewer (`ah session attach`)
opens the same popup as its leader followed by `v`
([The version popup in the attach viewer](#the-version-popup-in-the-attach-viewer)).
_Why_: the operator needs to see which builds a session involves, in the row
that lists the commands. _Observed_: in leader mode the row ends in
`Agent Harbor <version>`; a click on it shows the local version, each
connected hub's version as the hub's `GET /api/v1/version` answers it, and
the agent CLI's version as the session recorded it; in a replay the agent
row reads the version the recording holds.

<a id="svsb-areq13"></a>

### SVSB-AREQ13: The workspace tools are listed in the row

☐ Proposed (2026-10-23; the operator's request is quoted in
[TUI-PRD.md § Task Window and Workspace Tools](TUI-PRD.md#task-window-and-workspace-tools)).
**Built; live in the live recorder and the post-record viewer.** The session viewers draw the widget and take its
chips' clicks (`StatusWidget::tools` in `crates/ah-tui/src/view/status_bar.rs`;
`SwitchableSession` for the live recorder and the post-record viewer,
`ReplayViewer` for the `.ahr` replay viewer), each asking its workspace tools
port (`crates/ah-tui/src/workspace_tools.rs`) which tools are configured and
opening a clicked one through it, as the followers do. The live recorder and
the post-record viewer are given the `[workspace-tools]` implementation of the
port (`SessionWorkspaceTools`) for their session, whose workspace stays the
tools' working directory after the session ended; the `.ahr` replay viewer is
given no port that configures a tool yet, so there the widget shows no chip
and takes no space.
The `tools` widget shows one chip per configured workspace tool (terminal,
changes viewer, editor), each with its follower from the live keymap after the
resolved leader (`t Shell  g Changes  e Editor`, the leader named once by the
caption at the row's left end, SVSB-AREQ14; ah-agent-record.md §6.0.5 LRK-AREQ2), and a click on a chip does what its key does: it opens the tool in the task's workspace, or
focuses it when it is already open (TWT-AREQ2). A tool with no command
configured has no chip. The post-record viewer has no leader, and the `.ahr`
replay viewer's leader opens only its popups (ah-agent-record.md LRK-AREQ9):
there the chips carry no keys (`Shell  Changes  Editor`) and are clicked. It is
one of the row's contextual shortcut widgets (SVSB-AREQ14;
[Agent-Activity-TUI-PRD.md § Footer Shortcuts](Agent-Activity-TUI-PRD.md#footer-shortcuts--help-modal)
keeps every shortcut in the `?` modal): a task's window runs only the session TUI
(TWT-AREQ1), so the row is where these tools are discovered. _Why_: the
operator asked for the shortcuts to be listed in the session's status bar.
_Observed_: with `terminal` and `editor` configured, the Agent Activity view's
row's left group lists `t Shell  e Editor`; a click on `e Editor`
opens the editor pane, and a second click focuses it.

<a id="svsb-areq14"></a>

### SVSB-AREQ14: The leader caption and the shortcuts on the left, the indicators on the right

Requested by the operator 2026-11-19, refined by the operator's decisions of
2026-11-21 (below), and laid out as the operator decided on 2026-12-02
(decision 4, "New default layout"). Built in
`crates/ah-tui/src/view/status_bar.rs` (the default templates, the leader
caption and the shortcut widgets' click targets); the 2026-12-02 layout is ☐
planned (milestone M16 of the status-row plan). The `tools` widget
(SVSB-AREQ13) is live in the live recorder and the post-record viewer, not yet
in the replay viewer, and the inbox widgets are built but not yet wired to a
live inbox source (see the inbox note below).

The operator, 2026-12-02: the left edge has the leader caption
(`Ctrl+6 then` since SVSB-AREQ20), followed at once by the leader keys (`n New conversation`,
`? All shortcuts`), then the contextual shortcut keys appended to that left
section; there is no centre column, and the indicators move to the right
edge. It mirrors the WebUI's status bar in its terms and its indicator order
([WebUI-Task-Details-Page.md → TDP-AREQ21](WebUI-Task-Details-Page.md#tdp-areq21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)).
_Why_: the caption explains the keys after it only when it comes before them,
and the row reads left to right as one list of commands, then the session's
figures. _Observed_: at 80, 120 and 200 columns the native live recorder's row
starts, after its gutter, with `Ctrl+6 then` (or `Ctrl+6 …`), its
indicators end at the right gutter, and nothing is centred.

- **Two groups.** The default templates have one spacer. The widgets before it
  are left-aligned, the ones after it right-aligned.
- **Left (the leader caption, then the shortcuts)**, in order:
  - `leader`: the leader key, `<leader>`, first, followed by the template's
    text `then` (SVSB-AREQ20);
  - the global leader commands: `new` (`<key> New conversation`) and `help`
    (`<key> All shortcuts`);
  - the global shortcuts that need no leader: `inbox` (the bell with its
    count) and `next` (`Alt+] Next in inbox`);
  - the contextual shortcuts, appended: `tools`, `switch`, `acp` (the ACP
    label, in the switch affordance's slot), and any shortcut widget an
    extension contributes as contextual.

  `leader`, `switch` and `acp` are docked: two spaces separate them from
  their neighbors instead of `•`. A widget followed by template text is set
  off from the next widget by one space (SVSB-AREQ20).

- **Right (indicators)**, in the WebUI's order: `model`, `cost` and
  `cost-rate`, `context`, `halts`, `changes`, then `shared`. The runway is not
  in the default templates (SVSB-AREQ17); a template may name it. A built-in
  indicator whose fact the session's agent already shows on its own screen is
  hidden in the native views (SVSB-AREQ16).
- **Templates with one or two spacers stay valid.** A template with two
  spacers keeps the three-group layout of [Layout](#layout): the widgets
  between the two spacers are centred in the free room.
- **Every command shows its keys** (operator, 2026-11-19: "The TUI status row
  should still show shortcuts for all commands"). Each shortcut widget shows
  the full key sequence that runs it, and is a click target doing what the
  keys do, as in the WebUI.
- **Post-leader keys, after the leader caption.** Agent Harbor's commands in
  the session TUI need the leader
  ([ah-agent-record.md §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder));
  only `keys:inbox-next` and `keys:inbox-prev` do not (LRK-AREQ7). The
  operator, 2026-11-19: "the strategy could be displaying the post-leader key
  before each shortcut and stating at the rightmost items "Press Ctrl+6
  before any AH shortcut" (or something shorter that you can propose)"; the
  operator placed the caption at the left edge on 2026-12-02.
  - Each leader command shows only its post-leader key before its label
    (`n New conversation`, `? All shortcuts`, `t Shell`).
  - Keys that need no leader are written whole (`Alt+] Next in inbox`,
    `F4 Switch to Claude TUI`).
  - The leftmost item is the leader caption: the `{leader}` widget, which
    shows the leader key alone (`Ctrl+6`), and the default template's text
    `then` after it (SVSB-AREQ20): `Ctrl+6 then`, compact `Ctrl+6 …`. It is
    shown while any leader command is shown, and it drops after all of
    them. The wording is the default template's; a user's template may
    write other text.
  - Example, with an inbox source (not yet live, above) and workspace
    tools:
    `Ctrl+6 then n New conversation • ? All shortcuts • ◉ 3 • Alt+] Next in inbox • t Shell • e Editor  F4 Switch to Claude TUI     opus-4 • $3.12 • $4.20/h • 45% ctx`
  - Clicking a label runs its command, whether or not it needs the leader:
    a click never needs the leader. Clicking the caption enters leader mode,
    as before (operator: "all commands are still executable by clicking in
    the terminal on the respective label").
  - The keys are the user's bindings (`keys:*`), never hard-coded.
- The default templates are those of [Layout](#layout)
  (`StatusView::default_template_text()`), with their default priorities
  (SVSB-AREQ15).

- **Inbox widgets not yet live.** `inbox` and `next`, the bell's inbox list
  (decision Q1) and Next's focus of an item's own pane are implemented, but
  shown only while an inbox source is attached, and no production viewer
  attaches one yet: `SwitchableSession::set_inbox_source`
  (`crates/ah-tui/src/switchable.rs`) is called only from tests, and the
  live recorder (`crates/ah-tui/src/record.rs`) attaches none. So today the
  bell and Next in inbox never appear and `Alt+]`/`Alt+[` are the agent's.
  Planned: an inbox source adapter over the server's inbox
  (`GET /api/v1/inbox`, which `ah inbox list` already reads) through the
  daemon, attached by the live recorder and the session viewers
  (ah-agent-record.md LRK-AREQ7).

- **Dropping by priority.** When the row is too narrow, after the shortening
  steps, the row gives up whole widgets by their priorities (SVSB-AREQ15,
  [When the row is too narrow](#when-the-row-is-too-narrow)). The default
  priorities give up the contextual shortcuts first, then the global
  shortcuts, then the indicators, and the inbox widgets last of all.

- _Observed by:_ layout tests at 80, 120 and 200 columns of each view's
  default template; a priority test for the default templates and for a user
  template that overrides them; a click test on each shortcut widget.

Operator decision (2026-11-19), the indicator order, to match the WebUI's
indicator group
([WebUI-Task-Details-Page.md → TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)):
"The TUI indicators can be re-ordered to match the GUI"; and "we don't need
the shield-like symbol in front of N. It can be removed from the TUI as
well". The indicators are model · spend (cost, then spending rate) · context ·
halts prevented · changes recorded; the Halts segment reads
`N halts prevented` (compact `N halts`) and the Changes segment
`N changes recorded · S MB`, with no symbol (`StatusWidget::halts`,
`StatusWidget::changes`; `SessionIndicatorsViewModel::halts_label`,
`changes_label`).

Operator decisions (2026-11-21):

- **Q1, the bell opens the inbox list.** "Today the bell in the TUI status
  row jumps to the next item. Make it open a list of the inbox items (what
  needs the operator: questions, approvals, feedback requests), as the WebUI
  bell popup does: navigate with arrows, Enter goes to the item, Esc closes.
  Prev/Next (`⌥[` / `⌥]` equivalents) keep jumping item by item." The list is
  the [shared popup](#the-shared-status-row-popup) anchored to the bell, its
  rows the attached inbox source's items in the server's order, one row per
  item with its kind and its session's title; `Up`/`Down` move the
  highlight, `Enter` (or a click on a row) goes to the item as Next does
  (its own pane first under a navigator), `Esc` closes.
- **Q3, New conversation is `n`.** "New conversation key in the TUI is `n`
  only. Replace `Ctrl+N` with `n` where the spec says `n` (no text field
  focused)." `keys:new-conversation` defaults to `n`: bare in the post-record
  viewer and the Agent Activity view, after the leader in the live recorder,
  where every bare key is the agent's. `Ctrl+N` stays the dashboard's
  `keys:draft-new-task` (New task).
  _Known gap:_ the standalone Agent Activity view (outside the live
  recorder) shows no New conversation widget, and so offers no bare `n`
  from the row: its view model starts with
  `StatusShortcuts::without_leader(None)`
  (`crates/ah-tui/src/view_model/agent_session_model.rs`), and only the
  live recorder (`SwitchableSession`) replaces that with shortcuts that
  include New conversation.

<a id="svsb-areq15"></a>

### SVSB-AREQ15: Each widget's priority is set in the template

The operator, 2026-12-02 (decision 1): the user decides what goes and what
stays by giving each widget a numeric priority in the template itself. A
template entry may carry a priority after a colon, `{cost:80}`, an integer from
0 to 99; **a higher priority is kept longer**. When the row is too narrow,
after the shortening steps, the widget with the lowest priority gives up its
space first, and of two with the same priority the rightmost first. An entry
without a priority has its widget's default priority
([When the row is too narrow](#when-the-row-is-too-narrow)), and the default
templates write every default priority out, so they give up widgets in the
order they did before this decision. The priorities replace the
`tui.status-bar.tiers` and `tui.status-bar.drop-order` keys, which are no
longer read: the configuration loader reports either key as a fault of its
layer that names the replacement. The shortening steps (the compact forms) are
unchanged. _Why_: one place says what the row shows, in what order and what it
keeps; two side tables said the same about the same widgets. _Observed_: a
user template that gives `{context}` priority 1 and `{help}` priority 99
gives up `N% ctx` before `? All shortcuts` on a narrow row, the default
templates give up widgets in the default order, and a file with `tiers` or
`drop-order` under `[tui.status-bar]` makes `ah config` print a fault naming
the key and telling the user to give the widget a priority in the template.

<a id="svsb-areq16"></a>

### SVSB-AREQ16: An indicator the agent already shows is hidden

The operator, 2026-12-02 (decision 2): in the terminal session viewer, a
built-in widget whose fact the session's agent already shows on its own
screen is hidden. Which facts an agent shows is a record of the
[Agent Capability Model](Agent-Capability-Model.md#acm-areq2) (ACM-AREQ2), per
agent and version, and the viewer asks that record: there is no per-agent case
in the viewer. The widgets and their facts are `model`, `cost`, `cost-rate`,
`context` and `runway`. The native views hide them (the native live recorder,
the native post-record viewer and the `.ahr` replay viewer, which draw the
agent's own screen); the Agent Activity view, which does not draw it, shows
them. A hidden widget takes no space and no separator, like one that is not
shown at the moment, whatever the template says, and its popup stays
reachable by its follower and the command palette. With no record for the
session's agent and version, nothing is hidden. _Why_: the row should not
repeat what is already on the screen above it. _Observed_: the native live
recorder of an agy session shows no model widget, a Claude Code session shows
it, and the Agent Activity view of the agy session shows it.

<a id="svsb-areq17"></a>

### SVSB-AREQ17: The cost popup names the account in use, its limits and their resets

The operator, 2026-12-02 (decision 3): the runway (`⟳ resets <time>`) leaves
the default templates and stays available to user templates; the cost popup
gains one or two lines naming the account in use, its current limits and
when they reset, "mainly to see which account is in use". This applies to
the terminal cost popup and to the WebUI's spending popup alike
([WebUI-PRD.md → WPAR-AREQ1](WebUI-PRD.md#wpar-areq1)). The lines are
specified in [Cost popup](#cost-popup). _Why_: the operator looked at the
runway mainly to see which account was in use, and the account belongs with
the spend. _Observed_: no default template names `{runway}`; in a
remote-proxy session the cost popup, in the TUI and in the WebUI, names the
account that served the latest request and each of its windows' use and
reset.

<a id="svsb-areq18"></a>

### SVSB-AREQ18: New conversation is offered only under Agent Harbor's own multiplexer

The operator, 2026-12-02, deciding how New conversation works in a session
whose terminal multiplexer Agent Harbor did not start (such as a fleet
session launched by `ai --ah-lite` inside the operator's own tmux): option C
of the three put to the operator, "Offer New Conversation (the row widget, the
leader follower and the palette row) only under Agent Harbor's own
multiplexer, and build no fleet integration". The live recorder offers the
`new` widget, its follower (`keys:new-conversation` after the leader) and its
command-palette row only when the session runs inside Agent Harbor's own tmux
server (its socket, `agent-harbor` or `AH_TMUX_SOCKET`). Elsewhere, in
another tmux server or under no multiplexer, the widget takes no space, the
follower does nothing and the palette does not list the command. Agent Harbor
opens no window in a multiplexer it did not start. _Why_: New conversation
opens its session in Agent Harbor's own multiplexer, which in a session the
operator's tooling started is invisible to the operator and outside that
tooling's rule that a window stays bound to one session. _Observed_: in an
`ai --ah-lite` session in the operator's tmux the row has no
`n New conversation`, `Ctrl+6 n` does nothing and the palette lists no New
conversation; under Agent Harbor's own tmux all three are there.

Design (☐ M16): the command starts from the session's latest snapshot moment
and does nothing without one, so the live recorder also withholds the three
while the session records no filesystem snapshots, as the changes segment
follows the snapshot mode (SVSB-AREQ1). The live recorder learns whether its
session runs inside Agent Harbor's own tmux from `$TMUX`
(`ah_mux::tmux::is_in_ah_tmux`). The attach viewer, which runs no New
conversation, does not list it in its palette. That New conversation launches a task
of a fixed agent rather than a conversation of the session's agent is an open
defect
([issue](../issues/2026-12-02-new-conversation-does-nothing-without-a-snapshot-moment-and-otherwise-launches-a-codex-task-in-agent-harbors-private-tmux.org)).

<a id="svsb-areq19"></a>

### SVSB-AREQ19: The halts indicator opens a popup of what was counted

Approved by the operator 2026-12-04.

Clicking the halts indicator opens the [halts popup](#halts-popup), a
status-row popup (SVSB-AREQ11) that lists the session's non-zero prevented-halt
leaves by their names with their counts
([Prevented-Halts-Metric.md PHM-AREQ2](Prevented-Halts-Metric.md#phm-areq2)).
The WebUI's halts chip opens the same content in its shared popup. The popup's
last line opens the Session Analytics session view, which the indicator opened
directly before. _Why_: the operator, 2026-12-04: "I find it a bit confusing as
I have no idea what was counted. Shall we introduce a popup similar to the
popups being displayed for the other TUI status bar items, showing
per-category counts? … the popup I described should work both for the TUI
session view and the WebUI." _Observed_: on 2026-12-04 the indicator showed
only `N halts prevented`, and a click opened the analytics view.

_Amended by the operator 2026-12-07:_ asked whether to give the TUI a
working analytics destination, since `Open analytics` reached no analytics
view in the live recorder, the post-record viewer or the `.ahr` replay viewer,
the operator answered "Yes, small milestone". In those hosts `Open analytics`
opens the session view of [Open analytics in the recorder and the
viewers](#open-analytics-in-the-recorder-and-the-viewers), which the host
draws itself. _Observed_ (2026-12-07, `agents` at `96ebc1aac0`): `Open
analytics` closed the popup and opened nothing in those hosts
(`issues/2026-12-06-open-analytics-in-the-halts-popup-reaches-no-analytics-view-in-the-recorder-and-viewers.org`).

<a id="svsb-areq20"></a>

### SVSB-AREQ20: The leader is a widget, and `then` is template text

The operator, 2026-12-09: "In the default status bar template, the leader key
should exist as an entry, but the 'then key' should be part of the template.
In the default template, we should say just 'then'. This will result in a
status bar reading '{leader} then {other shortcuts}'". It amends SVSB-AREQ14,
[Layout](#layout), the segment table's Leader caption row and the template
grammar of [Configuration](#configuration). ☐ Planned: milestone M17 of the
status-row plan.

- **The `{leader}` widget shows the leader key alone**: `Ctrl+6`, or
  `Ctrl+Shift+6` where the host delivers only that (LRK-AREQ2). It has one
  form. _Why_: the words around the key are the template's, so a user can
  reword them without a new widget.
- **A template may write text between its entries.** The three default
  templates begin `{leader:5} then {new:20} {help:40} …` ([Layout](#layout)),
  so the row reads `Ctrl+6 then n New conversation • ? All shortcuts …`.
  _Why_: the operator's decision above.
- **Text belongs to the entry before it.** It is drawn after that widget,
  one space from it, in the muted color, and is shown only while the widget
  is: when the widget is not shown at the moment, is meaningless in the view
  (`{leader}` in the post-record viewer), or gives up its space when the row
  is too narrow (the leader with the last leader command), its text goes
  with it. A click on it does what a click on the end of its widget does
  (on `then`, leader mode). _Why_: a phrase such as `Ctrl+6 then` only makes
  sense whole, and the drop rules stay those of widgets.
- **One space after text.** A widget followed by text is set off from the
  next widget by one space, not by `•` nor a docked widget's two spaces.
  _Why_: the text reads on into the next widget, as `then` does.
- **Text is written as words.** The text between two entries is trimmed,
  and each run of whitespace in it is one space; text that is only
  whitespace is none. _Why_: the template's spacing lays out the TOML, not
  the row.
- **Text has a compact form, `…`.** It is the row's first shortening step
  ([When the row is too narrow](#when-the-row-is-too-narrow)), so
  `Ctrl+6 then` becomes `Ctrl+6 …`, the leader caption's compact form as
  before. _Why_: the row keeps the room the compact caption gave it, and
  gives up no widget it kept before this decision.
- **`{{` and `}}` write a brace.** A `}` that is not doubled, and text
  before a template's first entry or right after a `{spacer}`, are
  configuration errors. _Why_: the usual escape of brace templates (Rust's
  and Python's format strings); text with no widget before it would have
  nothing to be shown and dropped with.

_Observed_: on 2026-12-09 the leader caption was one widget, `Ctrl+6 then
key` (compact `Ctrl+6 …`), and text outside braces in a template was an
error.

<a id="svsb-areq21"></a>

### SVSB-AREQ21: The TUI and LLM buttons are the row's centre section

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

`[status:approved]` The operator, on the Agent Activity TUI design round 3
(2026-12-08): "To save space we can put TUI and LLM buttons in the status
bar. Clicking TUI switches to the TUI and open an auto-expiring menu that can
switch between agent harbor and the natuve TUI. Any click outside of the menu
automatically dismisses it. These two buttons can be new central section of
the default status bar perhaps." Designed in
[TUI-Activity-Design-Directions.md §25](Design-System/TUI-Activity-Design-Directions.md#25-the-session-column-the-status-bar-and-the-tui-menu).
It amends SVSB-AREQ14's "no centre column".

- **The `views` widget.** Two buttons, `TUI` and `LLM`, the WebUI
  Instructions Card's view switch
  ([TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons))
  without GUI: in a terminal the Agent Harbor TUI is the GUI's counterpart.
  The shown view's button is drawn on the hover surface in bold (reverse
  video without colour); the other is secondary text. Every default
  template places it between two spacers, `{spacer} {views:99} {spacer}`,
  and it replaces the `switch` widget, whose command it carries.
- **Anchored at the row's middle.** The centre section is centred on the
  row, not in the room between the side groups, so it does not move when a
  contextual hint appears or a figure grows. The side groups give up widgets
  by priority (SVSB-AREQ15) before they come within three columns of it.
- **TUI.** A click (or `keys:toggle-agent-activity-ui`, `F4`, from the LLM
  view) shows the TUI the session last showed and opens the TUI menu above
  the button: `Agent Harbor` and `<agent> TUI` (the native view), the shown
  one marked current. Enter or a click on an item switches to it and closes
  the menu; `F4` toggles as before.
- **The TUI menu expires.** It closes by itself 3 s after it opened (fading
  out in the last 400 ms; at once with motion off) unless the pointer is over
  it; any click outside it, `Esc`, or any key that is not the menu's closes
  it at once, and that click or key is not passed on. It keeps the shared
  status-row popup's keys and dismissal (SVSB-AREQ11) but not its border:
  it is drawn on the button's own surface, right above it, so the two read
  as one shape (the operator asks for fewer high-contrast borders).
- **LLM.** A click (or `keys:show-llm-view`, default `l` after the leader)
  replaces the session's centre with the LLM traffic view
  ([LLM-Traffic-Visualizer.md § Terminal UI and command](LLM-Traffic-Visualizer.md#terminal-ui-and-command),
  the view `ah session traffic` opens), selecting the last exchange started
  at or before the TUI's current moment (LTV-AREQ7). The row stays; TUI (or
  `T` in that view) goes back. It opens no menu: there is one LLM view.
- **Not shown** in the native live recorder's native view while the agent
  owns the keyboard and no capture is attached (SVSB-AREQ4 for the switch),
  nor for a structured-only ACP session, whose `acp` label keeps its slot.
- _Observed (planned)_: at 120 and 200 columns the buttons' cells are the
  same with and without a contextual hint; a click on TUI opens the menu and
  3 s later it is gone; a click in the transcript while it is open closes it
  and does not select anything; LLM shows the traffic view with the last
  exchange at the current moment selected.

## Segments

| Segment             | Full label                                                  | Compact label                        | Shown when                                                                                                                                                                                        | Click / key                                                                                                                                                                | Meaning                                                                                                                               |
| ------------------- | ----------------------------------------------------------- | ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| Relay notice        | `⚠ <notice>`                                               | clipped at its end                   | the relay is degraded, or a moment jump lands past the scrollback                                                                                                                                 | none                                                                                                                                                                       | [ah-agent-record.md § Relay guarantees](ah-agent-record.md)                                                                           |
| Inbox               | `◉ N`                                                       | same                                 | an inbox source is attached (LRK-AREQ7); no production viewer attaches one yet, so today it is never shown ([SVSB-AREQ14](#svsb-areq14))                                                          | opens the inbox list in the [shared popup](#the-shared-status-row-popup), as the WebUI bell does (default); Prev is `keys:inbox-prev` (`Alt+[`), no leader, with no button | [Agent-Activity-TUI-PRD.md § Inbox](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line)                                  |
| Next in inbox       | `Alt+] Next in inbox`                                       | same                                 | an inbox source is attached (LRK-AREQ7); not yet in production, as Inbox                                                                                                                          | goes to the next waiting item; `keys:inbox-next`, no leader                                                                                                                | [Agent-Activity-TUI-PRD.md § Inbox](Agent-Activity-TUI-PRD.md#inbox-and-progress-in-the-status-line)                                  |
| New conversation    | `<key> New conversation`                                    | same                                 | the session runs inside Agent Harbor's own tmux server and records filesystem snapshots ([SVSB-AREQ18](#svsb-areq18)); elsewhere the widget, its follower and its palette row are withheld        | `keys:new-conversation` (default `n`; after the leader in the live recorder); does what its key does                                                                       | [SVSB-AREQ14](#svsb-areq14)                                                                                                           |
| All shortcuts       | `<key> All shortcuts`                                       | same                                 | always                                                                                                                                                                                            | opens the list of every shortcut; `keys:show-help`                                                                                                                         | [Agent-Activity-TUI-PRD.md § Footer Shortcuts](Agent-Activity-TUI-PRD.md#footer-shortcuts--help-modal)                                |
| GUI style (planned) | `[E] Executive` (padded to the longest name)                | `[E]`                                | planned, not built: the Agent Activity view only, never the native views, which keep its slot blank (ETS-AREQ17, ETS-AREQ18)                                                                      | planned: opens the GUI style picker in the [shared popup](#the-shared-status-row-popup); `keys:pick-gui-style` (default `v`); `keys:cycle-gui-style` (`Alt+V`) cycles      | [Executive-Turn-Summary.md → ETS-AREQ17](Executive-Turn-Summary.md#ets-areq17-a-gui-style-picker-in-the-agent-harbor-tuis-status-row) |
| Model               | `<model>`                                                   | same                                 | a usage source is attached; not in a native view whose agent shows it ([SVSB-AREQ16](#svsb-areq16))                                                                                               | opens the [cost popup](#cost-popup) at its per-model spend, with the model switch of Agent-Session-Supervision.md §7.5 where the agent supports it (default)               | [SVSB-AREQ14](#svsb-areq14)                                                                                                           |
| Cost                | `$12.34` / `≈$12.34` / `~$12.34`                            | same                                 | a usage source is attached; not in a native view whose agent shows it ([SVSB-AREQ16](#svsb-areq16))                                                                                               | opens the [cost popup](#cost-popup)                                                                                                                                        | [LLM-Request-Capture.md](LLM-Request-Capture.md#lrc-areq2)                                                                            |
| Spending rate       | `$4.20/h` / `≈$4.20/h` / `~$4.20/h`                         | same                                 | a usage source is attached; not in a native view whose agent shows it ([SVSB-AREQ16](#svsb-areq16))                                                                                               | opens the [cost popup](#cost-popup)                                                                                                                                        | [LLM-Request-Capture.md](LLM-Request-Capture.md#lrc-areq2)                                                                            |
| Runway              | `⟳ 1h40m` / `⟳ resets 2h`                                   | same                                 | the account has window observations, in a template that names it (no default template does, [SVSB-AREQ17](#svsb-areq17)); not in a native view whose agent shows it ([SVSB-AREQ16](#svsb-areq16)) | opens the [account popup](#account-popup), as the cost popup's account line does                                                                                           | [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md#al-areq13)                                                                  |
| Context             | `N% ctx`                                                    | same                                 | a usage source is attached; not in a native view whose agent shows it ([SVSB-AREQ16](#svsb-areq16))                                                                                               | opens the [context breakdown](#context-breakdown)                                                                                                                          | [LLM-Request-Capture.md](LLM-Request-Capture.md#lrc-areq3)                                                                            |
| Halts               | `N halts prevented`                                         | `N halts`                            | always                                                                                                                                                                                            | opens the [halts popup](#halts-popup) ([SVSB-AREQ19](#svsb-areq19))                                                                                                        | [Prevented-Halts-Metric.md](Prevented-Halts-Metric.md)                                                                                |
| Changes             | `N changes recorded · S MB`                                 | `N changes · S MB`, then `N changes` | snapshots enabled (SVSB-AREQ1)                                                                                                                                                                    | opens the recorded-changes modal; `keys:show-recorded-changes`                                                                                                             | [Session-Analytics.md](Session-Analytics.md)                                                                                          |
| Shared              | `shared · N`                                                | same                                 | not built: every default template names `{shared}`, but no view supplies the widget, so it renders nothing; planned: while a share of the session is active                                       | planned: opens the Share popup                                                                                                                                             | [Session-Sharing.md](Session-Sharing.md)                                                                                              |
| Tools               | `t Shell  g Changes  e Editor`                              | `t g e`; keyless: none (as built)    | while at least one workspace tool is configured (SVSB-AREQ13: configured in the live recorder and the post-record viewer; the replay viewer has none yet)                                         | a chip opens or focuses its tool, as its `keys:open-workspace-*` key does                                                                                                  | [TUI-PRD.md § Task Window](TUI-PRD.md#task-window-and-workspace-tools)                                                                |
| View buttons        | `TUI` `LLM` (the shown view's in bold on the hover surface) | same                                 | approved ([SVSB-AREQ21](#svsb-areq21)): every view with a native view or an LLM capture                                                                                                           | TUI shows the TUI and opens the TUI menu; LLM shows the LLM traffic view                                                                                                   | [SVSB-AREQ21](#svsb-areq21)                                                                                                           |
| Switch affordance   | `<key> Switch to <destination> TUI`                         | `<destination> TUI`                  | the session has a native view, except in the native live recorder (SVSB-AREQ4)                                                                                                                    | flips views                                                                                                                                                                | [ah-agent-record.md §6.0.2](ah-agent-record.md#602-runtime-ui-switch-native-tui--agent-activity)                                      |
| ACP label           | `<agent> (ACP)`                                             | same                                 | a structured-only ACP session                                                                                                                                                                     | none (passive)                                                                                                                                                             | [ah-agent-record.md §6.0.2](ah-agent-record.md#602-runtime-ui-switch-native-tui--agent-activity)                                      |
| Leader caption      | `<leader>` and its text, `Ctrl+6 then`                      | `<leader>` and `…`                   | native live recorder (LRK-AREQ5); `.ahr` replay viewer (LRK-AREQ9); while any leader command is shown                                                                                             | enters leader mode                                                                                                                                                         | [ah-agent-record.md §6.0.5](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)                         |
| Version             | `Agent Harbor <version>`                                    | `<version>`                          | leader mode is active (SVSB-AREQ12): the leader-mode row's right end                                                                                                                              | opens the [version popup](#version-popup); `keys:show-version-popup`                                                                                                       | [The version item](#the-version-item)                                                                                                 |

The rows list the global shortcuts, the indicators (model · spend · context
· halts prevented · changes recorded, the order of the WebUI's indicator
group, decided by the operator 2026-11-19, [SVSB-AREQ14](#svsb-areq14)), then
the contextual shortcuts; the default templates' order is in
[Layout](#layout). Neither the Halts nor the Changes label has a symbol before its
count.

Label details:

- **Shortcut widgets** (`inbox`, `next`, `new`, `help`, `tools`, `switch`,
  `leader`; SVSB-AREQ14). Each shows the keys that run its command, from the
  user's bindings (`keys:*`), never hard-coded. A command that needs the
  leader shows only its post-leader key (`n New conversation`,
  `? All shortcuts`, `t Shell`); a key that needs no leader is written whole
  (`Alt+] Next in inbox`, `F4 Switch to Claude TUI`). Clicking a label runs
  its command, whether or not its key needs the leader: a click never needs
  the leader. In a view with no leader (the native post-record viewer) the
  keys shown are the view's own.
- **Inbox.** The bell with the count of inbox items waiting for the operator.
  Prev (`keys:inbox-prev`, `Alt+[`) stays a key with no button.
- **Model.** The session's current model.
- **Switch affordance.** `<key>` is the key bound to
  `keys:toggle-agent-activity-ui` (user overrides honored), omitted when none
  is bound. In the native post-record viewer the destination is `AH`; in the
  Agent Activity view it is the recorded agent's concise name (`Codex`,
  `Claude`), or `Native` when the agent is unknown.
- **ACP label.** The agent name is the launch binary's file stem mapped to a
  recognized agent (`codex-acp` → Codex, `claude-code-acp` → Claude), verbatim
  otherwise. It occupies the switch affordance's slot.
- **Cost.** The real cost of a subscription request is its account's plan
  cost, an estimate ([Plan cost](Credentials-Management.md#mas-plan-cost),
  operator decision of 2026-11-23). The `≈` prefix marks a real figure that
  holds such an estimate. The `~` prefix marks a figure that is the
  API-equivalent although the real cost was chosen, because some request has
  no plan cost: its account has no priced plan (no prior row and no
  measurement, or no plan price), or its model class or mode has no estimate.
  `~` wins over `≈` when a figure has both. A plan with a prior series for the
  request's class and mode has a real cost from the session's first request.
- **Runway.** `⟳ <duration>` is the time until the binding window reaches the
  rotation point; `⟳ resets <duration>` when the window resets first. The
  viewer renders what the hub serves of the session's account
  ([Account-Limits-Dashboard.md § Runway](Account-Limits-Dashboard.md#al-areq13))
  and works out no rate or runway itself (approved by the operator on
  2026-11-20). The session's account is the one that
  served its latest request (the usage record's `account`), looked up in
  `GET /api/v1/account-limits`, which the viewer reads about every 30 seconds
  and when the account popup opens. A host runs a viewer per session, so the
  reads are paced (RA-M11): the first is drawn within the first 30 seconds,
  each later wait is 30 seconds ±20 %, drawn again every time, and while the
  hub fails (a `5xx` or `429`, or no answer) the waits grow up to 2 minutes
  and are never sooner than its `Retry-After`. Opening the popup reads at
  once. `<duration>` is the served `exhausts_at`
  of the account's `binding` window less the viewer's clock; with no binding
  window, or with a hub that serves no runway, `<duration>` is the time to the
  account's nearest reset ahead of its account-wide 5-hour and weekly windows;
  while one of them is limited it is the time to the last of their resets, in
  `color:error`. The segment is not shown while the account has none of these
  windows or none with a reset ahead, before a request names the account, with
  no hub to read it from (a local capture, the replay viewer), and until the
  hub's first answer; a hub that stops answering leaves the last answer in
  place. The durations are the account limits page's (`1h40m`, `2h`, `<1m`).
- **Leader caption.** `<leader>` is the key the operator types: `Ctrl+6`, or
  `Ctrl+Shift+6` in hosts that deliver only the shifted form (LRK-AREQ2).
  The `{leader}` widget shows it alone; the default template's text after
  it, `then`, says that the post-leader key shown before a label is typed
  after the leader (SVSB-AREQ20). It is the row's leftmost item (SVSB-AREQ14), shown
  while any leader command is shown, and it drops after all of them. Clicking
  it enters leader mode.
- **Version.** It is an item of the leader-mode row, not of the ordinary row,
  and not a template widget; `<version>` is defined in
  [The version item](#the-version-item).
- **Tool-execution followers.** The followers listing of
  [ah-agent-record.md § Tool execution followers](ah-agent-record.md) has no
  segment yet; its place is an [open question](#open-questions).

## Layout

The row is laid out from its view's template (SVSB-AREQ8). The default
templates have one `{spacer}` (SVSB-AREQ14): the widgets before it form the
left group (the leader caption, then the shortcuts), left-aligned after the
left gutter, and those after it form the right group (the indicators),
right-aligned before the right gutter. A template with two `{spacer}`s has
three groups: the widgets before the first are left-aligned, those between the
two are centred in the free room between the other two groups, and those
after the second are right-aligned. A template with no `{spacer}` has only
the left group. Adjacent widgets in a group are separated by `•` (docked
widgets: `switch`, `acp`, `leader`, by two spaces; a widget followed by
template text, by one space, SVSB-AREQ20). Template text is drawn after the
widget before it, one space from it, and only while that widget is shown. Each spacer is at least two
columns wide, so the groups never read as one. A widget that is not shown at
the moment (the segment table's "Shown when", and SVSB-AREQ16) takes no space
and no separator. The relay notice is not a template widget: it always takes
the left edge.

The default templates are the authoritative defaults of the three views. They
are the templates `default_template_text()` returns in
`crates/ah-tui/src/view/status_bar.rs`, laid out as the operator decided on
2026-12-02: the leader caption, the global leader commands, the inbox
widgets and the contextual shortcuts on the left; the model, the spend (the
cost and its rate), the context, the halts prevented, the changes recorded and
the shared badge on the right. Each entry carries its default priority
(SVSB-AREQ15, [When the row is too narrow](#when-the-row-is-too-narrow)). No
default template names `{runway}` (SVSB-AREQ17).

| View                      | Default template                                                                                                                                                                        |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Native live recorder      | `{leader:5} then {new:20} {help:40} {inbox:95} {next:90} {tools:10} {switch:35} {spacer} {model:75} {cost:80} {cost-rate:50} {context:85} {halts:70} {changes:65} {shared:60}`          |
| Native post-record viewer | `{leader:5} then {help:40} {tools:10} {switch:35} {spacer} {model:75} {cost:80} {cost-rate:50} {context:85} {halts:70} {changes:65} {shared:60}`                                        |
| Agent Activity view       | `{leader:5} then {new:20} {help:40} {inbox:95} {next:90} {tools:10} {switch:35} {acp:30} {spacer} {model:75} {cost:80} {cost-rate:50} {context:85} {halts:70} {changes:65} {shared:60}` |

`{tools}` and `{shared}` are in every template; `{shared}` renders nothing
yet, and `{tools}` nothing while no workspace tool is configured
([Segments](#segments)).

☐ Planned, not built: the GUI style picker (operator decision 2026-11-23,
[Executive-Turn-Summary.md → ETS-AREQ17, ETS-AREQ18](Executive-Turn-Summary.md#ets-areq17-a-gui-style-picker-in-the-agent-harbor-tuis-status-row)).
No `gui-style` widget exists in the code yet, and the templates above do not
name it. The operator, 2026-11-23: "Just to clarify the UI style button is
present only when the agent harbor TUI is used, not when the native
third-party TUI is used, so actually, it should probably not be the leftmost
item. I don't want to have the status bar items be reshuffled too much when
changing modes". When it is built:

- every default template gains `{gui-style:40}` right after `{help:40}`
  (`{leader:5} then {new:20} {help:40} {gui-style:40} …`);
- the widget is drawn only in the Agent Activity view (the Agent Harbor
  TUI), never in the native views, which show the third-party agent's own
  TUI;
- the native views simply leave it out; switching views may move other
  items. Within a view, using a control moves nothing else: the widget is
  padded to its widest style name, as every widget whose text changes with
  use is (ETS-AREQ18, clarified by the operator 2026-12-03);
- its default priority is 40, as All shortcuts' (ETS-AREQ17).

The `.ahr` replay viewer is laid out from the native post-record viewer's
template (`template-post-record`): it shows the leader caption, which the
post-record viewer does not supply, and not the switch affordance, which the
post-record viewer shows.

Native live recorder of a Claude Code session (gutter 2), with an inbox source
and the `terminal` and `editor` tools configured (neither is live yet:
[SVSB-AREQ14](#svsb-areq14), [SVSB-AREQ13](#svsb-areq13)), 200 columns:

```text
  Ctrl+6 then n New conversation • ? All shortcuts • ◉ 3 • Alt+] Next in inbox • t Shell  e Editor                                             opus-4 • $3.12 • $4.20/h • 34% ctx • 0 halts prevented
```

The same row at 120 columns: the leader's text `then`, the halts label and
the tools widget take their compact forms, then the tools widget (priority 10) and New
conversation (20) drop ([When the row is too narrow](#when-the-row-is-too-narrow)):

```text
  Ctrl+6 … ? All shortcuts • ◉ 3 • Alt+] Next in inbox                   opus-4 • $3.12 • $4.20/h • 34% ctx • 0 halts
```

At 80 columns All shortcuts (40) drops too, and with it the caption, the last
leader command gone:

```text
  ◉ 3 • Alt+] Next in inbox      opus-4 • $3.12 • $4.20/h • 34% ctx • 0 halts
```

Native post-record viewer with snapshots, 160 columns:

```text
 ? All shortcuts  F4 Switch to AH TUI                                      opus-4 • $3.12 • $0.00/h • 45% ctx • 3 halts prevented • 5 changes recorded · 412 MB
```

Agent Activity view of the live recorder, with an inbox source (not yet live,
[SVSB-AREQ14](#svsb-areq14)), 160 columns:

```text
 Ctrl+6 then n New conversation • ? All shortcuts • ◉ 3 • Alt+] Next in inbox  F4 Switch to Claude TUI  opus-4 • $3.12 • $4.20/h • 45% ctx • 3 halts prevented
```

### Gutters

The native views' row keeps a gutter of blank columns at each end, measured
from the third-party agent's own screen (SVSB-AREQ5). The Agent Activity view
and structured sessions use 1 at both ends.

The measurement looks at the agent's screen only, the grid its output is drawn
in, never at Agent Harbor's own rows:

- **Blank cell.** A cell is blank when it shows no glyph (it is empty or holds
  a space) and paints no background of its own (the default background, not
  inverse video). A space on a colored background is a visible bar and is not
  blank.
- **Rule row.** A row whose non-blank cells all hold rule characters is a
  separator, not text: the Box Drawing block (U+2500–U+257F, such as the `─`
  rules Claude Code and agy draw around their prompts, `━ ═ ╭ ╯ │`), the Block
  Elements block (U+2580–U+259F, such as opencode's `▀▀▀` edge under its
  composer) and the ASCII `-`, `_` and `=` (Codex's non-interactive
  `--------` rows).
- **Measured row.** The bottom-most row of the screen that has a non-blank
  cell and is not a rule row.
- **Wide characters.** A two-column character covers its cell and the next;
  the row's last non-blank column is the second of them.
- **Left and right.** The left gutter is the number of blank cells before the
  measured row's first non-blank cell. The right gutter is the number of blank
  cells after its last non-blank cell **only when the row reaches the right
  side**: when that number is at most the left gutter (right-aligned text, or
  a full-width frame). Otherwise the right gutter mirrors the left: a
  left-aligned short row says nothing about the right margin.
- **Bound.** A gutter is 0 to 4 columns. A row whose first non-blank cell is
  more than 4 cells in does not reach the left side either, and its left
  gutter mirrors the right one: a right-aligned row (agy's model name alone
  at the bottom while a draft is typed, grok's `Logged in with API key`) says
  nothing about the left margin. A row that reaches neither side (centered
  text) measures nothing.
- **When.** The screen is measured on each full redraw, at the frame boundary
  that starts it (cursor home `CSI H`, `CSI 1;1H`, or the start of a
  synchronized update `CSI ? 2026 h`, where the screen holds the finished
  previous frame), and on each resize of the agent's terminal. A screen that
  measures nothing is not a measurement.
- **No flicker.** The applied gutter changes only when the same new value has
  been measured twice in a row.
- **Fallback.** Until a value has been measured twice in a row, the row uses
  the gutter table's inset at both ends:

| Agent       | Inset |
| ----------- | ----- |
| Claude Code | 2     |
| any other   | 1     |

What the agents measure (their captured screens, 120 columns): Claude Code
2 at both ends (`⏵⏵ … (shift+tab to cycle)`), agy 0 at both ends
(`? for shortcuts` in the first column; in agy 1.3.5 followed by the model,
right-aligned to the edge), Codex 2 at both ends when idle
(`← for agents · ? for shortcuts`) and 2 at the left and 1 at the right after
a turn, when the footer ends in a right-aligned `⚠ 1 warning  f2 to view`.

`tui.status-bar.gutter` ([Configuration](#configuration)) sets the native
views' gutter instead of measuring it; the Agent Activity view keeps 1.

### When the row is too narrow

Serves: SVSB-AREQ14, SVSB-AREQ15.

The row never cuts a label mid-word. When everything does not fit, it first
shortens labels, in this order:

1. the text a template writes between entries shortens to `…`, so the
   leader caption reads `<leader> …` (SVSB-AREQ20);
2. the switch affordance shortens to `<destination> TUI`;
3. the halts and changes labels take their compact forms (`N halts`,
   `N changes · S MB`);
4. the changes segment drops its disk size (`N changes`);
5. the tools widget takes its compact form (keys only);
6. contributed widgets take their shorter forms.

When the shortest forms still do not fit, it gives up whole widgets by
priority (SVSB-AREQ15):

7. the widget with the lowest priority gives up its space first, then the
   next lowest, and so on; of two widgets with the same priority, the
   rightmost goes first.

A widget's priority is the one its template entry writes (`{cost:80}`), else
its default:

| Widget                    | Default priority |
| ------------------------- | ---------------- |
| `leader`                  | 5                |
| `tools`                   | 10               |
| `new`                     | 20               |
| `acp`                     | 30               |
| `switch`                  | 35               |
| `help`                    | 40               |
| `<plugin-id>.<widget-id>` | 45               |
| `cost-rate`               | 50               |
| `runway`                  | 55               |
| `shared`                  | 60               |
| `changes`                 | 65               |
| `halts`                   | 70               |
| `model`                   | 75               |
| `cost`                    | 80               |
| `context`                 | 85               |
| `next`                    | 90               |
| `inbox`                   | 95               |

The defaults give up the contextual shortcuts, then the global ones, then the
contributed indicators, the rightmost first, then the spending rate, the
runway, the shared badge, the changes segment, the halts segment, the model,
the cost and `N% ctx`, and the inbox widgets last of all.

The leader caption is not dropped by its priority while a leader command is
shown: it drops with the last of them, whatever its priority.

The relay notice has priority over every other segment: on a row too narrow
for both it keeps the whole row, clipped at its end. The leader-mode row
narrows by its own rule ([The version item](#the-version-item)).

## Leader mode

While leader mode is active (LRK-AREQ3) the native live recorder's row is the
**leader-mode row**: it lists the most prominent followers instead of its
segments, from the left gutter, in this order, each with its resolved key:
`h All commands`, `Tab Switch to AH TUI`, `c Context`, `$ Cost`, `a Account`
(while the account popup is offered), `<close> Close session`,
`<view-switcher> Views`, `t Shell`, `g Changes` and `e Editor` (each while its
workspace tool is configured), `PgUp/PgDn Scroll`, `Esc Cancel`, separated by three
blank columns. At its right end is the [version item](#the-version-item)
(SVSB-AREQ12). A command is named by its mnemonic follower where it has one
(ah-agent-record.md §6.0.5 LRK-AREQ2), by its own key otherwise. Leaving
leader mode restores the ordinary row. The leader-mode row is not a template
(SVSB-AREQ8): no configuration omits or moves its items. In the live
recorder's Agent Activity view leader mode changes no row (LRK-AREQ3), and the
followers, `v` among them, act there all the same.

Native live recorder of a Claude Code session in leader mode, 120 columns:

```text
  h All commands   Tab Switch to AH TUI   c Context   $ Cost   F10 Close session   F6 Views        Agent Harbor 0.6.17
```

The `.ahr` replay viewer has a leader-mode row of its own
([ah-agent-record.md §6.0.5 LRK-AREQ9](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder)).
It lists only the followers that apply in a replay, from the left gutter, in
this order, each with its resolved key: `c Context`, `$ Cost`, `Esc Cancel`,
separated by three blank columns, and the [version item](#the-version-item)
at its right end, by the same rules as the live recorder's row. Like that
row it lists no `v` follower of its own: the version item is that entry,
and it is not a template. Leaving leader mode restores the ordinary row.
Defaults set by the manager, 2026-11-17, open to the operator's override.

`.ahr` replay viewer in leader mode, 120 columns, gutter 2:

```text
  c Context   $ Cost   Esc Cancel                                                                  Agent Harbor 0.6.17
```

### The version item

Serves: SVSB-AREQ12.

- **Text.** `Agent Harbor <version>`, or `<version>` alone when the row is too
  narrow for it. `<version>` is the local Agent Harbor version, the first
  value of the [version popup](#version-popup), without its build metadata
  (the `+` and what follows it, [SemVer §10](https://semver.org/#spec-item-10)):
  `0.6.17` for a release build, `0.6.17-dev` for a development build whose
  version is `0.6.17-dev+a1b2c3d.status-bar`. The popup shows the whole
  version. A viewer no `ah` binary handed its version reads `unknown`
  there (`Agent Harbor unknown`), as the popup's first row does.
  `Agent Harbor` is `color:muted`, the version `color:text`.
- **Place.** Its last column is the last one before the row's right gutter
  (SVSB-AREQ5, § Gutters), the column the ordinary row's rightmost widget ends
  in. At least three blank columns separate it from the last follower drawn.
- **When the row is too narrow.** The version item is laid out first and the
  followers in the room it leaves, so every follower gives way before it:
  1. it takes `Agent Harbor <version>` when that fits between the two
     gutters, else `<version>` when that fits, else it is not drawn;
  2. the followers fill the columns from the left gutter to three columns
     before it (the whole row when it is not drawn), cut from the right at
     whole items.

  The version itself is never cut: the item drops its `Agent Harbor` prefix,
  then drops whole. At 80 columns with a gutter of 2 the row reads
  `h All commands   Tab Switch to AH TUI   c Context` and, at the right end,
  `Agent Harbor 0.6.17`; the short form is used only on a row narrower than
  the full form with its gutters (23 columns for `0.6.17`).

- **Click and keys.** The item registers a hit zone for exactly its cells. A
  click on it ends leader mode and opens the version popup, as the leader
  followed by `v` (`keys:show-version-popup`, ah-agent-record.md §6.0.5
  LRK-AREQ2) does; the follower acts in either view of the live recorder and
  in the `.ahr` replay viewer (LRK-AREQ9), whose leader-mode row draws the
  item by the same rules. The command palette
  lists the popup as "Show the Agent Harbor versions" (`Ctrl+6 v`). The
  leader-mode row lists no `v` follower of its own: the version item is that
  entry. The followers in the row register no click target.

## Overlays that replace the row

- **Exit confirmation** (native post-record viewer): keeps its prompt whole
  and degrades the left group before it in the order above; only a row
  narrower than the prompt clips it.
- **Incremental search**: the search input replaces the row; its key hints are
  right-aligned
  ([Agent-Activity-TUI-PRD.md § Search and Filtering](Agent-Activity-TUI-PRD.md#search-and-filtering)).
- **Fork tooltip** (Agent Activity view).
- The relay notice is not an overlay: it takes the left edge of the ordinary
  row (above).

## Colors

- Labels `color:muted`, values `color:text`.
- Halts: the count in `color:success` when nonzero, `color:muted` at zero.
- Context: `color:text` below 80%, `color:warning` from 80%, `color:error`
  from 95%.
- Cost: `color:text`; the `≈` and `~` prefixes in `color:muted`.
- Runway: `color:text`; `color:warning` under 30 minutes; `color:error` while
  the account is limited.
- Switch affordance `color:accent`; ACP label `color:muted`; leader caption
  `color:muted` with the key in `color:accent`.
- Leader-mode row: each follower's key `color:accent`, its label `color:text`;
  the version item's `Agent Harbor` `color:muted`, its version `color:text`.
- Relay notice `color:warning`.
- Background: the app surface.

## Click targets and mouse

Every segment with a click target in the [segment table](#segments) registers a
hit zone for exactly the cells it is drawn in. A click on a shortcut widget's
label runs its command without the leader, whether or not its key needs the
leader; a click on the leader caption enters leader mode (SVSB-AREQ14). In the native live recorder the
row's events are the recorder's even while the agent tracks the mouse
([ah-agent-record.md §6.0.5 LRK-AREQ8](ah-agent-record.md#605-leader-key-command-palette-and-mouse-in-the-live-recorder));
each popup is also reachable as a leader follower and from the command palette.
The followers are the mnemonic ones of LRK-AREQ2:

| Follower | Opens                                       | Its segment                            |
| -------- | ------------------------------------------- | -------------------------------------- |
| `c`      | the [context breakdown](#context-breakdown) | `N% ctx`                               |
| `$`      | the [cost popup](#cost-popup)               | cost, spending rate                    |
| `a`      | the [account popup](#account-popup)         | runway; the cost popup's `Account` row |
| `v`      | the [version popup](#version-popup)         | the version item, in leader mode       |

They act in either view of the live recorder. In the `.ahr` replay viewer
`c`, `$` and `v` act too (ah-agent-record.md §6.0.5 LRK-AREQ9), and its leader
caption is a click target that enters leader mode; its popups also open from
its segments, as they do without the leader. The version item is drawn only
in a leader-mode row; a click on it ends leader mode as it opens the popup.
The followers in a leader-mode row register no click target. The native
post-record viewer has no leader; its popups open from the segments. `F2` is
the Agent Activity view's context sidebar key and opens no popup.

## Popups

Every popup the status row and its leader-mode row open is the
[shared status-row popup](#the-shared-status-row-popup) (SVSB-AREQ11): the
cost popup, the context breakdown, the account popup, the version popup, the
halts popup and a contributed widget's panel popup ([Contributed widgets](#contributed-widgets)).
The sections after the first give each popup's content only. The WebUI opens
the cost popup and the context breakdown from the spend and context indicators
of the task page's Instructions Card, and its spend popup also holds the choice
of agents
([WebUI-Task-Details-Page.md → TDP-AREQ24](WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons),
operator 2026-11-18/19). The Share popup
the shared badge opens ([Session-Sharing.md](Session-Sharing.md)), the
recorded-changes modal and the command palette (LRK-AREQ4) are dialogs centred
on the screen, not status-row popups, and the account picker the account
popup opens is the picker dialog of
[TUI-PRD.md](TUI-PRD.md) (TPK-AREQ1 to TPK-AREQ5).

### The shared status-row popup

Serves: SVSB-AREQ11.

One implementation in `ah-tui` draws and drives every status-row popup, in
every view that opens one: the live recorder's two views, the native
post-record viewer and the `.ahr` replay viewer. The attach viewer, which
draws no ratatui frame, writes the same popup's cells to its terminal
([The version popup in the attach viewer](#the-version-popup-in-the-attach-viewer)). A popup supplies its
**content**: its title, its width in columns (border included), its rows
(lines of styled text, and a one-row widget drawn over a row, such as the cost
popup's sparkline), the keys it acts on besides the shared ones, and the click
targets inside its rows. Everything else below is the shared popup's, the same
for every popup.

- **Frame.** An `ah-mux-ah` overlay drawn in the viewer's overlay pass
  ([ah-agent-record.md § Layered rendering](ah-agent-record.md)), above the
  row and the agent's screen and below the command palette. A one-cell border
  on all four sides in `color:accent`; the title in the top border, after its
  first cell, with one space on each side (`Session cost`), in the border's
  color. The background is the app surface and fills the popup, so nothing
  under it shows through. Inside the border the content has one blank column
  on its left and one on its right and no blank row above or below it, so it
  is the popup's width less 4 columns wide.
- **Size.** The popup is the content's width, at most the screen's, and the
  content's rows plus 2 tall, at most the rows from the top of the screen to
  the anchor's row. Content taller than that scrolls.
- **Placement.** The popup's bottom border is on the row above its anchor's
  row, so it expands upward and never covers the status row. Its left edge is
  at the anchor's left edge, moved left as far as needed to keep its right
  edge on the screen, and never left of the screen's first column.
- **The anchor.** The cells of the item the popup belongs to, as the current
  frame draws them: the segment that was clicked, and for a popup opened from
  the keyboard (its leader follower or the command palette) its segment's
  cells when the row shows it. When the frame does not show the item (the
  narrow-row rules dropped it, the template omits it, or it is the version
  item and leader mode has ended) the anchor is the status row's right end,
  and the popup's right edge is the screen's right edge. The anchor is found
  again in every frame, so the popup follows its item when the row is laid out
  again.
- **Focus.** While a popup is open it takes every key, the leader included,
  and no key reaches the agent; a paste is dropped; the hardware cursor is
  hidden
  ([ah-agent-record.md §6.0.6](ah-agent-record.md)). At most one status-row
  popup is open: while one is, a click outside only closes it and every key is
  the popup's, so nothing can open a second.
- **Keys.** `Esc` closes the popup. `Up` and `Down` scroll its content by one
  row, `PgUp` and `PgDn` by the rows it shows less one, `Home` and `End` to
  the first and the last rows. These keys are the shared popup's in every
  popup. A popup's own keys are others (`r` in the context breakdown, `Space`
  and `Enter` in the cost popup), and a key neither uses does nothing.
- **Scrolling.** Content with more rows than the popup shows is drawn from
  the row the popup is scrolled to, the first row when it opens. While rows
  are hidden above, the top border's last cell before its right corner is `↑`;
  while rows are hidden below, the bottom border's is `↓`. When the content
  changes (an endpoint answers, a figure moves) or the screen is resized, the
  popup keeps its scroll position, moved up only as far as needed for the last
  row to be at the bottom of the popup or above it. A click target inside the
  content is where its row is drawn; a target scrolled out of view takes no
  click, and its key, if it has one, still works.
- **Clicks.** A left click inside the popup goes to the content's click target
  under it, if any, and does nothing else. A left click outside closes the
  popup and does nothing else: a click on another segment closes this popup
  without opening that segment's. Other mouse events while a popup is open
  (the wheel, motion, other buttons) do nothing, and none reaches the agent.
- **Resize.** A resize redraws the open popup with its size, its anchor and
  its scroll position worked out again for the new screen; it stays open.
- **Too small.** When the room is too small for the border and one row of
  content, the popup draws what fits of its border and no content, and stays
  open with its keys.

### Cost popup

Serves: SVSB-AREQ6.

Title `Session cost`, 56 columns wide.

- The two figures, the shown one first: **real cost** and **API-equivalent
  cost**, each with its basis. The real figure's basis states each
  subscription plan's estimate behind it (operator decision of 2026-11-23,
  [Plan cost](Credentials-Management.md#mas-plan-cost)): the estimate's state,
  `assumed` (the prior alone), `blended` or `measured`, its interval, `assumed
tier` when the plan-tier mapping is not confirmed and `unrescaled` when the
  prior is not rescaled to the account's cache mix; and the real figure's
  interval.
- A breakdown by model, by role (main conversation, subagents, compaction,
  auxiliary calls), by token kind (uncached input, cache reads, 5-minute and
  1-hour cache writes, output) and by account.
- The lineage total when the conversation was resumed from an earlier
  session, and whether any figure is partial or estimated
  ([LLM-Request-Capture.md](LLM-Request-Capture.md#lrc-areq1)).
- The agent's own total (Claude Code's `total_cost_usd`) as a cross-check,
  when known.
- The spending rate in both figures, with the session's rate over its life
  as a sparkline of 1-minute buckets (SVSB-AREQ10).
- **Show real cost** `[x]`: checked, the row's cost and spending rate show
  the real figures; unchecked, the API-equivalent ones. It writes
  `tui.status-bar.cost = "real" | "api-equivalent"` (default `"real"`,
  [Configuration](#configuration)), and is also a command-palette entry.
- **The account in use, its limits and their resets** (SVSB-AREQ17, operator
  2026-12-02): two rows right below the checkbox, so they are in view when
  the popup opens. Implemented in milestone M16 of the status-row plan
  (2026-12-04), in the TUI and the WebUI.
  - `Account` and, right-aligned, the account that served the session's
    latest request (the usage record's `account`, as the runway reads it,
    § Label details), followed by its plan when the hub lists one
    (`alice@team · Max 20x`).
  - `Limits` and, right-aligned, the account's 5-hour and weekly windows as
    the hub serves them in `GET /api/v1/account-limits`, each as
    `<window> <used>%, resets <duration>` (`5h 42%, resets 1h40m · week 18%,
resets 3d 4h`), the durations in the account limits page's form; a
    window that is limited reads `<window> limited, resets <duration>` in
    `color:error`. The daily and monthly windows are left to the account
    popup. A value too wide for the popup's row puts each window on its own
    row, right-aligned, the later ones without a label. While the hub's first
    answer is awaited the value is `checking…`;
    when the hub has not answered and holds no earlier answer it is
    `unknown`; a later failure keeps the last answer, as the runway does.
  - Before a request names the account there are no account rows. With no
    hub to read the limits from (a local capture, the `.ahr` replay viewer)
    the `Account` row is shown alone.
  - The viewer reads the limits while a hub serves the session's account,
    whether or not the row shows the runway, at the pace § Label details
    gives for the runway, and once more when the cost popup opens.
  - Where the [account popup](#account-popup) is offered, the `Account` row is
    a click target: a click closes the cost popup and opens the account
    popup, anchored where the cost popup was (the shared popup keeps one popup
    open, SVSB-AREQ11). `a` after the leader opens it as before.
  - The WebUI's spending popup shows the same two rows in the same place,
    from the account limits its runway already reads (WPAR-AREQ3), and a
    click on its `Account` row opens its account popup.

**As implemented (M5, 2026-11-10).**

- The checkbox is the popup's first row (`[x] Show real cost`), so it is in
  view when the popup opens, however short the screen; `Space` or `Enter`
  toggles it wherever the popup is scrolled to, and so does a click on it. Below it come the two figures, the shown one first, each with
  its basis (the real figure: how many requests were served on an API key,
  whose real cost is the API-equivalent, how many on a plan with a plan-cost
  estimate, which make it `≈`, and how many on a plan without one or by an
  unknown account, which make it `~`; the
  API-equivalent figure: the price table's version), the lineage total and
  the agent's own total when known, the spending rate in both figures over
  the configured window, the sparkline, then the breakdowns by model, role,
  token kind (API-equivalent) and account in the shown figure, and notes for
  unpriced, partial or estimated figures.
- **The WebUI's cost popup (2026-11-25, [WUI-AREQ1](WebUI-PRD.md#wui-areq1)).**
  The real figure is the subscription-equivalent one: its name's tooltip says
  so, and its basis adds `subscription: share of the plan price (N requests)`
  for the requests served on a plan with a plan-cost estimate. The
  API-equivalent figure's name and rate row carry the tooltip "API-rate
  equivalent: what the same tokens would cost at the provider's API list
  prices. Not what a subscription pays." Below the figures a **Saved vs API
  rates** row gives the API-equivalent figure minus the real one (`~` when
  the real one is), **Cost more than API rates** when that is negative, and
  no row when the two are equal. With **Show real cost** unchecked, every
  breakdown heading reads `(API-equivalent)`, so no API-rate figure is
  unlabelled.
- The choice is written to the user configuration file through the
  configuration writer, keeping the file's other keys and comments; a viewer
  whose settings did not come from configuration keeps it for its life.
- The leader followed by `$` (`keys:show-cost-breakdown`) opens the popup in
  either view of the live recorder. The command palette offers "Show the
  session cost" (opens the popup, `Ctrl+6 $`) and "Show real cost" (toggles
  the checkbox, no key).
- The lineage total is shown in every view when the conversation continues
  earlier sessions this machine recorded (LLM-Request-Capture.md LRC-AREQ2,
  as implemented), with a note when some earlier session's cost could not be
  read (a resumed recording viewed away from its daemon reads partial); Claude Code's own total, from its status line, is shown below it as
  the cross-check, with a note that it is one.

**As implemented (M6b, 2026-11-24).**

- The viewer prices each subscription request with its account's estimate
  from the hub's plan-worth listing
  (`GET /api/v1/account-limits/plan-worth`), which it asks for with the
  account limits it already polls, at most every five minutes; the account
  model holds it (`AccountModel::plan_estimates`) and the cost ledger is
  priced again when a new listing differs
  (`SessionCost::from_ledger_with_plans`). A viewer with no hub source (a
  local-proxy session, the `.ahr` replay viewer) has no estimates, so its
  subscription requests keep `~`.
- Below the real figure's request counts, each plan series has two lines:
  `<account> <class>[ <mode>]: <state>[, unrescaled][, assumed tier]` and
  `K $<K>/week, 90% $<low>-$<high>`; then `90% interval: $<low>-$<high>`, the
  real figure at the two ends of each estimate's interval of `K`, and the note
  `≈: plan cost estimated from K`.

### Context breakdown

Serves: SVSB-AREQ3.

Title `Context`, 48 columns wide.

Approved by the operator on 2026-11-11. Shows, for the last main-conversation
request, what
[LLM-Request-Capture.md § The context breakdown](LLM-Request-Capture.md#lrc-areq4)
provides. The breakdown is **asked for, not pushed**: it is not carried on the
event stream and the viewer never requests it per record. Two kinds of rows
therefore appear:

- **From the usage records the viewer already holds, at once:** occupancy
  against the window (the record's `contextWindowTokens` when it has one), the
  cached, written and uncached shares and the output, and the session's
  compactions with occupancy before and after (the viewer derives them from
  the records whose role is `compaction`).
- **From the breakdown endpoint, when the operator opens the popup (a click on
  `N% ctx`, the leader followed by `c`) or the Agent Activity view's `F2`
  sidebar:** the files still in the context with their line ranges and tokens
  (the primary list: `src/foo.rs 1-200, 410-460  3.1K`), the parts (system
  prompt, tool definitions per set, memory files, conversation messages), the
  largest tool results and attachments (named by tool and turn, never by
  content), the cache lifetime, the time left before it expires and the cost if
  cold. The cost if cold also prices an account switch (see the [account popup](#account-popup)).

The viewer asks `GET /api/v1/sessions/{id}/context-breakdown`
([REST API § Context Breakdown](REST-Service/API.md#context-breakdown)) for the
request whose figure it shows, naming it by `requestId`. The answer may take
seconds (the holder counts tokens), so:

- the endpoint's rows show a **loading state** (`counting…`) while the
  usage rows are already drawn;
- an answer is kept per `(session, requestId)`, so reopening the popup for the
  same request asks nothing; a main request that completes while the popup is
  open marks the endpoint's rows `stale` (one request old, two, …) and offers
  `r` to ask again. It does not ask by itself;
- the time left before the cache expires is a duration at the moment of the
  answer: the viewer counts it down against its own clock, corrected by the
  answer's age, and shows `expired` at zero;
- a count marked `estimated` is shown with a `~` and a footnote. A Claude
  model's per-part and per-file counts are always estimates (Anthropic
  publishes no tokenizer for current models, so each is the share of the
  provider's exact prompt total that an offline tokenizer gives it); the parts
  still sum to the provider's prompt tokens;
- an error is shown in place of the endpoint's rows, in words, and never blocks
  the usage rows: `the session has ended, so its request is no longer held` (a
  recording or the replay viewer shows this at once and asks nothing for a
  recording), `the request is no longer held` (evicted), `a newer request
finished; press r` (the `409`), `the proxy did not answer`, `too many
requests, try again in Ns`, and for a missing session or a user who may not
  see it, the same `not available`.

A partial or estimated ledger (LLM-Request-Capture.md LRC-AREQ1) says so at the
bottom. The Agent Activity view's `F2` context sidebar puts the same rows above
its list of context files; the files list of the breakdown replaces the
sidebar's guessed grouping where an answer exists and the grouping
(`agents_md`, `referenced_guide`, `requested`) stays as the fallback while it
loads or when it is unavailable.

### Account popup

Serves: SVSB-AREQ7.

Title `Account`.

The runway segment's click (in a template that names it), a click on the cost
popup's `Account` row (SVSB-AREQ17), the leader followed by `a`
(`keys:show-account-popup`) and the command palette open it (approved by the
operator on 2026-11-20 and 2026-12-02). The popup is
**offered** while a hub serves the session's account (a remote-proxy launch):
only then does the leader-mode row list `a Account`, the palette list "Show
the session's account", and the follower act. It is not offered in the `.ahr`
replay viewer, whose leader-mode row lists `c Context`, `$ Cost` and
`Esc Cancel` only, nor with a local capture. Opening it asks the hub again for
the account's limits and for the alternates.

- The active account, its plan, and each window with utilization, reset time,
  burn rate and runway
  ([Account-Limits-Dashboard.md § Runway](Account-Limits-Dashboard.md#al-areq13)).
  The windows are the account-wide ones the hub serves, the 5-hour window, the
  weekly window, then a daily or monthly one; each reads `Used`, `Resets in`
  and, for the 5-hour and weekly windows, the fleet's `Burn rate` and `Runway`
  as served (`unknown` where the hub states no figure).
- The alternates the proxy would pick next, with their headroom.
  (Approved by the operator on 2026-11-20.) The accounts
  `GET /api/v1/account-picker?sessionId=…` serves as selectable (not the
  session's own, not limited, not denied by policy, not unavailable), in the
  order it serves them, each with its plan, the remaining share of its
  binding window and that window's reset. A session launched with a named
  account (`pinned`) lists none and says so.
- A **Switch Account** button
  ([Remote-LLM-Proxy-Account-Selection.md § Operator-initiated switch](Remote-LLM-Proxy-Account-Selection.md#operator-initiated-switch)).
  It opens the [account picker](Credentials-Management.md#account-picker) with
  the confirm step of TPK-AREQ5, so nothing is sent until the operator
  confirms. A session launched with a named account (`pinned`) shows the button
  disabled with that reason instead.

**The confirmation** is the picker's confirm text (TPK-AREQ5) and has three
parts:

- **The target.** For an account, `Switch to <account>`; for an **Auto** entry,
  `Switch to the account <strategy title> picks`, because the proxy host chooses when
  it receives the request, and the confirmation says so rather than naming an
  account it cannot promise.
- **The cost.** The next request after a switch reads no cache the old account
  wrote (the whole cached prefix is written again), so the confirmation says
  `The next request rewrites the cached prefix: about <cost> if the cache is
warm`, taking the cost from the
  [context breakdown's](#context-breakdown) cost if cold (LRC-AREQ4), the
  API-equivalent figure marked `~`. While the breakdown is loading it says
  `counting…` and the operator may confirm; when it is unavailable, `cost not
known`; when the cache has already expired, `the cache has expired: no extra
cost`.
- **The two actions**, **Confirm** and **Back**.

Choosing the confirmed item sends `POST /api/v1/sessions/{id}/account-switch`
with `target_account` for an account, or `strategy` for an Auto entry
([REST API § Switch Session Account](REST-Service/API.md#switch-session-account)).
A refusal (`pinned`, `no_alternate`, `target_not_permitted`) is shown in words
in the popup, and the session stays on its account.

**Details of the Switch Account button (M7b).** Approved by the operator on
2026-11-20.

- The **Switch Account** button is the popup's first row, so it is in view
  when the popup opens: `[ Switch Account ]` at the left. A click on it, or
  `Enter` wherever the popup is scrolled to, opens the picker. A session
  launched with a named account shows the label muted and, at the right,
  `pinned`; neither the click nor `Enter` does anything then. The button is
  offered once the hub has listed the session's account (the picker needs
  its agent).
- The picker is the dialog of TPK-AREQ1 in the modal style, titled
  `Account · <agent>`, over the popup, which stays open under it. While it
  is open it takes every key and click, a click outside it does nothing, and
  `Esc` on the list closes it (the popup remains). Opening it asks for the
  context breakdown whose cost the confirmation states.
- The cost line has the stem `The next request rewrites the cached prefix:`
  before each of its forms, `about ~$0.0792 if the cache is warm` (the
  figure from the breakdown's `costIfColdMicroUsd`, four decimals below a
  dollar as the breakdown's `Cost if cold` row words it), `counting…`,
  `cost not known` and `the cache has expired: no extra cost`. The breakdown
  being unavailable, refused, or serving no cost is `cost not known`; the
  cache having expired (its `expired` flag, or its `expiresInMs` counted
  down against the viewer's clock) is the last form even when the answer has
  a cost. The line is redrawn while the confirmation shows, so a breakdown
  that arrives replaces `counting…`.
- What became of the switch is a note under the button: `switching…` while
  the request is awaited, `Switched to <account>: the next request uses it`
  after a `200` (the popup then asks the hub for the limits and the
  alternates again, and the account heading and the row's runway follow with
  the session's next request), and after a refusal or a failure `Not
switched: <reason>` and `The session stays on its account`. The reasons are
  the viewer's own words for `pinned` (`the session was launched with a named
account`), `no_alternate` (`no other account is permitted and not limited`),
  `target_not_permitted` (`that account cannot be used now`), `400`
  (`the hub refused the request`, or `the proxy host does not serve that
strategy`), `429` (`another switch is in progress, try again`), `502`
  (`the proxy answered with an error`), `503` (`no proxy is serving this
session`), `504` (`the proxy did not answer in time`), any other status
  (`the hub answered HTTP <status>`) and no answer (`the hub did not
answer`). The note stays until the popup is opened again.

### Version popup

Serves: SVSB-AREQ12.

Title `Versions`, 64 columns wide. A click on the
[version item](#the-version-item), the leader followed by `v`
(`keys:show-version-popup`) and the command palette's "Show the Agent Harbor
versions" open it. Its rows come in three groups, each under a heading, in
this order; each value is right-aligned like the other popups' figures, and a
note under a row is `color:muted`. A value no source gives reads `unknown`,
never a guess.

1. **Agent Harbor.** One row, `This machine`, whose value is the version of
   the `ah` binary that draws the viewer: the first word after `ah` that
   `ah --version` prints (`version_string` in `crates/ah-cli/src/version.rs`:
   `0.6.17` for a release build, `0.6.17-dev+a1b2c3d.status-bar` for a
   development one). Its note is the rest of that line without the
   parentheses: the build profile and date when the build has them, the build
   channel and, for a development build, the checkout id
   (`debug, 2026-11-15, channel dev, checkout 0123456789ab`).
2. **Hubs.** One row per hub this machine's daemon keeps a connection to, in
   the order the daemon lists them, labelled with the hub's catalog name
   (`[servers.<name>]`, [Configuration.md](Configuration.md)), its value the
   Agent Harbor version the hub reports, and a note with the hub's URL and,
   when the connection is not `online`, its state (`offline`, `connecting`).
   - The hubs are the rows of the daemon's `GetServerConnections`
     control-socket request
     ([Remote-Mode.md §3.1](Remote-Mode.md), the rows `ah servers status`
     prints: `name`, `url`, `state`). Every row is listed, whatever its state.
   - Each hub's version is the `version` of its `GET /api/v1/version` answer
     ([REST API § Health and Version](REST-Service/API.md#health-and-version)),
     which needs no credential. When the popup opens the viewer asks the
     daemon for its hubs, at most 5 seconds for connecting to its control
     socket and its answer together, then asks every listed hub at once, at
     most 5 seconds each, and draws each answer as it arrives; reopening the
     popup asks again, and nothing is asked while the popup stays open or is
     closed: closing it drops the requests still awaited.
   - While the daemon's list is awaited the group is one row `Hubs` whose
     value is `checking…`. While a hub's answer is awaited its value is
     `checking…`. When the request fails the value is `unknown` and the note
     gives the reason after the URL: `no answer` (refused, unreachable or out
     of time), `HTTP <status>` (a redirect among them: none is followed), or
     `not a version answer` (a body without a non-empty string `version`, or
     one longer than 64 KiB, which is not read past that). The note's parts,
     the URL, the state and the reason, are joined by a middle dot with a
     space on each side
     (`http://10.0.0.5:8080 · offline · no answer`). A reported version is
     shown with its control characters and escape sequences removed and at
     most 64 characters, a longer one cut with `…`.
   - With no daemon running the group is one note, `no daemon is running, so
no hub is connected`; when the daemon is running and has no enabled
     server, `no hub is connected`; when the daemon does not answer the
     request (its control socket refuses the connection, it answers with an
     error, or it takes more than the 5 seconds), one row `Hubs` whose value
     is `unknown`, noted `the daemon did not answer`.
3. **Agentic software.** Two rows:
   - The third-party agent CLI, labelled with its name (`Claude Code`,
     `Codex`; `Agent` when the launch does not name its agent), its value the
     version the session recorded: the launcher's probe of the agent's
     `--version` at launch (`recorded_agent_version` in
     `crates/ah-cli/src/agent_launchers.rs`), which the recording keeps as the
     `session_metadata` event's `agent.agent.version` (`session_metadata_event`
     in `crates/ah-tui/src/record.rs`). The live recorder reads the value its
     launch was given; a recording is read from that event. A stand-in
     (`latest`, `default`, `unknown`: `AGENT_DETAIL_PLACEHOLDERS` in
     `crates/ah-rest-api-contract/src/direct_sessions.rs`), an empty value,
     a probe that failed or timed out, and a recording without the event all
     read `unknown`.
   - `Model`, the model of the session's last main-conversation request, as
     its usage record names it (`model`,
     [LLM-Request-Capture.md](LLM-Request-Capture.md#lrc-areq1)), the request
     `N% ctx` measures. It reads `unknown` before the first main request
     completes and in a view with no usage source.

   Nothing else in the session's stack is recorded, so the popup lists
   nothing else: no launch records the agent's runtime (such as Node.js),
   its MCP servers or its extensions.

**In a replay.** The `.ahr` replay viewer opens the popup as its leader
followed by `v` or from the version item of its leader-mode row
(ah-agent-record.md §6.0.5 LRK-AREQ9), with the same groups and rules, and
one row more: its first row, above the `Agent Harbor` heading, is the note

```text
Agent and model: as recorded. Agent Harbor and hubs: now.
```

in `color:muted`, cut with `…` like any note on a screen too narrow for it.
It says where each value comes from:

- `This machine` is the version of the `ah` binary that runs
  `ah agent replay --viewer`, which hands it to the viewer as
  `ah agent record` does, and the hubs are asked when the popup opens: both
  are the versions in use now, not those of the recorded session.
- The agent row reads the recording's `session_metadata` event: the label
  is the name of its `agent.agent.software`, the value its
  `agent.agent.version`, the version the launcher's probe recorded. The same
  stand-ins, an empty value, and a recording without the event (or whose
  event does not parse) read `unknown`, labelled `Agent` when the event names
  no agent.
- `Model` is the model of the recording's last main-conversation request, from
  its usage records, the replay viewer's usage source (SVSB-AREQ3), the
  request its `N% ctx` measures; `unknown` for a recording with no usage
  records.

<a id="halts-popup"></a>

### Halts popup

Serves: SVSB-AREQ19.

Opened by a click on the halts indicator. Titled `Halts prevented`. Its rows
come from the published level only (PHM-AREQ1): one row per non-zero leaf,
`<count> × <name>`, in the order of the leaf table in
[Prevented-Halts-Metric.md § Leaf counters and their names](Prevented-Halts-Metric.md#leaf-counters-and-their-names),
with that section's group headings and its note under "Stuck commands". The
note shows whenever a stall leaf is non-zero: under the "Stuck commands"
heading when two or more are, and otherwise right under the one stall row,
which has no heading to carry it. A session with no prevented halts shows one
row, `Nothing has been needed yet`. The last row, `Open analytics`, opens the
Session Analytics session view (also on `Enter`). The popup holds no counting rule and no names of its own: the
names come from the one table in code, which the WebUI reads from
`GET /api/v1/analytics/prevented-halt-leaves`
([REST-Service/API.md § Prevented-Halt Leaf Names](REST-Service/API.md#prevented-halt-leaf-names)).
The WebUI shows the same rows in its shared popup, anchored to the halts chip.

#### Open analytics in the recorder and the viewers

Serves: SVSB-AREQ19 (amended 2026-12-07).

The live recorder (both views), the post-record viewer and the `.ahr` replay
viewer are not hosted by the dashboard and have no daemon to ask for a
rollup, so each draws the Session Analytics session view itself: the
Analytics screen of [TUI-PRD.md](TUI-PRD.md) (the dashboard's, drawn by the
same code) with its **Session** tab only. A host knows one session, so it
shows no Project or Global tab rather than a "global" that is this session
again.

- **Its data.** The host folds the session's recorded events, in order, as
  it is given them, with the derivations `GET /api/v1/analytics` replays each
  session through (registered in one place; [Session-Analytics.md](Session-Analytics.md)):
  the live recorder every event it records, the post-record viewer the
  finished recording's, the replay viewer the `.ahr` file's. It keeps no list
  of the events, so a long session costs it no more memory than its
  analytics. `Open analytics` draws the session as folded then; the view does
  not follow new events, and opening it again shows the newer ones. Its halts section
  therefore lists the leaves the halts popup lists, with the same counts,
  because both come from `PreventedHaltsDerivation` over the same events in
  the process that hosts the session ([Prevented-Halts-Metric.md
  PHM-AREQ1](Prevented-Halts-Metric.md#phm-areq1)).
- **Changes recorded.** The snapshot count and the disk size are the ones the
  row's changes segment shows. The host does not ask the snapshot store what
  could be reclaimed, so `reclaimable` reads `unknown`.
- **Drawing and keys.** It covers the whole terminal, as on the dashboard.
  While it is open it takes every key and every mouse event: `Esc` closes it
  and the view the popup was opened from is drawn again; any other key, the
  leader included, does nothing and never reaches the session. `Esc` closes
  only the analytics view: it does not also close the recorder after the
  agent has exited. The recorded session keeps running underneath. A popup
  an intent delivered to the viewer opens ([Intents.md](Intents.md)) closes
  the view first, so the popup is seen.
- **A viewer given no events.** A viewer that is given only the published
  level, not the session's events (`ah session join`, a follower of a
  recorder), has nothing to fold: its view shows the Session tab with
  `This viewer is not given the session's events, so it has no analytics to
show.` instead of zeros.

### The version popup in the attach viewer

Serves: SVSB-AREQ12.

`ah session attach` draws its own chrome: the one status row and the command
palette are escape sequences written around the session's passthrough output
(`crates/ah-cli/src/attach_chrome.rs`), not a ratatui frame. Its leader
followed by `v` (or `V`, a follower matching with or without Shift) opens the
version popup, with the content of § Version popup and the rules of
[the shared status-row popup](#the-shared-status-row-popup), from the shared
code:

- **Drawing.** The shared popup (`StatusPopup` with the version popup's
  content and the default theme) draws into an off-screen ratatui buffer the
  size of the window, and the viewer writes the popup's rectangle of that
  buffer to the terminal, row by row: each row positioned with `CUP`, each
  cell's colors and modifiers as SGR, attributes reset at the end. The frame,
  title, padding, size, scroll markers and colors are therefore the shared
  popup's. Nothing outside the rectangle is written.
- **Placement.** The attach row draws no item the popup belongs to, so the
  anchor is the status row's right end: the popup's right edge is the
  window's right edge and its bottom border is on the row above the status
  row (the window's last row).
- **While it is open.** As while the palette is open, the session's output
  updates the screen model only, so it cannot draw over the popup, and no key
  reaches the session. The viewer reads the keys from its raw input: `Esc` (an
  `ESC` byte alone in its read) closes the popup; `Up` and `Down`, `PgUp` and
  `PgDn`, `Home` and `End` (their CSI and SS3 forms) scroll it as the shared
  keys do; every other byte, the leader included, does nothing. A mouse
  report, which reaches the viewer only while the session's agent tracks the
  mouse, closes the popup when it is a left press outside it and otherwise
  does nothing; none reaches the session. A resize draws the popup again for
  the new window.
- **Closing.** Closing repaints the agent's screen from the screen model and
  the status row, as closing the palette does.
- **Requests.** The hubs are asked when the popup opens and the requests
  still awaited are dropped when it closes, by the rules of § Version popup;
  each answer draws the popup again.

The rows' sources:

- `This machine`: the version line of the `ah` binary that runs the attach
  (`long_version_string`), split into the version and its note as above.
- The hubs: this machine's daemon and each hub's `GET /api/v1/version`, as
  above; the daemon is never started for this.
- The agent row: the session record, `GET /api/v1/sessions/{id}`, asked of
  the server the attach asks the session's snapshot mode of (the attach's own
  server on a fleet route, else this machine's daemon, never started for
  this), once, in the background when the attach starts, with the snapshot
  mode's limit of 3 seconds. The label is the name of the record's
  `agent.agent.software`, the value its `agent.agent.version`: the agent and
  version as the server records them, for a recorded launch those of its
  `session_metadata` event. While the answer
  is awaited the value reads `checking…`; with no server to ask, a failed or
  late answer, a stand-in or an empty value it reads `unknown`.
- `Model`: `unknown`. The attach viewer has no usage source.

The attach palette's row "Show the Agent Harbor versions" (`Ctrl+6 v`) names
the same popup.

## Configuration

Serves: SVSB-AREQ5, SVSB-AREQ8, SVSB-AREQ10, SVSB-AREQ14, SVSB-AREQ15.

```toml
[tui.status-bar]
# One template for every view, or per view (the per-view key wins).
# A widget may carry a priority, 0 to 99: the higher is kept longer when the
# row is too narrow (SVSB-AREQ15); without one it has its default.
template = "{leader} {help:90} {spacer} {model} {cost:20} {context} {runway:60} {repo-stats.ci:10}"
template-native-live = "..."
template-post-record = "..."
template-activity = "..."
# Which figure `cost` and `cost-rate` show (the cost popup's checkbox writes it).
cost = "real"   # or "api-equivalent"
# The spending rate's trailing window, 1 to 5 minutes (LLM-Request-Capture.md LRC-AREQ2).
cost-rate-window = "5m"
# The native views' gutter (SVSB-AREQ5, § Gutters): "auto" (the default)
# measures it from the agent's screen; <n> sets both ends, [<left>, <right>]
# each, 0 to 4.
gutter = "auto"
```

The keys live in the user configuration and follow the
[layering of Configuration.md](Configuration.md); a repo or a session cannot
set them. As implemented (M5): the viewer reads `cost` and
`cost-rate-window` from the user file alone, and `ah config` validates them
through the configuration schema (`[tui.status-bar]`, `cost` one of `real`,
`api-equivalent`, `cost-rate-window` one of `1m` to `5m`). As implemented
(M14): `gutter` is read from the user file alone too and validated the same
way (`"auto"`, an integer 0 to 4, or an array of two such integers); a value of
another shape is reported by `ah config` and leaves the default, `"auto"`. As
implemented (M9): the four template keys are read from the user file alone
too. A template is parsed by one grammar
(`crates/ah-config-types/src/status_bar_template.rs`) in the configuration
loader and in the viewer; the loader reports a template that does not parse
(a priority among its faults) as a fault of its layer, naming the key, the
file and the widget, which `ah config` prints like every layer fault
([Configuration.md § A layer that does not load](Configuration.md#a-layer-that-does-not-load)).
`tiers` and `drop-order` under `[tui.status-bar]` are not keys any more
(SVSB-AREQ15, operator 2026-12-02): the loader reports either one, of any
value, as a fault of its layer whose problem names the replacement,
`tui.status-bar.<key> is no longer read: give each widget a priority in the
template instead, e.g. {tools:10} (a higher priority is kept longer)`, and the
viewer ignores both. Implemented in milestone M16 of the status-row plan
(2026-12-03).
Whether a `<plugin-id>.<widget-id>` is contributed by an enabled Extension the
viewer learns from the plugin host's `hello`
([Contributed widgets](#contributed-widgets)), so the viewer rejects a
template naming an undeclared one. `ah config` checks it too, as a warning
(decided by the operator on 2026-11-23): it reads the enabled Extensions'
plugin manifests (each `[[ui_plugins]]` part's `ah-plugin.json`, which the
Extension's install already validates) and their `contributes.slots[]` of
location `session-viewer.status-bar`, and reports each template key of the
user file that names a contributed
widget no enabled Extension declares as a line
`warning: <file>: tui.status-bar.<key> names the status row widget {<plugin-id>.<widget-id>}, which no enabled Extension contributes; ...`
on standard error. It is a warning and not a fault: the configuration still
loads, because a shared configuration may name an Extension that is not
installed on every machine. As implemented (M9b):
`ah_extensions::status_bar_widgets`, called by `ah config` and
`ah config show`. The viewer says a
template was rejected for 10 seconds from the first frame it is rejected in,
as `tui.status-bar.<key> rejected: <reason>`, and not again while the
rejection is the same. A template is the widgets' names in braces, in order;
a name may be followed by a colon and its priority, an integer from 0 to 99
(`{cost:80}`, SVSB-AREQ15; spaces around the name, the colon and the number
are allowed). Between two entries a template may write text, which belongs
to the entry before it (SVSB-AREQ20): `{leader} then {new}`. In text, `{{`
and `}}` write `{` and `}`:

| Widget                    | Segment                                                          |
| ------------------------- | ---------------------------------------------------------------- |
| `inbox`                   | inbox                                                            |
| `next`                    | next in inbox                                                    |
| `new`                     | new conversation                                                 |
| `help`                    | all shortcuts                                                    |
| `model`                   | model                                                            |
| `halts`                   | halts                                                            |
| `changes`                 | changes                                                          |
| `cost`                    | cost                                                             |
| `cost-rate`               | spending rate                                                    |
| `runway`                  | runway                                                           |
| `shared`                  | shared badge (not built: renders nothing)                        |
| `context`                 | context                                                          |
| `tools`                   | workspace tools (SVSB-AREQ13; nothing while none is configured)  |
| `switch`                  | switch affordance                                                |
| `acp`                     | ACP label                                                        |
| `leader`                  | the leader key (the caption with the text after it, SVSB-AREQ20) |
| `spacer`                  | the boundary between two groups (at most two; [Layout](#layout)) |
| `<plugin-id>.<widget-id>` | a [contributed widget](#contributed-widgets)                     |

A widget in a view where it means nothing (`leader` outside the native live
recorder and the `.ahr` replay viewer, `switch` in either of them) is shown
nowhere and is not an error, and neither is the text after it, which is
shown with it. A third `{spacer}`, text before the first entry or right after
a `{spacer}`, a `}` that is not doubled in text, a
name that is neither built in nor of the `<plugin-id>.<widget-id>` shape, a
priority on `{spacer}`, and a priority that is not an integer from 0 to 99 are
each a configuration error: `ah config` reports it with the key's origin. A
contributed name that no enabled Extension declares is a warning in
`ah config`, as above. In every one of these cases the viewer shows the
default template's widgets for that view and says once, in the relay-notice
place, that the template was rejected. A widget named twice is shown once, at its first place, with the priority
written there.

## Contributed widgets

Serves: SVSB-AREQ9.

An Extension contributes a widget as a [Plugin Framework](Plugin-Framework.md)
`slot` whose location is `session-viewer.status-bar`
([Plugin-Framework.md § Extension Points](Plugin-Framework.md#extension-points)).
The plugin supplies typed content, not a frame, so the row keeps fitting and
degrading every widget the same way:

- its **forms**, widest first: each a short text with an optional style from the
  [theme roles](TUI-Color-Theme.md) (`text`, `muted`, `accent`, `success`,
  `warning`, `error`); the row picks the widest that fits, as for built-in
  widgets, and never shows text the plugin did not supply;
- whether it is shown at the moment (a hidden widget takes no space);
- its **action**: open one of the plugin's `panel` contributions as a popup
  above the widget, run one of its [input commands](Input-Commands.md), or open
  an `http` or `https` link; or none. On the wire it is `slot/upsert`'s
  `action`: `{ "kind": "panel", "panel": "<panel-id>" }`,
  `{ "kind": "command", "command": "<name>" }` or
  `{ "kind": "link", "href": "<url>" }`. A link of another scheme is no action:
  a plugin cannot make the viewer open a local file or a custom scheme.
  A fourth kind, `{ "kind": "intent", "url": "agent-harbor://..." }`
  (approved by the operator on 2026-11-25; ☐ not implemented yet), sends an
  Agent Harbor intent with the widget's Extension as its origin. It runs only
  when that Extension holds the grant for the intent's form, and with no
  confirmation then ([Intents.md](Intents.md), INT-AREQ3 and INT-AREQ7). Until
  it is built (the plan's M9c), a widget with this action has none. The `command` action stays as specified and waits for
  [Input Commands](Input-Commands.md); a click on it does nothing until they
  are implemented.

The plugin is told the viewed session's id and the view (`native-live`,
`post-record` or `activity`) when a viewer opens the widget, and again
whenever either changes. It updates the widget by sending new content, which
it may address to that viewer, and then only that viewer draws it
([Plugin-Framework.md § Per-viewer slot content](Plugin-Framework.md#per-viewer-slot-content);
decided by the operator on 2026-11-23). Two viewers of different sessions
each draw the content sent for their own session and view, and a viewer of
another session never shows it. The host redraws at most once per frame and
drops a plugin's updates beyond 4 per second. A widget whose plugin has not
answered, or whose plugin is unhealthy
([Plugin-Framework.md § Restarts, circuits and health](Plugin-Framework.md#restarts-circuits-and-health)),
takes no space. Contributed widgets appear in a template only when named; an
Extension's enablement alone adds nothing to the row. Their text is
sanitized as the host sanitizes all plugin text (no control sequences).

As implemented (M9): the viewer reads the stream the dashboard reads
(`GET /api/v1/plugin/tui-frames`, behind `experimental.plugins`, at the
address `AH_PLUGIN_TUI_FRAMES_ADDR` names). The plugin host says `hello` with
the manifests of the plugins it runs for the viewer's tenant, which declare
their widgets as `contributes.slots[]` of location `session-viewer.status-bar`
and their panels as `contributes.panels[]`; the stream's host state carries
each plugin's widget ids and its panels' titles, sanitized as plugin text.
An upsert for a widget no manifest declares is dropped. The cap is applied per
plugin over any one-second window. A plugin is unhealthy while the host
process that runs it is down (crashed, or restarting): its widgets take no
space until it upserts them again. The panel popup is the
[shared status-row popup](#the-shared-status-row-popup), anchored to the
widget, titled with the panel's `title` from the plugin's manifest (its id when
it has none), at most 60 columns wide and 12 rows tall with its border; the
host is told the content's box (`contribution/resize`) and the plugin renders
the panel for it, so the panel popup never scrolls.

As implemented (M9b): the viewer's feed (`StatusWidgetFeed`) names its
viewer on the stream and opens each contributed widget its active view's
template names and the host declares (`StatusWidgetHost::sync_viewer`, each
frame, sending only what changed). The live recorder and `ah session view`
name the launch's session; the `.ahr` replay viewer names the session its
recording's `session_metadata` event names. A viewer that names no session
opens nothing, and its plugins send it only unaddressed content.

## Not in the row

- The vi-style `EDITING`/`SEARCH`/`NORMAL` mode indicator.
- Shortcuts other than the shortcut widgets (SVSB-AREQ14); every shortcut is
  listed in the `?` help modal, and in the native live recorder in the
  command palette.
- The `Target: <branch>` label.
- The scroll position (SVSB-AREQ2).

## Open questions

1. Where do the tool-execution followers of
   [ah-agent-record.md](ah-agent-record.md) appear in the row, and with what
   label?
2. Should the WebUI task header's chips follow SVSB-AREQ1 too (hide the changes
   chip without snapshots)?

## Implementation

- `crates/ah-tui/src/view/status_bar.rs`: the shared renderer (`StatusRow`,
  `StatusRow::from_template`, `narrowing_steps`), the templates
  (`StatusTemplate`, `StatusTemplateState`, `StatusBarLayout`) and the
  gutter's resolution (`resolve_status_row_gutter`, the table
  `STATUS_ROW_INSETS`); `crates/ah-config-types/src/status_bar_template.rs`:
  the template grammar the configuration loader and the viewer share;
  `crates/ah-tui/src/view_model/contributed_widgets.rs` and
  `crates/ah-tui/src/status_widgets.rs`: the contributed widgets, their
  plugins' health and their actions; `crates/ah-recorder/src/screen_gutter.rs`:
  the gutter's measurement and hysteresis, which `TerminalState` runs on each
  full redraw and resize, so every native view measures the same way.
- `crates/ah-tui/src/view/status_popup.rs`: the shared status-row popup
  (SVSB-AREQ11): its frame, size, placement and anchor, focus, keys,
  scrolling, clicks and resize, and the interface a popup's content
  implements. `crates/ah-tui/src/switchable.rs` (`SwitchableSession`) and
  `crates/ah-tui/src/viewer.rs` (`ViewerContextBreakdown`, the `.ahr` replay
  viewer) each hold the one open popup and route keys and clicks to it.
  `viewer.rs` also holds the replay viewer's leader mode (LRK-AREQ9) in
  `ReplayViewer`, which routes its keys and mouse apart from the terminal
  `ViewerEventLoop` draws on, and hands its caption and leader-mode row to the
  view model;
  `crates/ah-tui/src/replay.rs` reads the recording's `session_metadata`
  event and receives the local version from the `ah` binary for the replay
  viewer's version popup.
- `crates/ah-tui/src/view_model/context_breakdown.rs` and
  `view/context_breakdown.rs`: the context breakdown's rows, its content and
  the sidebar's copy of them; `crates/ah-llm-cost/src/occupancy.rs`: the
  occupancy and the windows.
- `crates/ah-tui/src/view_model/cost_popup.rs` and `view/cost_popup.rs`: the
  cost popup's rows and content; `crates/ah-llm-cost/src/session_cost.rs`: the
  cost ledger, both figures and the spending rate; the cost and spending-rate
  segments come from `SessionUsage::cost_segment`
  (`view_model/context_breakdown.rs`).
- `crates/ah-tui/src/view/halts_popup.rs`: the halts popup's lines and
  content (SVSB-AREQ19), laid out from the published leaves the view models
  hold (`SessionIndicatorsViewModel::halts_leaves`) and the leaf table
  `ah_analytics::prevented_halts::leaf`, which holds every name, group and
  note. Its `Open analytics` (`PopupAction::OpenAnalytics`) opens the host's
  session view ([Open analytics in the recorder and the
  viewers](#open-analytics-in-the-recorder-and-the-viewers)):
  `SwitchableSession` (the live recorder and the post-record viewer,
  `crates/ah-tui/src/switchable.rs`) and `ReplayViewer`
  (`crates/ah-tui/src/viewer.rs`) fold each session event as they are given
  it into an `ah_analytics::SessionAnalyticsFold`
  (`crates/ah-analytics/src/pipeline.rs`), which keeps no event list (only
  the lifecycle transitions the activity model reads) and runs
  `session_analytics_processor`, the processor `GET /api/v1/analytics` builds
  too; `AnalyticsViewModel::for_session` (`view_model/analytics_model.rs`)
  builds the screen from it. The post-record viewer and `ah agent replay
--viewer --ui` are given the recording's events
  (`AgentSessionDependencies::recorded_session_events`); the post-record
  viewer is also given the recording's prevented-halts level
  (`record::post_record_viewer_feed`), which it was not before, so its halts
  indicator read `0`.
- `crates/ah-tui/src/view_model/version_popup.rs` and
  `view/version_popup.rs`: the version popup's rows, its request for the
  daemon's hub connections and its `GET /api/v1/version` requests;
  `crates/ah-server/src/rpc/client.rs` (`connect_running_daemon`): the
  running daemon found through its PID file, never started, as
  `ah servers status` finds it;
  `crates/ah-cli/src/version.rs` (`version_string`, `long_version_string`):
  the local version, which the `ah` binary hands to the viewer it runs
  (`RecordArgs::ah_version`).
- `crates/ah-tui/src/live_keys.rs`: the leader-mode rows' followers (the
  live recorder's `leader_followers`, and the replay viewer's) and the
  version item's forms;
  `crates/ah-tui/src/view/session_viewer.rs` (`render_leader_followers`): the
  leader-mode row's layout, the version item at its right end.
- `crates/ah-cli/src/attach_chrome.rs` and
  `crates/ah-cli/src/session_attach_terminal.rs`: the attach viewer's `v`
  follower, its version popup written from the shared popup's buffer and the
  popup's keys; `crates/ah-cli/src/session_cmd.rs` (`attach_rest_client`,
  `ATTACH_SNAPSHOT_MODE_TIMEOUT`): the server the attach asks, and the limit,
  for the session record its agent row reads.
- `crates/ah-tui/src/view_model/session_indicators.rs`: indicator labels.
- ☐ Planned (M16): `crates/ah-scenario-format/src/agent_question/screen_facts.rs`,
  the capability record of the facts an agent shows on its own screen
  (Agent-Capability-Model.md ACM-AREQ2), which the native views ask to hide
  a widget (SVSB-AREQ16).
- `crates/ah-tui/src/view/session_viewer.rs` (`live_status_dock`,
  `render_leader_followers`) and `view/agent_session_view.rs`: hit-zone
  registration, the version item's included.
