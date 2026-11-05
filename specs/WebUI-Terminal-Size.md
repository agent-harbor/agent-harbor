# Terminal Size: Fixed Fonts, Viewer Grids and the Shared PTY

> **Status:** Operator decisions of 2026-11-05 (requests R2, R20 and R26,
> relayed by the `agent-upgrades` manager), quoted verbatim under
> [Source](#source). The requirements below were drafted from them by the
> implementing agent and carry `[status:proposed]` until a human confirms
> their wording; TSIZE-AREQ7 is delivered.
> Milestones: [`2026-11-05-WebUI-Terminal-Size.milestones.org`](../milestones/2026-11-05-WebUI-Terminal-Size.milestones.org).
> Parent spec: [WebUI-PRD.md § Live Terminal panel](WebUI-PRD.md#task-details-page).
> Supersedes there: the panel's font fit-scaling, "Resize is not sent by
> default" and the **Fit agent to window** action.
> Aligns: [Executor-Enrollment.md §6.3](Executor-Enrollment.md#63-service-definition-pattern)
> ("Resize is negotiated, not commanded") and
> [CLI/session.md](CLI/session.md) `ah session attach` ("sized to the
> smallest attached client"), which said the rule without defining who counts.

A session has one PTY, and so one grid (columns × rows), shared by every
viewer: browsers, the Electron app, `ah session attach`, the terminal UI and
the terminal the session was launched in. This spec says how that grid is
chosen, how each viewer computes its own, and how a viewer whose window is
larger or smaller than the shared grid shows it.

## Source

- Operator, 2026-11-05 (R2): "Tmux-like rules should be in effect, resizing
  the terminal to the minimum of all active viewers. Tmux is kind of smarter
  nowadays and detects inactive viewers somehow. We should support the same."
- Operator, 2026-11-05 (R2, correction): "NO, the browser should not scale
  the font. The browser should compute effective size by keeping the fonts
  at a fixed size, like a real terminal."
- Operator, 2026-11-05 (R20, via webui-qa): a session's screen is garbled
  because the WebUI's xterm is 80×24 while the session's PTY is 197×43.
- Operator, 2026-11-05 (R26): "I can feel a slight lag when interacting with
  the terminal in the WebUI. It's worth profiling where unnecessary latency
  might be injected."

## How tmux does it

tmux sizes a window from the clients that show it (`window-size`:
`smallest`, `largest`, `latest` or `manual`). A client that is not showing
the window, a read-only client and a client attached with `ignore-size` do
not count; `latest` uses the client that most recently had input
(`client_activity`). This spec takes `smallest` over the viewers that are
active, with activity defined per viewer kind, and lets read-only viewers
count only when no read-write viewer is active.

## Requirements

### TSIZE-AREQ1: A viewer's grid comes from its window at a fixed font `[status:proposed]`

Every viewer draws the terminal at a fixed font size, the viewer's own
terminal font setting (the WebUI's default is 13 px, monospace), and never
scales it. Its **own grid** is the largest grid that fits its terminal area
at that font: the browser divides the panel's content box by xterm.js's cell
size, as a terminal emulator does with its window; a terminal client takes
its terminal's size (`TIOCGWINSZ`). A viewer whose area is larger than the
shared grid draws the grid at the same font, anchored top left, and leaves
the rest of its area empty, as tmux does for a larger client. A viewer whose
area is smaller (it is inactive, see TSIZE-AREQ3) shows the grid clipped,
scrollable in both directions. The panel's font fit-scaling and the
**Fit agent to window** action are removed.

### TSIZE-AREQ2: Every viewer reports its grid and whether it is active `[status:proposed]`

On attach, and whenever either changes, a viewer reports its own grid and
whether it is active (TSIZE-AREQ3). A browser re-measures when the panel's
size changes (a window resize, a sidebar opening) and reports at most once
per 150 ms. A report is all a viewer sends about size: no viewer resizes the
PTY directly.

### TSIZE-AREQ3: Which viewers are active `[status:proposed]`

- **Browser and Electron panel:** active while its page is visible (the Page
  Visibility API: not a hidden tab, not a minimized window) and it had
  keyboard focus or input within the idle window. A hidden tab, a minimized
  window or a panel idle for the window stops counting at once.
- **Terminal clients** (`ah session attach`, the terminal UI, the terminal a
  session was launched in): active while they had input within the idle
  window, measured from attaching. A terminal does not tell a program
  whether anyone is looking at it, so input is the only evidence, as it is
  for tmux's `latest`.
- **Idle window:** 15 minutes by default; the user configuration key
  `terminal.idle-minutes`.

### TSIZE-AREQ4: The shared grid is the smallest of the active viewers' grids `[status:proposed]`

The **effective grid** is the smallest columns and the smallest rows, taken
separately, over the active read-write viewers' own grids; when no
read-write viewer is active, over the active read-only viewers'; when no
viewer is active, it stays as it is. It is never below 20 × 5. A viewer that
leaves stops counting at once.

### TSIZE-AREQ5: The PTY changes only when the effective grid does, and not on a flicker `[status:proposed]`

The effective grid is recomputed on every report and every activity lapse,
and applied once it has stayed the same for 300 ms, so a focus flicker or a
window being dragged does not resize the agent repeatedly. The PTY is
resized, and the agent receives `SIGWINCH`, only when the applied grid
differs from the PTY's.

### TSIZE-AREQ6: One authority, every viewer told the result `[status:proposed]`

The session's recorder decides the effective grid, because it is the one
process every viewer reaches: terminal clients through its session socket,
everything else through the daemon on its machine, which reports its
viewers to the recorder over the recorder control link as two grids (the
smallest over its active read-write viewers and over its active read-only
ones). A viewer attached through a hub is a viewer of the host's daemon: the
hub relays its reports with its stream. Every viewer is told the effective
grid (a `resize` frame) whenever it changes.

Delivered in two steps. In the first (M3, delivered), every server applies
the rule over the viewers attached through it — a hub over the browsers that
reach a session through it, a daemon over its own WebUI and Electron
viewers, a workstation over its local WebUI's viewers of a fleet session —
and resizes the PTY the way an explicit resize goes, through a read-write
viewer's connection (with none attached there, the grid stays). Until the
second (M3b), when the recorder takes the decision as above: viewers of one
session attached through two servers at once are each sized by their own
server, so the last to resize wins; `ah session attach` and the terminal a
session was launched in still resize the PTY directly, and the servers
correct it at the next viewer report or grid change.

### TSIZE-AREQ7: Every attach starts with the session's grid `[status:delivered]`

The first frames an attaching viewer receives include the session's grid,
also when it is painted from retained frames alone: the grid in effect where
those frames begin, then each later resize where it stands. Delivered by
`fix(terminal): always tell a follower the grid before the retained frames`
(issue `2026-11-05-webui-terminal-grid-ignores-the-session-size.org`).

### TSIZE-AREQ8: Keystroke to echo within 15 ms `[status:proposed]`

A key typed into the WebUI's terminal is painted, with the session's echo,
within 15 ms at the 95th percentile on a loopback connection
(`bench_webui_terminal_latency.spec.ts`, budget
`TERMINAL_LATENCY_P95_BUDGET_MS=15`). The profile of 2026-11-05
(`issues/2026-11-05-webui-terminal-keystroke-to-echo-latency.org`) found the
server path under 1 ms and the cost in the page: while any CSS animation
runs (the terminal's blinking cursor, the status dot's `animate-pulse`, its
`animate-ping` ring), Chromium defers the WebSocket message and xterm.js's
render to the next frame. So the terminal panel runs no CSS animation (its
cursor does not blink), and the task page runs none while the terminal is
shown. The listener sets `TCP_NODELAY` once a LAN measurement shows Nagle
delaying keystrokes.

## Design

| Piece                                                                                          | Where                                                                                                                  |
| ---------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| Panel grid from pixels; viewer reports; visibility and activity; no fit-scaling                | `webui/app/src/components/task-details/TerminalPanel.tsx`, `webui/shared/src/lib/terminal-viewer.ts`                   |
| WebSocket client frame `{"type":"viewer","cols","rows","active"}`                              | `crates/ah-rest-server/src/handlers/sessions.rs` (REST-Service/API.md § "Attach Session Terminal")                     |
| Per-session viewer registry, the debounced rule, the resize through a viewer's connection (M3) | `crates/ah-rest-server/src/terminal_viewers.rs`; the relays in `handlers/sessions.rs` and `handlers/fleet_sessions.rs` |
| Server → recorder viewer summary (M3b)                                                         | `TaskManagerMessage::ViewerGrids` over the recorder control link (`crates/ah-tui/src/recorder_control_link.rs`)        |
| Terminal clients' reports and activity (M3b)                                                   | `ah session attach` (`crates/ah-cli`), the session socket (`crates/ah-recorder`)                                       |
| The effective-grid rule (pure) and its debounce                                                | `crates/ah-recorder/src/viewer_grid.rs`, used by the server registry now and by the recorders in M3b                   |

The rule is a pure function of the reported viewers (their grids, kinds and
activity) and the current PTY size, so its cases are unit tests; the
debounce and the lapse timer are a small state machine around it. The
recorder's own terminal (a foreground launch) is one more terminal viewer.

## Checks

Named in the milestones file: the pure rule's cases (several viewers of
different sizes, one going inactive, one leaving, read-only only), the
panel's grid from pixels at a fixed font with no scaling, the debounce (one
`SIGWINCH` for a burst of reports), and a browser test with two pages of
different sizes, one of them hidden, against a real session.
