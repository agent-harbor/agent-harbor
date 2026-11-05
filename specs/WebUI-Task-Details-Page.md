# WebUI Task Details Page: Operator Design Requirements

> **Status:** Operator decisions of 2026-11-05, ☐ not yet implemented.
> Milestone ledger: [`2026-11-05-WebUI-Task-Details-Page.milestones.org`](../milestones/2026-11-05-WebUI-Task-Details-Page.milestones.org).
> Parent spec: [WebUI-PRD.md § Operator Design Decisions](WebUI-PRD.md#operator-design-decisions-2026-11-05).

The operator uses the hub WebUI on the real fleet and judged the task details
page "very user-unfriendly". This spec turns their feedback into numbered
requirements (`TDP-AREQ1` to `TDP-AREQ11`), each with a design and an observable
check, so a reviewer can tell from a test whether it holds. The quoted words
are the operator's, verbatim. The Storybook design the operator made in April
2026 (`Pages.stories.tsx` `TaskDetailsPage` at `c82ebc612f1`, plus the
`SessionBreadcrumbs`, `HeroCard`, `InstructionsCard` and
`SessionTimelineScrubber` stories) is the **reference design**.

Ownership boundaries: the dashboard listing of direct sessions, sign-in and the
terminal sizing rule belong to the terminal work. The inbox selector and the
Prev/Next strip belong to the inbox work. This spec states only what it needs
from them (TDP-AREQ1).

## Header model (shared by TDP-AREQ2, 5, 6, 8)

One header row, left to right:

| Slot | Content                                                          | Source                           |
| ---- | ---------------------------------------------------------------- | -------------------------------- |
| 1    | Left sidebar toggle                                              | `TaskDetailsSidebarToggleButton` |
| 2    | Hamburger menu (`HamburgerMenu`)                                 | nav registry                     |
| 3    | Priority light (`PriorityLight`)                                 | `task.priority`                  |
| 4    | `SessionBreadcrumbs`: task title, fork name, progress, live pill | existing                         |
| 5    | Status chips (prevented halts, recorded changes)                 | existing `TaskHealthChips`       |
| 6    | Inbox indicator, search                                          | existing                         |
| 7    | Right sidebar toggle                                             | `TaskDetailsSidebarToggleButton` |

The app layout (`routes/(app).tsx`) renders the global `Navbar` on every route
except the task details route, which supplies the row above. The row is a
single flex line: slot 4 is the only `flex-1 min-w-0` element and truncates
first; slots 5 to 7 keep their natural width and never paint over slot 4.

### TDP-AREQ1: Next is a visibility swap

☐ Planned.

The page keeps the next inbox item rendered off-screen, so that choosing Next
only changes which item is visible.

- _Rationale:_ the operator: "The UI should perform some pre-loading and
  off-screen rendering, so when I click the Next button, this is an immediate
  change (just something in the DOM gets hidden and another thing gets
  unhidden)."
- _Design:_ a `WarmItemCache` view model (`viewmodel/warm-item-cache-vm.ts`)
  holds at most three entries keyed by session id: shown, next, previous. The
  next key comes from the selector's answer; the cache never decides order. An
  entry owns the item's page data, a terminal follower in watch-only mode and
  its latest snapshot. The route renders every entry; non-shown entries get
  `hidden`, `inert` and `aria-hidden="true"`. Showing an entry flips those
  attributes and upgrades its terminal follower to interactive. A warm entry
  forwards no keystrokes, cannot submit its question form and records no seen
  mark. When the selector re-ranks, the entry that is no longer next is
  evicted and its follower closed; the new next warms. An entry attaches its
  terminal without sending a resize (the terminal sizing rule stands).
- _Observed:_ a component test drives the cache with a fake selector and
  asserts the DOM (one visible, the others `hidden`+`inert`), that keystrokes
  to a warm terminal are dropped and that eviction closes the follower. A
  Playwright test against an isolated hub clicks Next with the network blocked
  after warm-up and asserts the new item is visible within one animation frame
  and no request is issued on the click path.

### TDP-AREQ2: One top bar, one breadcrumb

☐ Planned.

The task details page shows one header row (see Header model) and exactly one
breadcrumb trail.

- _Rationale:_ the operator: "The top-bar design doesn't match the spec IMO. It
  has two redundant breadcrumbs."
- _Design:_ `(app).tsx` skips `Navbar` when the route is `/tasks/:id`
  (a `hideNavbar` route handle, so other routes are unaffected). The task route
  stops writing `workspace / task` crumbs into the `BreadcrumbContext`.
  `SessionBreadcrumbs` loses its workspace segment on this route
  (`showWorkspace={false}`); the Dashboard entry of the hamburger menu is the
  way back.
- _Observed:_ a Playwright test on the task route counts `nav[aria-label=Breadcrumb]`
  (exactly one), `header` landmarks with the product label (zero) and
  `[data-testid=task-details-header]` (one), and asserts the workspace name
  appears at most once on the page.

### TDP-AREQ3: The Storybook design is the page's reference

☐ Planned.

The live page follows the reference design, and each departure is either
removed or recorded as a decision in the PRD.

- _Rationale:_ the operator asked to see whether the design they made in
  Storybook is still there, and to treat it as the reference.
- _Design:_ the Storybook `TaskDetailsPage` story and the live route render the
  same header row from the same components (`TaskDetailsHeader` extracted from
  the route and used by both). The PRD's departures table is kept in step.
- _Observed:_ a Playwright test opens the story `pages--task-details-page` and
  the live route against the mock server and asserts the same ordered list of
  header `data-testid` slots on both.

### TDP-AREQ4: No Instructions Card under the terminal

☐ Planned.

In the Terminal view the Instructions Card is not rendered.

- _Rationale:_ the operator: "When the terminal is displayed, the agent
  instructions card at the bottom of the screen doesn't need to be displayed
  because the native TUI of the third party agent has its own input box."
- _Design:_ the route wraps its bottom `InstructionsCard` in
  `<Show when={centerView() !== 'terminal'}>`; the terminal panel takes the
  freed height (`flex-1`). Switching back to Activity restores the card with
  its draft text intact (the card stays mounted-by-state, not remounted, so a
  half-typed instruction survives a tab switch).
- _Observed:_ a component test switches the center view and asserts the card
  test id is absent in Terminal and present with the same draft in Activity.
  A Playwright test checks the terminal element's bottom edge reaches the
  footer edge.

### TDP-AREQ5: Priority is a light with a menu in the top bar

☐ Planned.

The priority row is removed; a priority light before the task title shows the
level and opens a menu to change it.

- _Rationale:_ the operator: "The row that is used to specify the priority is
  not needed. The priority can be visualized as some kind of light indicator
  (with multiple upward pointing chevrons) to indicate the priority. Clicking
  on it brings a menu to set the priority. This can be just in front of the
  task name in the top bar."
- _Design:_ `PriorityLight` takes `priority` (`low | normal | high | urgent`)
  and `onChange`. A pure function `priorityLight(level)` returns lit chevron
  count (`normal` 0 lit with a dim base mark, `low` 1 dim, `high` 2, `urgent` 3) and the tone, reusing the inbox chip tones. The button has
  `aria-haspopup="menu"`, `aria-label="Priority: <level>"`; the menu has one
  `menuitemradio` per level, the current one `aria-checked`. Choosing calls the
  existing priority API and updates optimistically, reverting on error with the
  failure shown in the menu. `InboxItemStrip` stops rendering the priority
  chip (warmth and the explanation line stay).
- _Observed:_ a unit test of `priorityLight`; a component test for the menu
  roles, keyboard (arrows, Enter, Escape) and the API call; a Playwright test
  that the old row is gone and a change persists after reload.

### TDP-AREQ6: Portal and Account limits take no top-bar space

☐ Planned.

Neither link is in the top bar.

- _Rationale:_ the operator: "The Portal and Account limits links should not
  take space in the top bar."
- _Design:_ they are entries of the hamburger menu (TDP-AREQ8). On routes that
  still render the global `Navbar` (dashboard and others) the same links move
  out of it into the same menu, so the rule holds app-wide.
- _Observed:_ a component test renders `Navbar` and the task header and asserts
  no element named "Portal" or "Account limits" outside the opened menu.

### TDP-AREQ7: The session timeline explains itself

☐ Planned.

A person who has never used the scrubber can learn from the page what it shows,
what a click does and what "fork from here" means.

- _Rationale:_ the operator: it is "an interesting control, but I don't fully
  get it. What does it show exactly?"
- _Design:_ `SessionTimelineScrubber` gets (a) a visible title "Session
  moments" with an info button opening `TimelineLegend`, (b) the legend inline
  while the timeline has no moments, and (c) a tooltip on every mark.
  Legend text, fixed by this spec so tests can assert it:
  - _What this is:_ "The moments recorded in this session, oldest on the left."
  - _prompt:_ "You or a manager instructed the agent."
  - _turn end:_ "The agent finished a turn and is waiting."
  - _question:_ "The agent asked for input."
  - _snapshot:_ "A copy of the project files was saved here."
  - _Click:_ "Shows the agent's screen and the files as they were at that
    moment. Read-only; use Back to live to return."
  - _Create branch_ (the fork action; the timeline button is labelled
    "Create branch (fork from here)"): "Starts a new session from that moment's files and
    conversation, with a new instruction. The original session is untouched."
    Mark tooltips read "<kind> at <time>. Click to see the agent's screen then."
    Marks stay keyboard focusable; the legend is reachable by keyboard and
    closes on Escape.
- _Observed:_ a component test asserts the legend strings, a tooltip per mark
  kind and the empty-state legend; a Playwright test opens the legend, clicks a
  mark and sees the read-only banner.

### TDP-AREQ8: The brand label is a hamburger menu of every destination

☐ Planned.

The logo and "Agent Harbor" label are replaced by a hamburger button whose menu
lists every navigation destination.

- _Rationale:_ the operator: "The 'Agent Harbor' label in the top bar can just
  be hamburger menu where everything is discoverable."
- _Design:_ `HamburgerMenu` renders a button (`aria-label="Menu"`,
  `aria-expanded`) and a panel with sections: Dashboard; Portal (every section
  of `getHomePortalNavSections()`, which already follows the deployment's
  capabilities), with Account limits among the pinned items
  (`getHomePinnedPortalNavItems()`); Analytics; Org & Heartbeat; Settings.
  Items are links (`role="menuitem"`), the active route is marked
  `aria-current="page"`. Enter/Space/ArrowDown open it, arrows move, Home/End
  jump, Escape closes and returns focus to the button, a click outside closes
  it. A destination added to the nav registry appears with no change to the
  header. The dashboard's `Navbar` uses the same component in place of its
  label.
- _Observed:_ a component test asserts every registry destination is a menu
  link and the keyboard contract; a Playwright test opens it on the task page
  and navigates to Account limits.

### TDP-AREQ9: Header controls never overlap

☐ Planned.

No header control paints over the breadcrumb or another control, at any width
from 360 px up.

- _Rationale:_ the operator reported that in the Storybook Pages task-details
  story "the top bar's status chips overlap the breadcrumb text."
- _Design:_ the header is one flex row (Header model). Slot 4 has `min-w-0`
  and truncates; the status chips (slot 5) are `flex-none` and collapse to
  icon-only below `lg`, and wrap under the breadcrumb below `sm`. No absolute
  positioning in the row.
- _Observed:_ a Playwright test opens both the Pages story and the live route
  at widths 360, 768, 1280 and 1920, collects `getBoundingClientRect` of every
  direct header child and the breadcrumb text node, and asserts pairwise
  non-intersection. It fails before the fix on the story and passes after.

### TDP-AREQ10: Opening a sidebar resizes the terminal and hides none of it

☐ Planned.

When the left or right sidebar opens or closes while the Terminal view is
shown, the terminal pane is resized to the space that remains. No part of the
terminal grid is clipped, covered or scrolled out of view.

- _Rationale:_ the operator: "When the sidebar in the task details page is
  activated, this should not hide any area of the terminal. It should resize it
  (the terminal takes the place of the agent activity column)."
- _Design:_ in the Terminal view the terminal pane takes exactly the place of
  the activity column (`task-details-activity-panel`); a sidebar toggle changes
  that column's width and the pane follows it (`min-w-0 flex-1`, no fixed or
  minimum width that could overflow). A `ResizeObserver` on the pane triggers
  the viewer's re-fit. The pane's pixel size changes, so under the fixed-font
  rule of the terminal sizing work the viewer's own cols x rows change with
  it; that rule (fixed monospace font, grid is the minimum over the active
  viewers) decides the grid, and this requirement only demands that the pane
  never be larger than its column and the grid never be larger than the pane.
  The agent's PTY is not resized by a sidebar toggle. The terminal work owns
  the grid computation; this spec owns the pane contract.
