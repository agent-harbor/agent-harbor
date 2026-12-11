---
status: Approved
last_updated: 2026-11-26
---

<!-- cspell:ignore shuold -- verbatim operator quotes keep their typos -->
<!-- cspell:ignore smithay -->

# Fleet Popup

> **Status:** Approved by the operator, 2026-11-18, as written and not staged. Proposed 2026-11-09. Serves
> [FBAL-AREQ2](Fleet-Balance.md#fbal-areq2-the-tray-icon-opens-a-fleet-popup) and
> [FBAL-AREQ1](Fleet-Balance.md#fbal-areq1-the-balance-of-inference-compute-and-backlog-is-measured-and-shown).
> Part of the [Fleet Balance](Fleet-Balance.md) suite.
>
> ☐ **Amended (proposed 2026-11-24; operator answers of 2026-11-25 recorded in [Operator-Capacity.md](Operator-Capacity.md); dialog under redesign).** This popup
> becomes one presentation of the [fleet summary](Fleet-Summary.md), which
> now owns the content (vital signs, balance, fleet rows, remedies, the
> per-factor drill-downs) and its data feed; the WebUI's fleet pulse strip
> and dialog are the other. The operator, 2026-11-24: "BTW, what I'm
> describing here shuold be specified once in the spec and it should govern
> both the tray icon popup and this popup." The approved text below is kept;
> the amended passages are marked _Amended 2026-11-24_.
>
> ☐ **Amended 2026-11-25 (the operator chose the layout).** The popup
> presents [Fleet-Summary.md → Tray presentation](Fleet-Summary.md#tray-presentation):
> the WebUI dialog's settled layout at the popup's size. The layout below
> is the amended one; the balance bars, the balance square and the fleet
> rows of the earlier text are superseded (marked where they appear).
>
> **For implementers:** what is settled and what is still moving, and what
> this popup should do today in each case, is
> [Fleet-Summary.md → Design status for implementers](Fleet-Summary.md#design-status-for-implementers),
> kept current with every operator decision.

## Summary

The fleet popup is a small window of the **Background Process**
([Glossary](../Glossary.md#desktop-processes)) that opens from the tray icon. The
icon answers "are my agents working?"
([Agent-Harbor-GUI.md → Animated Tray Icon](../Agent-Harbor-GUI.md#animated-tray-icon)).
The popup answers the next questions: what limits the fleet, what is going to
waste, and what to do about it. It shows the [balance](Balance-Model.md), the
fleet's vital statistics, and at most two [remedies](Remedies.md). It is a
glance surface, not a dashboard. Every row links to the page of the app that
owns the detail.

_Amended 2026-11-24:_ what the popup shows is defined by
[Fleet-Summary.md → Content](Fleet-Summary.md#content); this document keeps
the popup's window, layout, platform behaviour and footprint. Where the two
differ, Fleet-Summary.md's content and this document's presentation hold.

## Opening and closing

| Platform | Opens the popup                                                    | Opens the menu               |
| -------- | ------------------------------------------------------------------ | ---------------------------- |
| macOS    | Click on the menu-bar icon                                         | Right-click or Control-click |
| Windows  | Left click on the notification-area icon                           | Right click                  |
| Linux    | StatusNotifierItem `Activate` (left click where the host sends it) | `ContextMenu` (right click)  |

- The menu's first item is **Fleet overview…**, which opens the popup. Some
  Linux tray hosts (the GNOME AppIndicator extension among them) open the menu
  on every click and never send `Activate`. On those hosts the popup is one
  extra click away instead of unreachable.
- The menu keeps its current items
  ([Agent-Harbor-GUI.md → Tooltip + context menu](../Agent-Harbor-GUI.md#tooltip--context-menu)).
  On macOS this moves the menu from a primary click to a secondary click.
- The popup closes on Esc, on a second click on the icon, and on focus loss.
  Choosing an action closes it after the action has started.
- An optional global hotkey, `AH_BACKGROUND_POPUP_HOTKEY` (unset by default),
  toggles it like the launcher hotkeys
  ([Slint-Tier1-Launcher-PRD.md → Configuration and Defaults](../Slint-Tier1-Launcher-PRD.md#configuration-and-defaults)).

## Window

- Borderless, rounded, 360 logical pixels wide. Its height follows the content
  up to 560 px, after which the remedies section scrolls.
- Anchored to the icon: below it on a top menu bar or panel, above it on a
  bottom taskbar, kept inside the work area of the icon's monitor. Where the
  platform does not report the icon's position (some StatusNotifierItem hosts),
  it opens at the pointer.
- **Size changes: one edge docked, the other moves** (the operator,
  2026-11-26: "I've actually imagined how it would work for the tray icon
  where it will always expand in a single direction (one edge docked to the
  tray, the other expanding and collapsing)"; logged in
  [Fleet-Summary.md → Design status](Fleet-Summary.md#design-status-for-implementers)).
  When the content's height changes while the popup is open (a section
  appearing or going, a line wrapping differently with new data, the
  daemon falling asleep or waking), the popup's **docked edge**, the one
  next to the tray icon, stays where it is and the **opposite edge** moves:
  - a tray at the **bottom** of the screen (the Windows taskbar, most
    Linux panels): the bottom edge is fixed and the popup grows upward and
    shrinks downward;
  - a **top** menu bar or panel (macOS, GNOME, Hyprland or Sway with waybar
    at the top): the top edge is fixed and the popup grows downward;
  - a **side** panel (left or right): the popup opens beside the icon; the
    edge next to the panel is fixed horizontally (the width never changes),
    and vertically the edge aligned with the icon stays: the top edge when
    the icon is in the upper half of the work area (growing downward), the
    bottom edge when it is in the lower half (growing upward);
  - opened **at the pointer** (the icon's position unknown): the edge
    nearest the pointer, by the same upper/lower half rule.

  The docked edge is decided when the popup opens, from the icon's
  rectangle against its monitor's work area (the side where the work area
  is cut by the panel), and does not change while it is open.
  The height animates from the height on screen to the new one over the
  WebUI's base duration (200 ms) times the account's `ui.motionSpeed`
  (Slow ×1.5, Normal ×1, Fast ×0.6) at the ease-out curve
  (`cubic-bezier(0, 0, 0.2, 1)`), the same as the WebUI's fleet dialog
  ([Fleet-Summary.md → The tree of details](Fleet-Summary.md#the-tree-of-details),
  Size changes; [Design-System.md → Motion](../Design-System/Design-System.md#motion)).
  A change mid-way starts from the height on screen (no jump back). With
  `ui.motion` Off, or System while the OS asks for reduced motion (macOS
  "Reduce motion", Windows "Animation effects" off, GNOME's
  `enable-animations` false), the size changes at once. The content is laid
  out at its final size from the first frame; the moving edge reveals or
  covers it, nothing inside reflows. Growing stops at the 560 px cap or at
  the work area's far edge, whichever comes first, and the content scrolls
  past it (the remedies section, as above); the docked edge never leaves the
  icon to make room.

- **Notes for the implementer (STL-M12 to STL-M14).** Slint does not
  animate a window's size; drive it from Rust. Two ways, the first where the
  platform allows it:
  1. **Reserve, then reveal.** Make the window as tall as it can get (560 px
     or the work area) once, transparent, and animate the card inside it:
     the card's docked edge at the window's docked edge, its height a Slint
     property with `animate height { duration: …; easing: ease-out; }` (the
     duration computed from the speed, 0 when motion is off). No per-frame
     window-manager traffic and no tearing; the transparent part must not
     take clicks: an input region (X11 Shape extension,
     `wl_surface.set_input_region` on Wayland); on Windows a layered window
     (`WS_EX_LAYERED` with per-pixel alpha) passes clicks through fully
     transparent pixels, which a GPU-composited swap chain may not, so
     verify it with the renderer in use; on macOS click-through of
     transparent pixels is not dependable for a layer-backed view
     (`ignoresMouseEvents` is all or nothing), so use way 2 there.
  2. **Move and resize together, each frame** (a Slint `Timer` at the
     display's rate, or the animated property's change callback): set the
     new size and the position that keeps the docked edge in one atomic
     call where the platform has one, so no frame shows the new size at the
     old position: macOS `NSWindow setFrame:display:animate:` (with
     `animate: YES` AppKit animates it natively, and the frame's origin is
     its bottom-left, so a top-docked popup moves its origin as it grows),
     Windows `SetWindowPos` (or `DeferWindowPos`) with position and size
     together, X11 `XMoveResizeWindow` on the override-redirect window.
     winit's separate `set_outer_position` and `request_inner_size` can show
     one torn frame; go through the raw window handle for these.
  - **Wayland**: a client cannot position a toplevel. With the
    wlr-layer-shell protocol (wlroots compositors such as Hyprland and Sway,
    KDE Plasma; not GNOME), make the popup a layer surface anchored to the
    panel's edge (and the icon's side, with margins): the compositor keeps
    the anchored edge in place, so a new `set_size` committed with the next
    buffer resizes it from that edge, atomically. winit has no layer-shell
    support: it needs Slint's platform API over smithay-client-toolkit or an
    existing layer-shell integration. An `xdg_popup` needs a parent surface
    of our own, and the tray icon belongs to the panel's process, so it is
    not an option. Without layer-shell (GNOME), a toplevel stays where the
    compositor put it and grows from its top-left: there the popup grows
    downward whatever the panel's side, or opens at its final height and
    does not animate.
  - Read `ui.motion` and `ui.motionSpeed` from the account preferences the
    popup already follows
    ([Design-System.md → Motion](../Design-System/Design-System.md#motion),
    Other surfaces), and the OS's reduced-motion setting for `system`.
- Visual language of the launcher
  ([Slint-Tier1-Launcher-PRD.md → Visual Requirements](../Slint-Tier1-Launcher-PRD.md#visual-requirements)):
  neutral surfaces, one accent, amber for warnings and red for errors, macOS
  translucency, system light and dark themes, no nested cards.
- Money follows
  [WUI-AREQ1](../WebUI-PRD.md#wui-areq1) (amended 2026-11-25): what the
  subscriptions saved against API rates, the subscription spend where there is
  room, and API-rate equivalents labelled as such, in the Token burn details
  ([Fleet-Summary.md → The tree of details](Fleet-Summary.md#the-tree-of-details)).
  Offers that cost money show their price on the offer page they open
  ([Remedies.md → Prices](Remedies.md#prices)).

## Layout

From top to bottom:

_Amended 2026-11-25_ ([Fleet-Summary.md → Tray presentation](Fleet-Summary.md#tray-presentation)):

```text
┌────────────────────────────────────────────┐
│ 12 active · 3 waiting · answer 4m          │  header
│ 3.4k tok/s · 88% on 5 machines             │
├────────────────────────────────────────────┤
│ Sessions  12 working · 3 waiting   ↩ 4m  › │  indicators: the last
│ ▁▂▃▅▅▆▅▅▆▆▇▆▆▅▆▇▇▆  -–-–-–-–-–-–-–-–-–-  │  hour, 24 px each;
│ Token burn  ▼ 3.4k tok/s · 88% of 3.9k   › │  a click opens the
│ ∿∿∿∿∿∿∿∿∿∿∿∿∿∿∿∿∿∿∿∿ ──────── target ── │  app's dialog with
│ Fleet CPU  62% avg · 91% high          6 › │  it in focus
│ ‾‾⁀⁀‾‾⁀⁀‾‾ ──────── ideal ── ____‿‿____  │
├────────────────────────────────────────────┤
│ The current bottleneck is ready work:      │  bottleneck
│ 6 sessions can run; 14 could without it.   │
│ Keep the fleet busy by reviewing the 2   › │  what would help
│   plans waiting on you                     │  (two)
│ Keep the fleet busy by starting a spe…   › │
├────────────────────────────────────────────┤
│ You        █████│█████████            16 › │  capacity now: bars
│ Accounts   █████│██████████████       22 › │  on one scale, the
│ Machines   █████│███████              14 › │  rule is what runs
│ Ready work █████│                      6 › │
├────────────────────────────────────────────┤
│ ⚠ 32 session-hours of team-pool-b quota … │  going to waste
├────────────────────────────────────────────┤
│ Open Agent Harbor · Account limits · Health│  footer
└────────────────────────────────────────────┘
```

### Header

The same numbers as the tooltip, with the same scope rules and the same
`degraded` suffix
([Agent-Harbor-GUI.md → Fleet scope](../Agent-Harbor-GUI.md#fleet-scope)), and
the sessions waiting for input with the operator response latency
([Fleet-Summary.md → Vital signs](Fleet-Summary.md#vital-signs)): "12 active
· 3 waiting · answer 4m", then "3.4k tok/s · 88% on 5 machines" ("longest
wait 12m" until the server records answers). The popup and the icon never
disagree. Under it, a 24 px sparkline of the last hour's burn rate with the
target as a thin solid line at two thirds of its height, from the frames the
Background Process receives while the popup is open.

_Amended 2026-11-24 (proposed, presenting
[Fleet-Summary.md](Fleet-Summary.md), the operator's requests of that day):_
the waiting count, the operator response latency and the burn sparkline.

### Balance

_Amended 2026-11-25:_ the balance is the bottleneck sentence, the two
remedies phrased as outcomes and the four capacity rows of the amended
layout ([Fleet-Summary.md → Tray presentation](Fleet-Summary.md#tray-presentation));
the headline, bars and square below are superseded and kept as the approved
record.
_Amended 2026-11-25_ ([FBAL-AREQ16](Fleet-Balance.md#fbal-areq16-throughput-grows-until-the-operator-binds-and-the-reasonable-remedies-are-exhausted)):
the section reads in three states, `normal`, `remedies-left` (the bottleneck
sentence, then "What's left before the practical limit" without
`backlog.unblock`, the first highlighted) and `near-practical-limit` (the
reassurance and "Nothing to do: this is a healthy load."), and, while
inference is capped, ends the sentence "Inference is at the workspace's
limit." ([Fleet-Summary.md → Balance](Fleet-Summary.md#balance)).
_Amended 2026-11-25_ (the operator): the capacities are named You,
**Inference**, Machines and Ready work ("Accounts" is no longer a capacity
name), and a `release.*` remedy is never one of the two remedies: it has
its own "Going to waste" line under them, in every state
([Fleet-Summary.md → Remedies](Fleet-Summary.md#remedies)).

- **Headline.** It names the state of the pool `any` from the
  [balance model](Balance-Model.md#binding-resource-and-state): "Limited by
  backlog: 6 of 14 sessions", "Balanced: 9 sessions", or "Balance unknown: 3
  accounts not checked". The second number is the throughput the next resource
  would allow, so the reader sees what the deficit costs.
- **Bars.** One horizontal bar each for inference, compute and backlog, on one
  shared scale of sustainable sessions, with a vertical rule at the throughput.
  The binding bar is drawn in the accent colour and the slack beyond the rule
  is drawn light. Bars of equal length are chosen over a triangle or radar
  chart because lengths on a common axis can be compared at a glance, and the
  slack reads directly as the part past the rule.
  _Amended 2026-11-24 (proposed; operator answers of 2026-11-25 recorded in Operator-Capacity.md;
  [FBAL-AREQ12](Fleet-Balance.md#fbal-areq12-operator-capacity-is-the-fourth-capacity)):_
  the bars are replaced by the **balance square** of the four capacities
  (inference, compute, backlog and operator) at 96 px, with four factor rows
  beside it: name, sustainable sessions, "limiting" on the binding ones.
  Its geometry, and why it keeps the bars' common-scale property, are
  [Fleet-Summary.md → The balance square](Fleet-Summary.md#the-balance-square).
  While the operator is away and binds, the headline says so ("Limited by
  you, away until 09:00").
- _Amended 2026-11-24:_ **Factors drill down.** Each bar (now each factor
  row and each corner of the square) is a control
  (Tab, Enter): it opens the app on the fleet dialog's drill-down for that
  factor (`agent-harbor://fleet/<factor>`,
  [Fleet-Summary.md → Drill-downs](Fleet-Summary.md#drill-downs)), whose
  plots need more room than this window. The popup closes after it opens.
- **Other pools.** One line per other pool in deficit, worst first, up to two,
  each linking to the WebUI capacity panel filtered to that pool.
- **Perishable surplus.** The largest
  [perishable surplus](Balance-Model.md#perishable-surplus) in amber, with its
  deadline. Quota that resets within 24 hours, and rented executors idle for more
  than an hour, qualify. _Decided by the operator 2026-11-27:_ "idle for more
  than an hour" reads the entry's elapsed `idle_hours`, not its
  `projected_idle_hours`. _Amended 2026-11-26:_ the line is the first of the
  summary's Going to waste list: with no perishable entry, the first entry
  of what the away hours left unused ("Machine capacity unused while you're
  away, about 45 session-hours a night",
  [Away-Hours.md → Going to waste](Away-Hours.md#going-to-waste)).

### Fleet

_Amended 2026-11-25:_ superseded as a section: machines are in the Fleet CPU
indicator's executor status, accounts in the Inference capacity row, work in
the Sessions indicator and the Ready work row.

Three rows, each linking to its page:

- **Machines.** "N/M executors" (available of all, the executor summary),
  "▲n" overloaded machines, and the
  [fleet CPU profile](Fleet-Summary.md#fleet-cpu-profile) at 120 × 16 px:
  a line, as in the WebUI strip (one algorithm): the executors along x with
  the most loaded at the left descending to the right (the operator,
  2026-11-24: "the most loaded ones to the left"), each one's demand over
  the ideal, the ideal a thin reference line, excess above it shaded warning
  to error, offline machines a dotted baseline at the right end in
  proportion to their number. Without CPU samples the
  profile shows the ideal and the offline share alone. (_Amended
  2026-11-24_; it replaces the counts by host-room verdict, which the fleet
  dialog's Machines row keeps.)
- **Accounts.** Accounts in rotation, exhausted ones with their soonest reset,
  and the count needing a login. Links to `agent-harbor://account-limits`.
- **Work.** Running sessions, ready work, and work waiting on the operator.
  "On you" links to the inbox. _Noted 2026-11-27 (FBAL-M2):_ the two counts
  can overlap. Nothing yet links a session to the milestone it works on, so
  a ready milestone that a running session is working on is counted in both
  ([Balance-Model.md → Backlog supply `B`](Balance-Model.md#backlog-supply-b)).
  Read running plus ready as an upper bound of the distinct work, not as a
  sum of separate items. When the server has no source of ready work,
  `fleet.work.ready` is `null` and the row says ready work is not known, not
  zero.

### Remedies

The two highest-ranked open [remedies](Remedies.md#ranking), each one line with
one action. An action that needs no money and no decision (opening the inbox,
starting a planning session the operator configured as automatic) runs from
the popup. Every other action opens the remedy's page in the app, where its
details, price and confirmation live. When no remedy is open, the section is
absent.

### Footer

Open Agent Harbor, Account limits, and Health
([Agent-Harbor-GUI.md → Health Page](../Agent-Harbor-GUI.md#health-page-proposed)).

## Data feed

_Amended 2026-11-24:_ the reads, their sources and the backend gaps are
listed once in [Fleet-Summary.md → Data sources and gaps](Fleet-Summary.md#data-sources-and-gaps);
the rules below (local daemon only, subscribe while open, never wake the
daemon) still govern the popup.

- The daemon serves the balance on its local loopback API, as it does for the
  tray: `GET /api/v1/fleet/balance` and its `balance` SSE event. It aggregates
  the connected servers the same way it aggregates the token rollup
  ([Auto-Daemonization.md → Local scope vs. fleet scope](../Auto-Daemonization.md#local-scope-vs-fleet-scope-multi-server-aggregation)).
  With no server it computes the balance of this machine alone: compute from
  this host, inference from the local account store, backlog from the local
  workspaces.
  _Design choices, agent-upgrades 2026-12-07 (the operator may overrule):_
  - This host's compute stays `unknown` until a host-measures source exists
    (Fleet-Capacity.md Signal 1; FM8 of the Fleet and Campaign Manager plan).
  - The local workspaces are the daemon's registered workspaces: the backlog
    counts the ready work of each of them. Their checkout roots are recorded
    when `ah workspace enroll` runs inside a checkout (FBAL-M12, decided
    2026-12-09); until then the backlog with no server is `unknown`.
  - Aggregating the connected servers' balances is not built yet. FBAL-M10 of
    the Fleet Balance plan builds it.
- The routes are `account-limits` data endpoints (decided 2026-12-06), so the
  Background Process needs the GUI token to read them. It tags these requests
  as tray traffic ([Auto-Daemonization.md](../Auto-Daemonization.md)).
- The Background Process subscribes only while the popup is open. It keeps the
  last snapshot in memory, so the popup renders at once from it and then
  updates live. The header shows the snapshot's age when it is older than one
  sample interval.
- The Background Process talks only to the local daemon, never to a remote
  server, as the tray does.

### When the daemon is asleep

The Background Process never starts the daemon just to feed the tray
([Auto-Daemonization.md](../Auto-Daemonization.md) § _Tier 1 — the shortcut daemon_).
The popup follows the same rule. It shows the last snapshot with its age ("as of
2 h ago") and a **Wake Agent Harbor** button. With no snapshot at all, it shows
the button and the footer.

## Footprint

The popup's window is created on first open and destroyed after
`AH_BACKGROUND_POPUP_KEEP_SECS` (default 300) hidden, so the Background
Process's resident memory stays within its budget when the popup is not used
([Slint-Tier1-Launcher-PRD.md → Testing and Acceptance Strategy](../Slint-Tier1-Launcher-PRD.md#testing-and-acceptance-strategy)).

## Accessibility

- Every bar exposes its value as text in the accessibility tree ("Inference:
  22 sessions; Compute: 14; Backlog: 6, limiting"). _Amended 2026-11-24:_ the
  four factor rows do, operator included, and the square carries the name
  [Fleet-Summary.md → Accessibility](Fleet-Summary.md#accessibility) gives
  it.
- Tab moves through the rows and actions in visual order. Enter activates.
  Esc closes.
- State is never conveyed by colour alone. The binding bar is also named in
  the headline, and perishable surplus carries a warning glyph.

## Other surfaces

_Amended 2026-11-24:_ the WebUI's fleet pulse strip (the left sidebar's top
row) and its fleet dialog present the same summary
([Fleet-Summary.md → WebUI presentation](Fleet-Summary.md#webui-presentation)).

The WebUI capacity panel
([Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces)) shows the same
balance bars for every pool, the balance history chart, and every open remedy.
The popup links there for detail. Both read the same REST resource, so they
never disagree.

## Testing Strategy

- **Rendering.** Slint screenshot tests of the popup from fixture snapshots,
  covering each state (each resource binding, two binding, balanced, unknown),
  perishable surplus, no remedies, a stale snapshot and the daemon asleep, in
  both themes. Captures are added to the visual gallery for review with
  [Visual-Design-Iteration.md](../../ah-lib/guides/Visual-Design-Iteration.md).
  _Amended 2026-11-25 (proposed):_ the fixtures are
  `fixtures/fleet-balance/` (`scenarios.json` names each case, its snapshot,
  its remedies and its render time), shared with the daemon's contract test.
- **Opening.** On Linux, a test StatusNotifierItem host sends `Activate` and
  `ContextMenu` and asserts popup and menu respectively. The menu's **Fleet
  overview…** item opens the popup. macOS and Windows activation are checked by
  the desktop automation harness ([Computer-Use.md](../Computer-Use/Computer-Use.md)).
- **Feed.** A test daemon serving scripted `balance` events updates the open
  popup without reopening it. Closing the popup ends the subscription. With the
  daemon stopped, no process start is observed.
- **Accessibility.** The accessibility tree carries the bar values and the
  headline for every fixture state.
- _Amended 2026-11-24:_ **Balance square.** Fixture snapshots with the
  operator binding (present and away), balanced, and three binding factors
  render the square's documented corners in both themes.
