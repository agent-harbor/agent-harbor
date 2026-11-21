# WebUI Task Details Page: Operator Design Requirements

> **Status:** Operator decisions of 2026-11-05, ☐ not yet implemented.
> Milestone ledger: [`2026-11-05-WebUI-Task-Details-Page.milestones.org`](../milestones/2026-11-05-WebUI-Task-Details-Page.milestones.org).
> Parent spec: [WebUI-PRD.md § Operator Design Decisions](WebUI-PRD.md#operator-design-decisions-2026-11-05).

The operator uses the hub WebUI on the real fleet and judged the task details
page "very user-unfriendly". This spec turns their feedback into numbered
requirements (`TDP-AREQ1` to `TDP-AREQ16`), each with a design and an observable
check, so a reviewer can tell from a test whether it holds. The quoted words
are the operator's, verbatim. The Storybook design the operator made in April
2026 (`Pages.stories.tsx` `TaskDetailsPage` at `c82ebc612f1`, plus the
`SessionBreadcrumbs`, `HeroCard`, `InstructionsCard` and
`SessionTimelineScrubber` stories) is the **reference design**.

Ownership boundaries: the dashboard listing of direct sessions, sign-in and the
terminal sizing rule belong to the terminal work. The inbox selector and the
Prev/Next strip belong to the inbox work. This spec states only what it needs
from them (TDP-AREQ1).

## Header model (shared by TDP-AREQ2, 5, 6, 8, 9)

The header has two rows: one row of controls and, under it, a separate wrapping
row for secondary chips and actions. The row of controls, left to right:

| Slot | Content                                                          | Source                            |
| ---- | ---------------------------------------------------------------- | --------------------------------- |
| 1    | Left sidebar toggle                                              | `TaskDetailsSidebarToggleButton`  |
| 2    | Hamburger menu (`HamburgerMenu`)                                 | nav registry                      |
| 3    | Priority light (`TaskPriorityLight`)                             | inbox context, `task.priority`    |
| 4    | `SessionBreadcrumbs`: task title, fork name, progress, live pill | existing, with no workspace crumb |
| 5    | Inbox controls (Prev, bell, Next), semantic search               | `InboxNavigation`, existing       |
| 6    | Right sidebar toggle                                             | `TaskDetailsSidebarToggleButton`  |

The info row (`task-details-header-info`) holds the agent badge, the health
chips, the pending-feedback badge, the session and branch selectors, Share,
Open in IDE, export, the LLM traffic link and the status-row chips of [WebUI-PRD.md § WebUI parity with the status row](WebUI-PRD.md#webui-status-row-parity) (cost, spending rate, runway and context, each opening its popup). It is a separate wrapping row, so a chip can never be
painted over the breadcrumb, whatever the width.

☐ Amended (operator, 2026-11-18): "The starting point is a timeline event."
The starting-point, maintenance and image-cleanup chips are gone from the info
row and the status bar. A session that started from a starting point opens its
activity timeline (Rich Text) with a STARTED event, before its own events:
"Started from _starting point_ · build _commit_ _state_ · image _artifact_",
in the timeline's event-card style beside EDITED and RAN. Its expand control
shows what the chips' tooltips carried (the selection, the artifact, the
fallback reason, the build's repository, ref, message, commits and retries,
the image cleanup's counts). The build (branch maintenance) is raised on the
event only while it is in flight or failing, the image cleanup only while it
is pending or failed. The page reads `GET
/api/v1/starting-points/branch-maintenance/status` and `GET
/api/v1/starting-points/gc/status` once per such session, never polled, and
neither for a session that did not start from a starting point.

The app layout (`routes/(app).tsx`) renders the global `Navbar` on every route
except `/tasks/<id>`, which supplies the header above. The row of controls is a
single flex line: slot 4 is the only `flex-1 min-w-0` element and truncates
first; the other slots keep their natural width and never paint over slot 4.

### TDP-AREQ1: Next is a visibility swap

✓ Implemented (see the adoption table below for how each is checked).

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
  Two details the first slice settled. The inbox moves its own answers on
  before the route reaches the item Next opens (the item is neither next nor
  previous for a moment), so the inbox also names the item it is opening and the
  cache keeps that entry until the route arrives; otherwise the warm page would
  be dropped just before it is needed. The page of the item on screen is
  `active`: a warm page binds no window shortcut (Ctrl+M, Esc, the priority
  keys), makes no inbox "seen" mark and neither reads nor writes the URL's
  query. A warm page whose view is the terminal keeps its terminal attached as a
  follower (it draws what the agent prints, forwards no keystroke, takes no
  focus and reports no size), so switching to it is instant; showing it enables
  input on the same terminal and socket.
- _Observed:_ a component test drives the cache with a fake selector and
  asserts the DOM (one visible, the others `hidden`+`inert`), that keystrokes
  to a warm terminal are dropped and that eviction closes the follower. A
  Playwright test against an isolated hub clicks Next with the network blocked
  after warm-up and asserts the new item is visible within one animation frame
  and no request is issued on the click path.

- _Failure isolation_ (added 2026-11-06 after the operator's "Something went wrong /
  Stale read from <Show>." on the live hub): an error in one page never reaches
  the app's boundary. Each kept page sits in its own error boundary; the first
  failure builds the page again by itself (the viewer sees the loading shell),
  a second shows that page's "This page could not be shown" with **Try again**.
  The accessor of a non-keyed `<Show>` throws once its condition is false,
  and under a router transition a computation can read it in that window; the
  task page's accessor-style `<Show>` children therefore use `Present`
  (`components/common/Present`), whose accessor answers the last present value
  instead of throwing. The crash was not reproduced in jsdom or by webui-qa on
  the hub, so the guard is by construction, with tests of both parts.

### TDP-AREQ2: One top bar, one breadcrumb

✓ Implemented (see the adoption table below for how each is checked).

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

✓ Implemented (see the adoption table below for how each is checked).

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

✓ Implemented (see the adoption table below for how each is checked).

In the Terminal view the Instructions Card is not rendered.

☐ Amended (operator, 2026-11-19): the card keeps its bottom row in the
Terminal view. The operator: "The Rich Text / Terminal / LLM Traffic toggle
can be placed at the bottom of the instruction card. When I choose Terminal
or LLM traffic, the bottom row stays, but the rest of the instruction input
box disappears (the focus is moved to the terminal where its own input box
will receive my input)." The bottom row is, left to right: the view switch,
the spend indicator (its popup holds the choice of agents), flexible space,
the context indicator, and in Rich Text only the composer's buttons (attach
files, record a voice message, the launch options) and Go. The spend and
context indicators and their popups are the status row's chips (WPAR-AREQ1,
WPAR-AREQ2), moved here from the page status bar. The downloads moved to the
Share popup's Download section; the view switch has no line of its own.

`[status:proposed]` **Voice input and the read-back.** "Record a voice message" offers click-to-talk and hold-to-talk, and, when enabled in settings, always-on while the page is open (the modes of the retired Input Required Modal, [WebUI-PRD.md](WebUI-PRD.md), defined in [Voice Activation](Voice-Activation.md#activation-modes)). What is said goes through the speech pipeline with the page's visible identifiers as the ASR prompt ([Voice Transcription](Voice-Transcription.md)) and is never sent directly: the card shows the read-back ([Voice Read-Back](Voice-Read-Back.md)) in place of the composer's text, corrections marked and editable, with OK (Enter, or a spoken OK) and Cancel.

- **A session waiting for input, or running** (review narration): the read-back lists the feedback as numbered items, each anchored to what the user was looking at when it was said: a file and line range in the diff, a hunk, a spec section or a paragraph of the report. The anchors come from gaze context when the user enabled it ([Eye Tracking](Eye-Tracking.md)), else from the scroll position, the cursor and the selection, and the read-back says which. OK sends the items as one message; an anchored item is sent as `Regarding "<anchor>": <text>`, the form the review sidebar's Comment uses ([Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md), RS-AREQ11).
- **A new task, before Go** (spoken specification): the read-back is the corrected prompt and, where the launch options were spoken ("in agent-harbor on agents, with Claude"), the options it set. OK fills the composer and the launch options; Go still launches.

_Voice input and the read-back: approved 2026-11-21 by Zahary Karadjov._

Amended again the same day (operator, 2026-11-19): the views are labelled
"GUI", "TUI" and "RAW LLM". The spend and the context form one group in the
centre of the row, as rounded chips: `[ <model> | $<spent> <context pie> ]
[ N halts prevented ]`. The model opens the model dialog (the main session's
model: the models of its agent software, a live switch; another agent
software after a confirmation that the session is stopped and resumed and
some tool history may not carry over, Agent-Session-Supervision.md); the
spend opens the cost popup, which also lists the spend per model with the
sub-agents' (the choice of agents moved to the model dialog); the pie opens
the context popup and shows its figure as a tooltip. The halts prevented
(Prevented-Halts-Metric.md) leave the status bar for this group. A container
query on the card drops the halts chip below 680 px and the whole group below
540 px, so the row never wraps or clips (measured at 360, 480, 640 px and at
full width). The model catalog and switch routes are not served yet: in
production the dialog says so.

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
- _Questions:_ the Terminal is the default view of every coding session, a
  session that waits on a question included (decided 2026-11-05 by the manager:
  "keep Terminal as the default, questions included"). With the terminal
  displayed the agent's native TUI owns input, its own question menu or input
  box, so a question is answered in the terminal and the page makes no special
  case that opens on Activity for a waiting session. The structured question
  card lives in the Activity view and is there when the viewer chooses it. If the
  operator later wants waiting questions to open on Activity, it is a one-line
  change of the default in `centerViewFor` (`viewmodel/center-view-vm.ts`).
  _Observed:_ a Playwright test against a real daemon and a real session on a
  PTY: the page opens on the Terminal without a click, a stand-in agent asks its
  question in its TUI, the answer is typed into the terminal and the agent
  receives it, and the Instructions Card offers no second input.

### TDP-AREQ5: Priority is a light with a menu in the top bar

✓ Implemented (see the adoption table below for how each is checked).

The priority row is removed; a priority light before the task title shows the
level and opens a menu to change it.

- _Rationale:_ the operator: "The row that is used to specify the priority is
  not needed. The priority can be visualized as some kind of light indicator
  (with multiple upward pointing chevrons) to indicate the priority. Clicking
  on it brings a menu to set the priority. This can be just in front of the
  task name in the top bar."
- _Design:_ `PriorityLight` takes `priority` (`low | normal | high | urgent`)
  and `onChange`. A pure function `priorityLight(level)` returns the lit chevron
  count (three chevrons are always drawn; `urgent` lights three, `high` two,
  `normal` one, `low` none) and a tone with a glow. The button has
  `aria-haspopup="menu"`, `aria-label="Priority: <level>"`; the menu has one
  `menuitemradio` per level, the current one `aria-checked`. Choosing calls the
  existing priority API and updates optimistically, reverting on error with the
  failure shown in the menu. `InboxItemStrip` stops rendering the priority
  chip (warmth and the explanation line stay).
- _Observed:_ a unit test of `priorityLight`; a component test for the menu
  roles, keyboard (arrows, Enter, Escape) and the API call; a Playwright test
  that the old row is gone and a change persists after reload.

### TDP-AREQ6: Portal and Account limits take no top-bar space

✓ Implemented (see the adoption table below for how each is checked).

Neither link is in the top bar.

- _Rationale:_ the operator: "The Portal and Account limits links should not
  take space in the top bar."
- _Design:_ they are entries of the hamburger menu (TDP-AREQ8). On routes that
  still render the global `Navbar` (dashboard and others) the same links move
  out of it into the same menu, so the rule holds app-wide.
- _Observed:_ a component test renders `Navbar` and the task header and asserts
  no element named "Portal" or "Account limits" outside the opened menu.

### TDP-AREQ7: The session timeline is a discreet activity strip on the top bar

◐ Implemented except the live-page hover test and the feed anchors for the diff, summary and question links (milestone M4).

The session timeline is a thin strip forming the bottom edge of the top bar. It
shows, first, when the task was active and when it was idle; hovering it names
the nearest event and links to the thing it is about.

- _Rationale:_ the operator, first: "an interesting control, but I don't fully
  get it. What does it show exactly?", then, replacing the legend idea: "I
  think the timeline is interesting, but I think we can make it much more
  discreet by drawing it as the bottom layer of the top bar. The primary value
  for me is the fact that it can quickly show the moments this task was idle.
  Placing the mouse over the timeline can show a tooltip-like popup with the
  nearest event (where events are things like started sessions, compactions,
  commits, etc). These events can have clickable information that allows you to
  examine the respective item of interest."
- _Idle and active:_ the model is the one of
  [Session-Analytics.md § Session Activity Model](Session-Analytics.md#session-activity-model-idle-non-idle-turn):
  a session is idle when it waits for the user (a question, or a turn that
  ended), and a Manager continuation is never idle. The recorded stream has no
  explicit idle events yet, so until the server sends `idleSpans` with the
  timeline, the view model derives spans from what exists: an open feedback
  request until it is answered, and the gap from a turn end to the next prompt.
  Derived spans are marked "approximate" in the popup. When the server sends
  `idleSpans` they win and the mark goes away.
- _Design:_ `ActivityStrip` (replacing the body of `SessionTimelineScrubber`;
  the pure logic is `viewmodel/activity-strip-vm.ts`) is a 6 px strip along the
  bottom border of the header row, 16 px tall on hover for hit-testing. The
  strip is one bar over the session's span (start to end, or to now while
  running): active time is a solid cyan fill, idle time a hatched dim fill, a
  span outside any session a gap. Events are small ticks above the bar, only
  where they fit; the strip never carries text. The strip is hidden for a
  session with no recorded moments and no span, so a new task shows no empty
  bar. The 1-px structure of the old timeline (title row, 56 px tall bar)
  goes away; the viewing position stays as a bright marker.
- _Nearest event:_ `nearestEvent(events, tMs)` returns the event whose time is
  closest to the pointer's time, ties to the earlier, and none when the pointer
  is further than 24 px of strip width from every event. Events:
  `session_started`, `session_ended`, `compaction`, `commit`, `question`,
  `sub_agent_started`, `turn_end`, `moment` (a recorded point). Each has a
  time, a label and zero or more **links**.
- _Popup:_ hovering or keyboard-focusing the strip opens a popup anchored at
  the pointer with the event's label, time and relative time, the
  active/idle state at that instant ("Idle for 12 min: waiting for your
  answer") and its links: a commit links to its diff in the files panel, a
  recorded moment links to the agent's screen then (**click-to-seek**, read-only,
  with the "Read-only snapshot" banner), a compaction to its summary, a session
  or sub-agent to that session, a question to its card. A moment with a
  filesystem snapshot also offers **Create Branch** in the popup (the action
  that starts a new session from that moment's files and conversation with a
  new instruction; the popup says so in one line). Left and Right arrow keys
  step between events when the strip is focused; Enter opens the first link;
  Escape closes the popup. The popup stays open while the pointer moves into
  it.
- _Observed:_ unit tests of `activity-strip-vm` for idle spans from fixture
  data (feedback interval, turn end to prompt, `idleSpans` precedence,
  Manager continuation not idle), `nearestEvent` (ties, outside reach, empty),
  and link building per event kind; a component test for the popup's links,
  Create Branch on snapshot moments only, and the keyboard contract; Storybook
  stories for a mostly idle, a mostly active, an empty and a running session; a
  Playwright test that hovers the strip on the live page, sees the popup and
  follows a link.

### TDP-AREQ8: The brand label is a hamburger menu of every destination

✓ Implemented (see the adoption table below for how each is checked).

The logo and "Agent Harbor" label are replaced by a hamburger button whose menu
lists every navigation destination.

- _Rationale:_ the operator: "The 'Agent Harbor' label in the top bar can just
  be hamburger menu where everything is discoverable."
- _Design:_ `HamburgerMenu` renders a button (`aria-label="Menu"`,
  `aria-expanded`) and a panel with sections: Dashboard; Portal (every section
  of `getHomePortalNavSections()`, which already follows the deployment's
  capabilities), with Account limits among the pinned items
  (`getHomePinnedPortalNavItems()`); Analytics; Org & Heartbeat; Settings.
  Items are ordinary links in a disclosure navigation (the `PortalMenu` pattern, so a browser can open one in a new tab), the active route is marked
  `aria-current="page"`. Enter/Space/ArrowDown open it, arrows move, Home/End
  jump, Escape closes and returns focus to the button, a click outside closes
  it. A destination added to the nav registry appears with no change to the
  header. The dashboard's `Navbar` uses the same component in place of its
  label.
- _Observed:_ a component test asserts every registry destination is a menu
  link and the keyboard contract; a Playwright test opens it on the task page
  and navigates to Account limits.

### TDP-AREQ9: Header controls never overlap

✓ Implemented (see the adoption table below for how each is checked).

No header control paints over the breadcrumb or another control, at any width
from 360 px up.

- _Rationale:_ the operator reported that in the Storybook Pages task-details
  story "the top bar's status chips overlap the breadcrumb text."
- _Design:_ the header has a row of controls and a separate info row (Header
  model). Slot 4 of the first row has `min-w-0` and truncates; every chip lives
  in the info row, which wraps, so none can overlap the breadcrumb. No absolute
  positioning in either row.
- _Observed:_ a Playwright test opens both the Pages story and the live route
  at widths 360, 768, 1280 and 1920, collects `getBoundingClientRect` of every
  direct header child and the breadcrumb text node, and asserts pairwise
  non-intersection. It fails before the fix on the story and passes after.

### TDP-AREQ10: Opening a sidebar resizes the terminal and hides none of it

✓ Implemented (see the adoption table below for how each is checked).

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
  The font is fixed at 13 px and the browser never scales it (operator,
  2026-11-05: "the browser should not scale the font. The browser should
  compute effective size by keeping the fonts at a fixed size, like a real
  terminal"). On every resize of the pane the panel counts the whole cells the
  pane's content box holds (`viewerGridForPane` in `lib/terminal-layout.ts`) and
  reports them as this viewer's size through `onViewerSize`, which the page
  ViewModel exposes as `terminalViewerSize`. A pane with no size (hidden, a warm
  page) reports nothing. The terminal work's rule sizes the agent's PTY as the
  minimum over the active viewers; this page never sends a resize for a sidebar
  toggle. The same grid goes to the server as this viewer's report on the
  terminal socket (`{"type":"viewer","cols","rows","active"}`,
  [WebUI-Terminal-Size.md](WebUI-Terminal-Size.md) TSIZE-AREQ2); a warm page's
  terminal reports itself inactive, so it never sizes the PTY. The pane declares no minimum width: the old minimum, the grid's
  natural width, pushed the pane past its column when a sidebar opened and hid
  its right part. The agent's PTY is not resized by a sidebar toggle. The terminal work owns
  the grid computation; this spec owns the pane contract.
- _Observed:_ a Playwright test attaches a terminal to an isolated session
  with a known screen, toggles each sidebar and asserts after each toggle that
  the terminal's bounding box lies inside the activity column's box, that the
  xterm screen element's scroll width equals its client width, and that the
  first and last rows and columns of the screen text are still readable in the
  rendered buffer.

### TDP-AREQ11: Switching Activity and Terminal is a visibility swap

✓ Implemented (see the adoption table below for how each is checked).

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

### TDP-AREQ12: The sessions sidebar never silently empties

✓ Implemented (see the adoption table below for how each is checked).

The sidebar that lists the sessions keeps the last good list when a refresh
fails, and says the list is stale.

- _Rationale:_ the operator: "After I clicked many times on the Next button,
  eventually the sidebar that lists the active sessions got empty (it displayed
  the single current session perhaps)... It did recover now, which is a bit
  weird too."
- _Design:_ the list is read through one resource whose state is `{ items,
status }`, where `status` is `fresh`, `refreshing` or `stale(reason)`. A
  response that is not a success (401, 403, 429, a step-up challenge such as
  "Confirm it is you to keep reading your history", a network error or a
  timeout) never replaces `items`: the previous list stays, `status` becomes
  `stale` with the reason, and the sidebar shows a one-line notice with a Retry
  button (for a 429, the retry-after time; for a step-up challenge, a link that
  starts the confirmation). A successful response replaces the items. Only a
  successful response with no sessions renders the empty state. Rapid Next
  presses never start more than one list read at a time; later requests
  coalesce into one trailing read. The currently focused session is always
  shown in the list even when it is missing from the response (it is added, and
  marked "not in list yet"), so the list is never empty while a session is
  open.
- _Observed:_ a unit test of the list state machine over the response kinds
  (success, empty success, 401, 403, 429 with retry-after, step-up, network
  error) asserting `items` survives every failure; a component test that the
  stale notice and Retry render; a Playwright test that presses Next 50 times
  rapidly, with the list endpoint failing intermittently, and asserts the list
  is never empty and never shorter than the last good list.

### TDP-AREQ13: The highlighted session is the focused session

✓ Implemented (see the adoption table below for how each is checked).

The sidebar's highlight, the header and the URL always name the same session,
through Next, Prev, back and forward and direct links.

- _Rationale:_ the operator: the sidebar "was not accurately tracking the
  focused session."
- _Design:_ the focused session id has one source, the route parameter. The
  sidebar highlight, the breadcrumb and the warm-item cache (TDP-AREQ1) derive
  from it; Next and Prev navigate (changing the URL), they do not set a
  parallel selection. A selection kept elsewhere (`selectedSessionId`) is
  removed or becomes a function of the route. When the focused session is not
  in the list, the list scrolls to the highlighted row once it appears, and
  until then the pinned row of TDP-AREQ12 carries the highlight.
- _Observed:_ a component test that changing the route parameter moves the
  highlight with no other input and that a stale selection signal cannot
  override it; a Playwright test that after each of 50 rapid Next presses the
  highlighted row's session id equals the URL's, and that browser Back and
  Forward keep them equal.

### TDP-AREQ14: Next is a client-side route change

✓ Implemented (see the adoption table below for how each is checked).

Moving from one task page to another (Next, Prev, a sidebar click, a link) is a
router navigation. It never reloads the document, and it keeps the app-level
stores, above all the sessions list, alive.

- _Rationale:_ a read-only repro on the real hub (2026-11-05) of the
  operator's "sidebar empties after many Next": 40 presses caused 58 main-frame
  page loads; every press re-fetched the whole bootstrap and restarted the
  sidebar from one item; 34 of 58 list reads were aborted by the next
  navigation, so the list filled only when the presses stopped. The cause is
  `InboxContext.go`, which calls `window.location.assign` between two task
  pages because the task-details page, reused across two sessions, kept the
  first session's resources through the router's transition. That is a defect
  of the page, and the reload is a workaround for it.
- _Design:_ the task-details page is keyed on the route's session id: the
  per-session subtree (resources, terminal, timeline, drafts) is created anew
  for each id, and the sidebar and the sessions-list store sit above that key
  so they survive. With that, `InboxContext.go` uses `navigate(path)` in every
  case and the `window.location.assign` branch is removed. A navigation
  cancels only the per-session requests of the page it leaves. The sessions
  list is a single app-level store (TDP-AREQ12) seeded from memory, so the
  sidebar paints the full list on the first frame of the new page.
  Coordination: the Prev/Next strip and `InboxContext` belong to the inbox
  work; the change there is the removal of that one branch, agreed with its
  owner and landed after this page change.
- _Observed:_ a component test mounts the page under a router, navigates
  between two sessions with unrelated data and asserts the second session's
  data is shown and the first's is gone (the failure the reload worked around);
  a Playwright test presses Next 40 times and asserts exactly one main-frame
  navigation in total, no aborted list read caused by navigation, and the full
  list in the sidebar on the first frame after each press.

_The page never waits on the session list._ A standalone session route reads
the session list only to draw the session's descendants (the session selector
and the leaf to focus). That read is not on the path to the first render: the
page renders from `GET /sessions/{id}` alone, and the list fills the
descendants in when it returns. On macOS the 200-session list took 9.4 s
(the daemon ran `ps` once per session; fixed daemon-side) while the session
arrived in 0.2 s, and the page showed nothing meanwhile. Observed: a component
test holds the list read open and asserts the header is on screen, then
releases it and asserts the page did not blank; a second test clicks the page
before releasing a list that has a descendant and asserts the descendant is
never read. When the session has
descendants, the late list moves focus to the leaf, as it always did, but now
behind the page that is already shown, and only if the operator has not acted
yet. Once they have clicked, pressed a key, scrolled, set a branch point,
started a timeline seek or chosen a session, focus stays on the session they
are looking at and nothing they did is reset; the late list still fills the
selector in. The choice lasts for that route id. A refetch of the task's sessions keeps
the graph already drawn while the list is read again.

### TDP-AREQ15: No infinite animation runs while the terminal is shown

☐ Planned (the page's own animations are stopped; the terminal cursor is the
terminal panel's).

While the Terminal view is shown, nothing on the task page runs an infinite CSS
animation, so a typed key is echoed in the DOM without waiting for the next
60 Hz frame.

- _Rationale:_ operator request R26: "I can feel a slight lag when interacting
  with the terminal in the WebUI." The profile in
  [the latency issue](../issues/2026-11-05-webui-terminal-keystroke-to-echo-latency.org)
  shows the server path takes under 1 ms and the page adds about 25 to 30 ms:
  while any infinite CSS animation runs, Chromium delivers the WebSocket
  message and runs xterm's render on the next frame. Keydown to DOM is 26.4 ms
  at p50 with the animations and 2.1 ms with them off. Three animations
  matter, and only all three removed fixes it: the active-status dot
  (`animate-pulse`), the cyan ring beside it (`animate-ping`), and the xterm
  cursor blink (`xterm-cursor-blink`).
- _Design:_ the page root carries `data-center-view` (`activity` or
  `terminal`). One rule in `app.css` sets `animation: none` for
  `.animate-pulse`, `.animate-ping` and `.animate-bounce` under
  `[data-center-view='terminal']`, so every such animation in the page,
  including those of components added later, stops with no per-component code;
  the Activity view keeps them. The cursor blink belongs to the terminal panel
  (`cursorBlink` in `TerminalPanel.tsx`): it must be static, or confined so it
  does not share the terminal's paint, and that change is the terminal work's.
  A new infinite animation anywhere in the task page needs the same scoping.
  The rule moves with the page into the shared View (WTA-AREQ8) and applies to
  the Storybook story too.
- _Observed:_ a unit test reads the real stylesheet for the scoped rule and a
  route test checks the attribute follows the view. The latency itself is
  measured by `bench_webui_terminal_latency_hub` in
  `webui/e2e-tests/webui-term/bench_webui_terminal_latency.spec.ts` with
  `TERMINAL_LATENCY_P95_BUDGET_MS=15`: the keydown-to-DOM p95 must stay under
  15 ms. The bench needs a built `ah`, Chromium and a hub, so it runs in the
  terminal work's bench job, not in the unit suite.

### TDP-AREQ16: Switching the center view leaves the sidebars alone

☐ Planned (operator decision of 2026-11-06).

The operator: "Switching between 'Activity' and 'Terminal' doesn't preserve the
state of the changes sidebar. I'm switching just the central column, so the
sidebar should stay in its current state."

Switching Activity and Terminal changes the center column and nothing else. The
sidebars (the changes/files panel and the task list) keep their open or closed
state, their width, the selected file, the open read-only file and the scroll
position of their lists across the switch. The state lives in the page
ViewModel, and the switch does not write to it. Nothing the sidebars show is
fetched again by a switch.

- _Supersedes:_ the 2026-11-04 amendment of [WebUI-PRD.md](WebUI-PRD.md) ("View
  switch") and TDP-AREQ11's silence on sidebars, which let Terminal collapse the
  files sidebar to widen the center column and restore it on the way back. That
  collapse is removed. The terminal pane follows its column at the fixed font
  (TDP-AREQ10), so a narrow column letterboxes or scrolls the grid and does not
  close the sidebar.
- _Design:_ `applyCenterView` changes `centerView` only. The files visibility
  it saved and restored (`filesVisibleBeforeTerminal`) and its
  `setFilesVisible` calls go. The sidebar panel is still unmounted when hidden
  (the shared shell's `Show`), which is a deliberate toggle by the viewer and
  not a side effect of the switch.
- _Observed:_ a page ViewModel test
  (`task-details-sidebar-state.test.tsx`) opens a read-only file in the files
  sidebar, switches to Terminal, back to Activity and to Terminal again, and
  asserts that the files panel is still visible and the opened file is the same
  object. A second test counts the API calls the switches make, after checking
  that the recorder saw the page's own loading calls, and expects none except
  the terminal socket URL. A route test (`task-details-terminal-switch.test.tsx`)
  checks that the files panel is still in the DOM after the switch to Terminal.
  A Playwright test through the UI on the hub is planned and not yet written
  (milestone M2 in
  [`2026-11-06-WebUI-Task-Page-Perf.milestones.org`](../milestones/2026-11-06-WebUI-Task-Page-Perf.milestones.org)).

### TDP-AREQ17: A Manager conversation is a chat with the changes sidebar

Decided (operator, 2026-11-18: "The UI I imagine is mostly a chat window with
the sidebar being cleverly managed by the system"). The page of a Manager
conversation is this page in the **Activity** view, as a chat: the
conversation's turns, oldest first, whichever session served each (the
conversation's own session during a back-and-forth, a fresh fork after it went
quiet; [Manager-Agent.md → FM-AREQ47](Manager-Agent.md#fm-areq47-a-continued-conversation-starts-from-the-fresh-journal-and-is-told-where-its-history-is)),
with the Instructions Card at the bottom and no model or repository selector
([WebUI-PRD.md → WHOME-AREQ4](WebUI-PRD.md#whome-areq4-the-input-names-no-model-or-repository-settings-open-the-advanced-launch-task-dialog)).
The left sidebar is the home tree (WHOME-AREQ2) and the right sidebar is the
changes sidebar in the Manager-conversation scope
([Task-Details-Review-Sidebar.md → RS-AREQ10](Task-Details-Review-Sidebar.md#rs-areq10-the-scope-follows-the-page-branches-for-the-manager-milestones-or-commits-for-a-branch)).
The **Terminal** view is offered for the fork serving the current turn, and the
Manager visualizer ([Manager-Agent.md → The Manager visualizer](Manager-Agent.md#the-manager-visualizer))
for all live forks. A session working in a branch keeps this page as specified
above, with the changes sidebar in its branch scope.

- _Observed by:_ a story and view-model test of the conversation page (turns
  from two forks shown as one chat; the changes sidebar in conversation scope),
  and FM18's Playwright test.

## The contraction record

A session started from a named starting point shows its **contraction record** in a **Contraction** card right after the STARTED event at the top of the activity timeline. The page reads it once per focused session from the admitted contract (`GET /api/v1/sessions/{id}/execution-contract`, `contract.contraction`; [Named Starting Points](Named-Starting-Points.md) § "A contracted session (NSP4)"), never polls it, and does not wait on it. The card names the starting point, its cache mode and the remaining repositories, and lists each removed repository with why it was removed, in the canonical words of the record (`removed <repository>: <reason>`, the reason being admission's `removalReasons[repository]`, else the record's `reason`); a session over the full selection reads "full selection: nothing removed". The removed and rebuilt artifacts are behind the card's expand control. A session without a contract (`404`), or without a contraction, shows no card. Covered by `webui/e2e-tests/tests/nsp5-task-details-contraction.spec.ts`.

## Re-evaluation against the story design (2026-11-05)

The operator prefers the Storybook page designs and asked that the page View
and ViewModel be shared by production and Storybook
([WebUI-Testing-Architecture.md § Page Views and ViewModels](WebUI-Testing-Architecture.md#page-views-and-viewmodels),
WTA-AREQ3 to WTA-AREQ9). What the `Pages/TaskDetailsPage` story already shows,
checked in `stories/Pages.stories.tsx` on 2026-11-05:

| Requirement                                         | In the story on 2026-11-05          | Status on 2026-11-06                                                                                                                                                                                                                                                          |
| --------------------------------------------------- | ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TDP-AREQ1 instant Next                              | No inbox strip or Next              | **Closed.** Warm pages, hidden and inert, mounted beside the page on screen; passes in a real browser (one frame, no request, same element). The warm terminal follows and takes input when shown                                                                             |
| TDP-AREQ2 one top bar                               | One header row                      | **Closed.** One control row and one info row, one breadcrumb, no global navbar on the page                                                                                                                                                                                    |
| TDP-AREQ3 story is the reference                    | It is the reference                 | **Closed.** The story renders the production View; a parity test fails if they differ                                                                                                                                                                                         |
| TDP-AREQ4 no card under the terminal                | No terminal                         | **Closed.** The card is hidden and inert in Terminal and back in Activity, a question is answered in the terminal, and the terminal's bottom edge is the footer's top edge (real daemon)                                                                                      |
| TDP-AREQ5 priority light                            | No priority control                 | **Closed.** The light, its menu and the keys 1 to 4 are in the shared header                                                                                                                                                                                                  |
| TDP-AREQ6, 8 menu                                   | No hamburger                        | **Closed.** The hamburger menu holds every destination in the shared header; the portal navigation spec follows it                                                                                                                                                            |
| TDP-AREQ7 activity strip                            | No timeline scrubber                | **Mostly closed.** The strip replaces the scrubber; idle spans, nearest event, popup, links and keyboard are tested in component tests. Open: the hover and link test on the live page and `activity-<event id>` anchors in the feed for the diff, summary and question links |
| TDP-AREQ9 chip overlap                              | The overlap was in the story itself | **Closed.** No header control overlaps at 360, 768, 1280 and 1920 px, checked on the story in a real browser                                                                                                                                                                  |
| TDP-AREQ10 sidebars and the terminal                | No terminal                         | **Closed.** The font is fixed, the pane follows its column, the viewer's cols by rows are reported; checked on a real session                                                                                                                                                 |
| TDP-AREQ11 view switch                              | No terminal                         | **Closed.** Same xterm, socket and timeline nodes in a component test, and in a real browser three round trips create no WebSocket and bring back the same nodes                                                                                                              |
| TDP-AREQ12 sessions list never empties              | No live session list                | **Closed.** The last good list survives refused and failed reads with a stale notice and Retry (component tests), and after fifty rapid Next presses the sidebar still lists its sessions (real app)                                                                          |
| TDP-AREQ13 highlight follows the route              | No live session list                | **Closed.** The highlight is derived from the route parameter and moves with it (component test); after fifty presses the current item is the one the URL names (real app)                                                                                                    |
| TDP-AREQ14 Next is a route change                   | No Next                             | **Closed.** Next is a client-side route change: forty presses are one document load, checked in a real app                                                                                                                                                                    |
| TDP-AREQ15 no infinite animation under the terminal | No terminal                         | **Open.** The scoped CSS rule is in; the terminal cursor blink and the bench job with the 15 ms budget are the terminal work's                                                                                                                                                |

So adoption closes the header composition (`AREQ2`, `AREQ3`) and removes the
second implementation that let the designs drift; everything the story does not
show is built once, in the shared View, and appears in the story with the mock
services.

## Visual evidence

Each requirement lands with Storybook and live-page screenshots whose paths
are reported to the manager. The screenshots are not an assertion; the checks
above are.