- _Observed:_ a Playwright test attaches a terminal to an isolated session
  with a known screen, toggles each sidebar and asserts after each toggle that
  the terminal's bounding box lies inside the activity column's box, that the
  xterm screen element's scroll width equals its client width, and that the
  first and last rows and columns of the screen text are still readable in the
  rendered buffer.

### TDP-AREQ11: Switching Activity and Terminal is a visibility swap

☐ Planned.

Both views stay mounted while the page is open on a session; switching shows
one and hides the other.

- _Rationale:_ the operator: "Switching between activity and terminal should
  also be instant (hide and show DOM elements instead of recreating them)."
  It is the same pattern as TDP-AREQ1.
- _Design:_ the Activity timeline and the Terminal panel are both children of
  the center column; the inactive one gets `hidden`, `inert` and
  `aria-hidden="true"` and nothing else. The terminal is mounted when the
  session first shows the Terminal view (or at page load for a session that
  starts there) and then keeps its xterm instance and its WebSocket for the
  life of the session page. The activity feed keeps its event stream and
  scroll position. While hidden the terminal stays attached and keeps writing
  output, so its buffer is current when shown. Pane size is re-fitted when it
  becomes visible (TDP-AREQ10). The Instructions Card follows TDP-AREQ4.
- _Observed:_ a component test mounts the center column, switches views three
  times and asserts that the same xterm instance object, the same socket
  object and the same timeline element survive, with one socket created in
  total. A Playwright test records WebSocket creations and DOM node identity
  of the terminal across toggles (zero new sockets, same node).

## Visual evidence

Each requirement lands with Storybook and live-page screenshots whose paths
are reported to the manager. The screenshots are not an assertion; the checks
above are.
