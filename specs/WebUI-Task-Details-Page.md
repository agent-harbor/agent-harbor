# WebUI Task Details Page: Operator Design Requirements

<!-- cspell:words cardless lightbox visibile breadcrumps obscrures apprecaited timelne insturction scroller taskdetails betwen -->

> **Status:** Operator decisions of 2026-11-05, ☐ not yet implemented.
> Milestone ledger: [`2026-11-05-WebUI-Task-Details-Page.milestones.org`](../milestones/2026-11-05-WebUI-Task-Details-Page.milestones.org).
> Parent spec: [WebUI-PRD.md § Operator Design Decisions](WebUI-PRD.md#operator-design-decisions-2026-11-05).
> Terminal counterpart: the TUI's manager window mirrors this page, and where
> the TUI specs are silent the TUI follows it
> ([TUI-PRD.md → TWK-AREQ4, TWK-AREQ5](TUI-PRD.md#twk-areq5), with the element
> map there); the pinned window is its session column without the sessions
> sidebar. Nothing in the TUI specs changes this page.

The operator uses the hub WebUI on the real fleet and judged the task details
page "very user-unfriendly". This spec turns their feedback into numbered
requirements (`TDP-AREQ1` to `TDP-AREQ25`; TDP-AREQ17 to TDP-AREQ25 from
the operator's decisions of 2026-11-18 and 2026-11-19), each with a design and an observable
check, so a reviewer can tell from a test whether it holds. The quoted words
are the operator's, verbatim. The Storybook design the operator made in April
2026 (`Pages.stories.tsx` `TaskDetailsPage` at `c82ebc612f1`, plus the
`SessionBreadcrumbs`, `HeroCard`, `InstructionsCard` and
`SessionTimelineScrubber` stories) is the **reference design**.

Ownership boundaries: the dashboard listing of direct sessions, sign-in and the
terminal sizing rule belong to the terminal work. The inbox selector and its
navigation (the status bar's bell and Next in inbox, and Alt+[ back,
TDP-AREQ21) belong to the inbox work. This spec states only what it needs
from them (TDP-AREQ1).

<a id="header-model-shared-by-tdp-areq2-5-6-8-9"></a>

## Header model (shared by TDP-AREQ2, 5, 6, 8, 9, 18)

☐ Amended (operator, 2026-11-18 and 2026-11-19; TDP-AREQ18 to TDP-AREQ21). The
header is **one row**; the info row under it is gone. The operator: "The header
of the task details page have gone overcrowded by agent edits since the last
time I worked on its design." The row, left to right (the slot numbers are
those of 2026-11-18; the title moved before the pie on 2026-11-24, below):

| Slot | Content                                                                                  | Shown on                                              |
| ---- | ---------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| 1    | Left sidebar toggle (WebUI-PRD.md WHOME-AREQ3)                                           | every page                                            |
| 2    | Hamburger menu (`HamburgerMenu`, TDP-AREQ8)                                              | every page                                            |
| 3    | Workspace selector, the first breadcrumb item, with its counters (TDP-AREQ2, TOP-60)     | every page                                            |
| 6    | Title, the only `flex-1 min-w-0` element; plain text, not a dropdown (TDP-AREQ18)        | every page                                            |
| 4    | Pie: progress and activity; opens the progress popup (TDP-AREQ19)                        | a branch or a session                                 |
| 5    | Priority chevrons, horizontal (TDP-AREQ5)                                                | a branch or a session                                 |
| 7    | Active-agent icons (TDP-AREQ18)                                                          | a branch or a session                                 |
| 8    | A separator, then the icon buttons: Share (with the downloads), Open in IDE (TDP-AREQ18) | Share: every page; Open in IDE: a branch or a session |
| 9    | Search box with its completion popup (TDP-AREQ20)                                        | every page                                            |
| 10   | Right sidebar toggle (WebUI-PRD.md WHOME-AREQ3)                                          | every page                                            |

☐ Amended (operator, 2026-11-24, verbatim): "I'd like to see a version where
the issue counts and the areqs count are visibile right in the breadcrumps for
the selected workspace. We can also move the title before the progress bar
circle and the priority setter."; then, adopting it: "OK, I see the stories
that you are mentioning, but the task details pages are still using the old
designs. You really need to reduce the proliferation of duplicated code and
alternative implementations. Let's try to drop the black background on the
issues and areqs counters in the top bar." The row's order is now 1, 2, 3, 6,
4, 5, 7, 8, 9, 10: the title before the pie and the priority, and slot 3 also
shows the workspace's live-issue and outstanding-AREQ counters, without a chip
fill (built; the table above lists the slots in this order) ([Workspace-Index.md → WSIX-AREQ8](Workspace-Index.md#wsix-areq8-the-breadcrumbs-workspace-item-shows-the-selected-workspaces-counters-statusapproved),
[top-bar.md → TOP-60..TOP-63](Design-System/WebUI/top-bar.md#24a-the-workspace-items-counters-and-the-title-first-top-60top-63)).

The session timeline is a thin strip along the top edge of the viewport, above
the row (TDP-AREQ7). Where the rest went: the inbox's bell and Next in inbox
are in the status bar (TDP-AREQ21; Prev is the Alt+[ key, with no button); the
model, the cost and spending rate, the context, halts prevented and changes
recorded are the Instructions Card's central indicator group (TDP-AREQ24); the downloads are in the Share popup; the LLM
traffic is the LLM view (TDP-AREQ24); the agent is the feed's model-family
avatar (TDP-AREQ23); the progress bar, the copy button and the pending-feedback
badge are gone (TDP-AREQ18, TDP-AREQ22). The branch name and the sessions are
in the progress popup (TDP-AREQ19). The runway chip, the session handle chip
and the upgrade state have no place in the header or the status bar; by
default the runway and its account popup are reached from the spend popup and
the handle is shown beside the branch name in the progress popup (default;
operator may revise).

The "Shown on" column is the operator's "I also expect parts of the header to
be similar in the manager conversation pages, although certain elements are
certainly relevant only when looking at a particular initiative": a Manager
conversation page and the new-conversation page show only the slots marked
"every page" (which slots are branch-only is a default; operator may revise).

☐ Amended (operator, 2026-11-18): the starting point is a timeline event. The
operator: "We don't need to have the "Starting point" chips (technical
information that's not that relevant and it's already present in the chat
timeline)." The starting-point, maintenance and image-cleanup chips are gone
from the header and the status bar. A session that started from a starting
point opens its activity timeline (the GUI view) with a STARTED event, before its own events:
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
except the pages that supply the header above (`/tasks/<id>`, the home page and
the Manager conversation page). The row is a single flex line: slot 6, the
title, is the only `flex-1 min-w-0` element and truncates first; the other
slots keep their natural width and never paint over it.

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

☐ Amended (operator, 2026-11-18): the workspace selector is back, as the first
breadcrumb item. The operator: "Something that you seem to have erased is a
workspace selector from the top bar. I think this was a good feature. It's the
first item on the breadcrumbs when there are breadcrumbs." It is the Workspace
Switcher of
[WebUI-PRD.md → Workspace Navigation](WebUI-PRD.md#workspace-navigation) (the
workspace name, a dropdown of the workspaces), shown once, as slot 3; the trail
stays one breadcrumb. The design below that removed the workspace segment is
superseded in that part.

☐ Amended (operator, 2026-11-24): the title comes before the progress pie and
the priority setter. The operator: "We can also move the title before the
progress bar circle and the priority setter." After the workspace selector the
row reads title › progress pie › priority (slots 6, 4, 5 of the Header model,
amended the same day), then the active agents and the session's icons.

- _Observed (amended):_ the unit test
  `tdp_areq2_header_is_one_control_row_and_the_info_lives_in_the_status_bar`
  (`webui/app/src/routes/(app)/__tests__/task-details-terminal-switch.test.tsx`)
  gives the task a plan and asserts the header order sidebar toggle, menu,
  workspace selector, `session-breadcrumbs` (the title), `breadcrumb-progress`
  (the pie), `priority-light`, the IDE icon, the search, the right sidebar
  toggle.

- _Rationale:_ the operator: "The top-bar design doesn't match the spec IMO. It
  has two redundant breadcrumbs."
- _Design:_ `(app).tsx` skips `Navbar` when the route is `/tasks/:id`
  (a `hideNavbar` route handle, so other routes are unaffected). The task route
  stops writing `workspace / task` crumbs into the `BreadcrumbContext`.
  `SessionBreadcrumbs` starts with the workspace selector (amended
  2026-11-18, above), not with a plain workspace crumb; the Dashboard entry of
  the hamburger menu is the way back.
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

<a id="tdp-areq4-no-instructions-card-under-the-terminal"></a>

### TDP-AREQ4: Under the terminal the Instructions Card is only its bottom row

✓ Implemented as decided on 2026-11-05, the whole card hidden (see the adoption
table below); the bottom row of the 2026-11-18 amendment is ☐ not yet.

In the TUI view (and the LLM view) the Instructions Card shows only its
bottom row; its composer is not rendered.

☐ Amended (operator, 2026-11-18): the card keeps its bottom row in the TUI and
LLM views. The operator: "The Rich Text / Terminal / LLM Traffic toggle
can be placed at the bottom of the instruction card. When I choose Terminal
or LLM traffic, the bottom row stays, but the rest of the instruction input
box disappears (the focus is moved to the terminal where its own input box
will receive my input)." The bottom row, its view switch (labelled GUI, TUI
and LLM since 2026-11-19) and its central indicator group are
[TDP-AREQ24](#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons).
The downloads moved to the Share popup's Download section (TDP-AREQ18); the
view switch has no line of its own. The text below uses the names GUI (formerly
"Activity") and TUI (formerly "Terminal").

`[status:proposed]` **Voice input and the read-back.** "Record a voice message" offers click-to-talk and hold-to-talk, and, when enabled in settings, always-on while the page is open (the modes of the retired Input Required Modal, [WebUI-PRD.md](WebUI-PRD.md), defined in [Voice Activation](Voice-Activation.md#activation-modes)). What is said goes through the speech pipeline with the page's visible identifiers as the ASR prompt ([Voice Transcription](Voice-Transcription.md)) and is never sent directly: the card shows the read-back ([Voice Read-Back](Voice-Read-Back.md)) in place of the composer's text, corrections marked and editable, with OK (Enter, or a spoken OK) and Cancel.

- **A session waiting for input, or running** (review narration): the read-back lists the feedback as numbered items, each anchored to what the user was looking at when it was said: a file and line range in the diff, a hunk, a spec section or a paragraph of the report. The anchors come from gaze context when the user enabled it ([Eye Tracking](Eye-Tracking.md)), else from the scroll position, the cursor and the selection, and the read-back says which. OK sends the items as one message; an anchored item is sent as `Regarding "<anchor>": <text>`, the form the review sidebar's Comment uses ([Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md), RS-AREQ11).
- **A new task, before Go** (spoken specification): the read-back is the corrected prompt and, where the launch options were spoken ("in agent-harbor on agents, with Claude"), the options it set. OK fills the composer and the launch options; Go still launches.

_Voice input and the read-back: approved 2026-11-21 by Zahary Karadjov._

Amended again the same day (operator, 2026-11-19): the views are labelled
"GUI", "TUI" and "LLM". The spend and the context form one group in the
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
- _Design:_ in TUI and LLM the card collapses to its bottom row (the view
  switch, the indicator group and the button box of TDP-AREQ24); the terminal
  panel takes the freed height (`flex-1`). Switching back to GUI restores the
  whole card with its draft text intact (the card stays mounted-by-state, not
  remounted, so a half-typed instruction survives a view switch). (As
  implemented on 2026-11-05 the route hid the whole card with
  `<Show when={centerView() !== 'terminal'}>`.)
- _Observed:_ a component test switches the center view and asserts the
  card's composer is absent and its bottom row present in TUI, and the whole
  card is present with the same draft in GUI. A Playwright test checks the
  terminal element's bottom edge reaches the card's bottom row.
- _Questions:_ the TUI is the default view of every coding session, a
  session that waits on a question included (decided 2026-11-05 by the manager:
  "keep Terminal as the default, questions included"). With the terminal
  displayed the agent's native TUI owns input, its own question menu or input
  box, so a question is answered in the terminal and the page makes no special
  case that opens on GUI for a waiting session. The structured question
  card lives in the GUI view and is there when the viewer chooses it. If the
  operator later wants waiting questions to open on GUI, it is a one-line
  change of the default in `centerViewFor` (`viewmodel/center-view-vm.ts`).
  _Observed:_ a Playwright test against a real daemon and a real session on a
  PTY: the page opens on the TUI view without a click, a stand-in agent asks its
  question in its TUI, the answer is typed into the terminal and the agent
  receives it, and the Instructions Card offers no second input.

### TDP-AREQ5: Priority is a light with a menu in the top bar

✓ Implemented (see the adoption table below for how each is checked).

The priority row is removed; a priority light between the pie and the task
title shows the level and opens a menu to change it.

☐ Amended (operator, 2026-11-18). The operator: "The priority button still
looks too different from the others."; "For the priority chevron icons, let's
try placing it between the circular progress indicator and the
campaign/task title in the breadcrumbs. Let's also make it horizontal instead
of vertical which will allow for the icon to look better IMO (the individual
chevrons would be a bit bolder." The control sits between the pie (slot 4) and
the title (slot 6). Its three chevrons are laid side by side in one row, not
stacked, with a heavier stroke than the stacked ones of 2026-11-18, and the
button has the size, shape and hover style of the header's other icon buttons.
The lit count, the tones, the menu and its keyboard contract are unchanged.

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

◐ Implemented except the live-page hover test and the feed anchors for the diff, summary and question links (milestone M4). The move to the viewport's top edge and the subtler tones of the 2026-11-18 amendment are built (`ActivityStrip`, `PageTopBar`'s `edge` slot).

The session timeline is a thin strip along the top edge of the viewport, above
the header row. It shows, first, when the task was active and when it was idle;
hovering it names the nearest event and links to the thing it is about.

✓ Amended (operator, 2026-11-18; built): the strip is flush with the top edge of the
viewport, above the header row ("Let's try the timeline flushed to the top edge
of the viewport"), not along the header's bottom border. The operator, on the
strip: "I like the idea behind the thin timeline border-like indicator that
separate the top bar from the rest of the page, but it needs to be made more
beautiful with better choices of colors. It can also has better mouse over
interactions like the earlier versions of the timeline."; "I think the timeline
can be more subtle both the line itself and the events." The bar and the event
ticks are drawn in low-contrast tones of the theme (active a brand tint, idle a
muted hatch, ticks dimmer than the bar; default; operator may revise), and
the hover interactions are the popup, nearest event, links and keyboard below,
as the earlier timeline (`SessionTimelineScrubber`) offered them. The 6 px
height and the hit area below are kept.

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
- _Design:_ `ActivityStrip` (replacing the body of `SessionTimelineScrubber`,
  which was removed on 2026-11-27 when the shared session's follower seek
  control moved onto this strip;
  the pure logic is `viewmodel/activity-strip-vm.ts`) is a 6 px strip flush
  with the top edge of the viewport, above the header row, 16 px tall on hover
  for hit-testing. The strip is one bar over the session's span (start to end,
  or to now while running), in low-contrast tones of the theme: active time is
  a brand tint (`bg-brand/75`, full brand on hover or focus), idle time a muted
  hatched fill, both on an interactive-border track so it keeps a 3:1 edge at
  rest, a span outside any
  session a gap. Events are small ticks on the bar, dimmer than the bar, only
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
  filesystem snapshot is a **fork point** and also offers **Fork here** in the
  popup and on a right-click (the action that starts a new session, a fork,
  from that moment's files and conversation with a new instruction; the popup
  says so in one line). The UI says "Fork", not "Branch", for this
  session-level action (operator naming decision, 2026-11-18: "Create Branch"
  → "Fork here", "branch point" → "fork point"); internal ids and routes
  (`/sessions/:id/branch`) are unchanged. Left and Right arrow keys
  step between events when the strip is focused; Enter opens the first link;
  Escape closes the popup. The popup stays open while the pointer moves into
  it.
- _Observed:_ unit tests of `activity-strip-vm` for idle spans from fixture
  data (feedback interval, turn end to prompt, `idleSpans` precedence,
  Manager continuation not idle), `nearestEvent` (ties, outside reach, empty),
  and link building per event kind; a component test for the popup's links,
  Fork here on snapshot moments only, and the keyboard contract; Storybook
  stories for a mostly idle, a mostly active, an empty and a running session; a
  Playwright test that hovers the strip on the live page, sees the popup and
  follows a link.

- ☐ Amended (operator, 2026-11-19): **the timeline scrubs the TUI and scrolls
  the GUI.** "I think we can use the timeline to scrub over the TUI output and
  to scroll the GUI output. When my mouse is over the timeline, I see the
  terminal output at the given time. This needs to be fast enough. Probably
  some virtualization of the agent activity column would have to be
  necessary. If I recall correctly, AHR had some means for efficient seeking
  algorithmic-wise."; then "I guess we can also be a bit more conservative and
  scroll/scrub only on click", "Or provide an option for this".
  - **Two modes, one setting.** `ui.timeline.scrub` is `click` or `hover`
    (user layer and environment; default `click`, the conservative reading;
    operator may revise). The strip's tooltip also offers the switch.
    - In **click** mode, a click or a drag on the strip seeks.
    - In **hover** mode, moving the pointer over the strip previews the
      moment, leaving the strip returns to where the view was, and a click
      commits the seek.
  - **What a seek does.**
    - In the TUI view, the terminal shows the screen as it was at that
      time.
    - In the GUI view, the feed scrolls so that the first row at or after
      that time is at the top, outlined briefly.
    - In the LLM view, the last exchange started at or before that time
      is selected (LTV-AREQ7).
    - A seek clears follow mode (TDP-AREQ25). A **Back to live** pill, or
      the End key, returns to it.
    - The seek is kept in the URL (`?at=`).
  - **Fast enough.**
    - A hover preview of the terminal renders within 50 ms (p95) on a one-hour
      recording, and a GUI scroll within one frame (default budgets; operator
      may revise).
    - The terminal seeks from **keyframes**: screen snapshots taken every
      few seconds of output (default every 2 s or 64 KB). The replay to the
      exact time starts from the nearest keyframe before it, never from the
      start. The recording's own random-access support provides the start
      point: AHR is a sequence of independent Brotli blocks
      ([ah-agent-record.md](ah-agent-record.md) § the AHR layout), and the
      planned frame-index footer (§ Future Extensions) records each block's
      first time and offset. Until that footer exists, the server builds the
      keyframe index once per recording and caches it. The client then needs
      only the keyframe and the bytes after it.
    - The GUI feed is **virtualized**: only the rows near the viewport are
      rendered, with a time-to-row index, so a seek is a lookup and not a
      layout of the whole session. It is grouped and coalesced as in
      [Activity-Feed-Presentation.md](Activity-Feed-Presentation.md), which
      the index follows.
  - _Observed by:_
    - a performance test on a one-hour recording (hover previews within
      budget, with the keyframe index built once);
    - a component test of both modes, including that leaving the strip
      restores the view in hover mode;
    - a test that the virtualized feed renders a bounded number of rows and
      that seeking lands on the right row.

- ◐ Amended (operator, 2026-11-21): **the TUI view opens on the latest
  state, never as an animation.** "When I click the TUI viewer, I see it like
  an animation. … I don't want to see it like an animation, but rather to
  display the latest state when I switch. I've described how the timeline can
  be used as scrubber."
  - Showing the TUI view (switching from Activity, a page load on the TUI
    view, another session) shows the terminal's latest state at once. The
    history is never replayed in view; it is reached through the timeline
    scrub above.
  - **How.** The panel paints the latest keyframe and the output after it
    (the keyframes route at the latest moment, the same path as a seek),
    read-only. Meanwhile it writes the backlog (the `/pty` replay of an ended
    session, or what the live socket sends first) into its own terminal,
    hidden, in large batches. It swaps to that terminal (live and
    interactive) once it has caught up to the painted state by PTY byte
    offset (the keyframe's offset plus its output), or the stream ended (a
    recording waits for its end, so the "[end of recording]" line is on both
    sides of the swap). Both are the same size and show the same screen, so
    the swap is not seen. Scrollback works after the swap, and the scrub is
    unchanged.
  - **Without keyframes** (an older server, a 404), the terminal is still
    written hidden and shown once the backlog has drained: no new data for
    one animation frame after a burst, or the stream ended.
  - **`/pty` needs no change.** It keeps streaming the backlog without pacing and
    then the live output. The keyframes response gives the painted state's
    offset (the last output's `byteOff` plus its length), so no backlog-end
    marker or start offset is needed.
  - The Storybook stand-in delivers a recording as the server sends a
    backlog: every frame at once, then the end (an ended session) or an open
    socket (a running one). Pacing by the recorded timestamps is a named
    option (`liveTyping`) for a live-typing demo, off by default.
  - _Observed by:_ component tests that no frame of the backlog is written
    into a visible terminal before the latest state shows, that the swap
    happens (by offset on a live terminal, at the end of a recording), and
    the fallback without keyframes.

- ✓ Amended (operator, 2026-11-25; built): **a pending fork is marked in the
  feed and in the composer, and can be dismissed.** "When I click a fork here
  button, the position where the fork starts should continue to show an
  indicator "The fork will start from here". In the instructions composer,
  the current "Fork Point" label at the top of the composer should read Fork
  Instructions. Both indicators should have a button that can be used to
  dismiss the potential fork. Once the fork is dismissed, the timelne gets
  back to normal (events past the fork point are no longer dimmed) and the
  instruction composer returns to its normal state"; then, on the wording:
  "The in-timeline label for the fork can also be something shorter like
  "Fork starting point" or "Fork starts here". Up to you and the agent who
  will be working on the visual design to make it pretty"; and on the
  composer: "I don't quite appreciate the design with the yellow borders for
  the fork instructions".
  - **One pending fork.** "Fork here" between two top-level feed rows (or on
    the strip's fork point) makes a pending fork: the page holds one, and
    choosing another point moves it.
  - **Where fork points are.** Only between top-level conversation events:
    never inside a row, and never inside a question. A question (its prompt,
    its choices or field, the agent's custom form and the Send) is one row
    in the feed and one row in the question strip, with no fork point in
    it. In the Executive style, a finished turn unfolded shows its events
    inside the turn's row, with no fork point between them. The feed is its own stacking context (`isolate` on
    `activity-timeline`), so its fork points never come up through what the
    page lays over the feed, such as an open question growing over it
    ([feedback.md](Design-System/WebUI/feedback.md) FB-27). The operator,
    2026-11-25: "There is an issue within the dialogs. The "fork here" UI
    appears when the mouse is on the line that separates the
    content/choices from the submit button".
  - **The fork point holds the composer** (the amendment below): the
    divider that read "Fork starts here" is replaced by the Instructions
    Card itself, and the composer's label shows only while the card is
    stuck to an edge of the feed.
  - **Dismissing.** The card's × (named "Cancel the fork"; inline, or in the stuck label) and Esc in the
    composer's field cancel the pending fork (a completion popup takes Esc
    first, the cancelled Esc does not also leave the page, and outside a
    fork Esc is the page's as before). Dismissing ends the dimming in the
    feed and returns the card to the bottom with its normal placeholder and
    send target (an instruction to the session). Sending the fork, or
    another session, also ends it.

- ✓ Amended (operator, 2026-11-25, later; built): **the Instructions Card
  moves to the fork point.** "The original spec defines that within the
  regular timeline, clicking fork here was supposed to move the insturction
  card to the position where the fork starts. Let's try to implement this
  spec. I'll refine it a bit now. If the user scrolls the timeline in such a
  way that the fork instructions composer would fall off the screen, it
  sticks to either the top or the bottom of the screen depending in which
  direction the fork point is (on which side it would have fallen off). I
  guess we need to display the fork instructions label only in this
  "sticked to the edge" state since the fork point is no longer visible on
  screen. We can integrated the label in a better way with the instructions
  card to make sure it looks good when sticked to both edges". The original
  spec is [WebUI-PRD.md](WebUI-PRD.md)'s activity timeline: "**Forking
  Behavior**: Users can branch the session by repositioning the
  Instructions Card", the card's "**Position**: Below the Hero Card, or
  movable for forking" and "**Forking behavior**: Dragging/positioning the
  card between events sets the fork point; events below fork point become
  "dimmed" (discarded timeline)" (and, for the TUI,
  [Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md): "When the
  Instructions Card is moved up into the timeline to fork the session").
  - **The card at the fork point.** Fork here on a feed point moves the
    page's one Instructions Card into the feed at that point, in place of
    the point's Fork here; the rows after it stay dimmed. It is the same
    card (moved, not a copy and not remounted): the draft, its attachments
    and the caret come along, and focus goes to (or stays in) its field
    through every move: picking a point, picking another, cancelling, and
    sending. Choosing another point moves the card there.
  - **The bottom slot is empty** while the card is in the feed (no
    "composing above" bar): the card is always on screen (at its point or
    stuck to an edge), so a bar would only repeat it and, with the card
    stuck to the bottom edge, would sit right under it saying "above". The
    feed gains the height.
  - **Sticky at both edges.** The card stands in the feed's scroller with
    `position: sticky` on both its top and its bottom (8 px from the
    edge): while its place is on screen it scrolls with the rows; when the
    fork point scrolls above the viewport the card sticks to the top edge,
    and when its place would fall below the viewport it sticks to the
    bottom edge. It never jumps: the browser keeps it there, and it goes
    back inline as the fork point scrolls into view. Stuck, it floats over
    the rows with the popup shadow; Jump to latest is lifted above it.
  - **The label only while stuck.** Inline, the place says where the fork
    starts, so the card shows no label, only the same × ("Cancel the
    fork") alone at its top right, since the operator asked that "Both
    indicators should have a button that can be used to dismiss the
    potential fork". Stuck, its header strip reads
    **Fork Instructions · from 10:42 ↑** (the time of the event the fork
    follows; ↑ stuck to the top, the point above; ↓ stuck to the bottom):
    an elevated fill across the card's top, the fork icon tinted, no
    coloured edge or bar. Clicking it scrolls back to the fork point (the
    motion helper's scroll); its × cancels the fork. A fork point chosen
    on the activity strip (a recorded moment, no feed row) keeps the card
    at the bottom, with the label and no direction; so does a view other
    than the GUI (the feed is hidden).
  - **Announced.** A polite live region says the card's moves:
    "Composing a fork from 10:42" when it goes to (or moves between) fork
    points, "Fork cancelled: the composer is back at the bottom" when it
    returns.
  - _Observed by:_ the page test `task-details-fork.test.tsx` (the card
    goes inline and the bottom slot empties, moves to another point with
    its draft, caret and focus, the label only while stuck with its
    direction, the × and Esc return it, the send target, the
    announcement), `fork-composer.test.ts` (top, bottom or inline from
    geometry), `ActivityFeed.test.tsx` (the slot after its card, moved,
    cleared), `InstructionsCard.test.tsx` (the label per edge, the reveal,
    the ×, Esc); stories `pages-taskdetails--card-fork-mode` (inline),
    `--card-fork-stuck-top`, `--card-fork-stuck-bottom` and
    `--card-fork-dismissed`.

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

✓ Implemented for the two-row header of 2026-11-05 (see the adoption table
below); the single row of the 2026-11-18 amendment is ☐ not yet.

No header control paints over the breadcrumb or another control, at any width
from 360 px up.

☐ Amended (operator, 2026-11-18): there is no info row any more; the header is
the single row of the Header model, and this requirement holds for it.

- _Rationale:_ the operator reported that in the Storybook Pages task-details
  story "the top bar's status chips overlap the breadcrumb text."
- _Design:_ the header is the single row of the Header model. Slot 6, the
  title, is the only `min-w-0 flex-1` element and truncates first; the other
  slots keep their natural width, and the chips that once filled the info row
  are in the status bar (TDP-AREQ21) and the Instructions Card's indicator
  group (TDP-AREQ24). No absolute positioning in the row. (As implemented on
  2026-11-05 the header had a control row and a wrapping info row.)
- _Observed:_ a Playwright test opens both the Pages story and the live route
  at widths 360, 768, 1280 and 1920, collects `getBoundingClientRect` of every
  direct header child and the breadcrumb text node, and asserts pairwise
  non-intersection. It fails before the fix on the story and passes after.

### TDP-AREQ10: Opening a sidebar resizes the terminal and hides none of it

✓ Implemented (see the adoption table below for how each is checked).

When the left or right sidebar opens or closes while the TUI view is
shown, the terminal pane is resized to the space that remains. No part of the
terminal grid is clipped, covered or scrolled out of view.

- _Rationale:_ the operator: "When the sidebar in the task details page is
  activated, this should not hide any area of the terminal. It should resize it
  (the terminal takes the place of the agent activity column)."
- _Design:_ in the TUI view the terminal pane takes exactly the place of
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

### TDP-AREQ11: Switching GUI and TUI is a visibility swap

✓ Implemented (see the adoption table below for how each is checked).

The GUI and TUI views stay mounted while the page is open on a session;
switching shows one and hides the other.

- _Rationale:_ the operator: "Switching between activity and terminal should
  also be instant (hide and show DOM elements instead of recreating them)."
  It is the same pattern as TDP-AREQ1.
- _Design:_ the GUI feed and the TUI terminal panel are both children of
  the center column; the inactive one gets `hidden`, `inert` and
  `aria-hidden="true"` and nothing else. The terminal is mounted when the
  session first shows the TUI view (or at page load for a session that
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

◐ Implemented except the removal on a `403` or an unanswered step-up challenge
(gap: `issues/2026-11-29-the-sessions-sidebar-keeps-showing-sessions-after-a-403-or-step-up-refusal-and-its-401-rule-disagrees-with-the-sign-in-gate.org`);
see the adoption table below for how each is checked.

The sidebar that lists the sessions keeps the last good list when a refresh
fails, and says the list is stale.

- _Rationale:_ the operator: "After I clicked many times on the Next button,
  eventually the sidebar that lists the active sessions got empty (it displayed
  the single current session perhaps)... It did recover now, which is a bit
  weird too."
- _Design:_ the list is read through one resource whose state is `{ items,
status }`, where `status` is `fresh`, `refreshing` or `stale(reason)`. A
  failure that says nothing about the viewer's access (429, a 5xx, a network
  error or a timeout, and, proposed, a 401 on a server that does not require
  sign-in) never replaces `items`: the previous list stays, `status` becomes
  `stale` with the reason, and the sidebar shows a one-line notice with a
  Retry button (for a 429, the retry-after time). A `403`, or a step-up
  challenge the viewer has not answered (such as "Confirm it is you to keep
  reading your history"), is the server withdrawing access, not an outage:
  it removes the refused workspace's sessions from `items`, their details
  from the session cache
  ([WebUI-Task-Page-Load-Budget.md → PLB-AREQ4](WebUI-Task-Page-Load-Budget.md#plb-areq4-an-in-memory-client-cache-makes-revisits-and-next-instant))
  and (proposed) their warm pages (TDP-AREQ1, whose terminal followers close),
  and the focused session, and shows the refusal in their place (for a
  step-up challenge, with a link that starts the confirmation). A later
  success restores them. On a server that requires sign-in, a 401 replaces the
  page with the sign-in page
  ([WebUI-PRD.md → WSIGN-AREQ1](WebUI-PRD.md#wsign-areq1-any-page-signed-out-leads-to-sign-in-and-back-statusproposed)).
  A successful response replaces the items. Only a
  successful response with no sessions renders the empty state. Rapid Next
  presses never start more than one list read at a time; later requests
  coalesce into one trailing read. The currently focused session is always
  shown in the list even when it is missing from the response (it is added, and
  marked "not in list yet"), so the list is never empty while a session is
  open, unless a refusal removed it.
- _Observed:_ a unit test of the list state machine over the response kinds
  (success, empty success, 401 without required sign-in, 429 with
  retry-after, 5xx, network error) asserting `items` survives each of them,
  and over 403 and an unanswered step-up asserting the refused workspace's
  sessions and cache entries are gone; a component test that the stale notice
  and Retry render; a Playwright test that presses Next 50 times rapidly, with
  the list endpoint failing intermittently with 503, and asserts the list is
  never empty and never shorter than the last good list; an end-to-end test
  against a real server with two members of one workspace, in which removing
  one member makes the next refresh of that member's sidebar show the refusal
  and no session of the workspace, and a revisit paint no cached detail.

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
yet. Once they have clicked, pressed a key, scrolled, set a fork point,
started a timeline seek or chosen a session, focus stays on the session they
are looking at and nothing they did is reset; the late list still fills the
selector in. The choice lasts for that route id. A refetch of the task's sessions keeps
the graph already drawn while the list is read again.

### TDP-AREQ15: No infinite animation runs while the terminal is shown

☐ Planned (the page's own animations are stopped; the terminal cursor is the
terminal panel's).

While the TUI view is shown, nothing on the task page runs an infinite CSS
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
  the GUI view keeps them. The cursor blink belongs to the terminal panel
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

Switching the center view (GUI, TUI, LLM) changes the center column and nothing else. The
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
  sidebar, switches to TUI, back to GUI and to TUI again, and
  asserts that the files panel is still visible and the opened file is the same
  object. A second test counts the API calls the switches make, after checking
  that the recorder saw the page's own loading calls, and expects none except
  the terminal socket URL. A route test (`task-details-terminal-switch.test.tsx`)
  checks that the files panel is still in the DOM after the switch to TUI.
  A Playwright test through the UI on the hub is planned and not yet written
  (milestone M2 in
  [`2026-11-06-WebUI-Task-Page-Perf.milestones.org`](../milestones/2026-11-06-WebUI-Task-Page-Perf.milestones.org)).

### TDP-AREQ17: A Manager conversation is a chat with the changes sidebar

Decided (operator, 2026-11-18: "The UI I imagine is mostly a chat window with
the sidebar being cleverly managed by the system"). The page of a Manager
conversation is this page in the **GUI** view, as a chat: the
conversation's fused stream, which this page reads as it reads any session's
events
([Manager-Agent.md → A conversation is a session](Manager-Agent.md#a-conversation-is-a-session)).
_Approved 2026-12-11 by ZK (FM27 Manager conversations)._
The stream holds whichever session served each turn: the conversation's own
session during a back-and-forth, or a fresh fork after it went quiet
([Manager-Agent.md → FM-AREQ47](Manager-Agent.md#fm-areq47-a-continued-conversation-starts-from-the-fresh-journal-and-is-told-where-its-history-is)).
with the Instructions Card at the bottom and no model or repository selector
([WebUI-PRD.md → WHOME-AREQ4](WebUI-PRD.md#whome-areq4-the-input-names-no-model-or-repository-settings-open-the-advanced-launch-task-dialog)).
The left sidebar is the home tree (WHOME-AREQ2) and the right sidebar is the
changes sidebar in the Manager-conversation scope
([Task-Details-Review-Sidebar.md → RS-AREQ10](Task-Details-Review-Sidebar.md#rs-areq10-the-scope-follows-the-page-branches-for-the-manager-milestones-or-commits-for-a-branch)).
The **TUI** view is offered for the fork serving the current turn, and the
Manager visualizer ([Manager-Agent.md → The Manager visualizer](Manager-Agent.md#the-manager-visualizer))
for all live forks. A session working in a branch keeps this page as specified
above, with the changes sidebar in its branch scope.

- _Observed by:_ a story and view-model test of the conversation page (turns
  from two forks shown as one chat; the changes sidebar in conversation scope),
  and FM18's Playwright test.

### TDP-AREQ18: The top bar is one decluttered row shared by every page

✓ Implemented (`PageTopBar`, `SessionBreadcrumbs`, `PageTitleCrumbs`; the
title-first order of 2026-11-24, TOP-63). Operator request of 2026-11-18. The
operator: "The header of the task details
page have gone overcrowded by agent edits"; "Share and open in IDE can be turned
into right aligned icons in the top bar perhaps"; "I don't quite like the share
and open in IDE buttons in their current position. Where else can we put them?
At the end of the breadcrumbs perhaps (next to the small copy icon)? The
priority setting button can go there as well."; "let's drop the progress bar
from the top bar. We can have a pie indicator in front of the task/initiative
name in the breadcrumbs. [...] The priority button still looks too different
from the others. The "Open in IDE" button is not very recognizable. Is there a
better button we can use?"; "The active agent indicators are noticeably larger
than other elements. I think you can make their graphic a bit simpler and make
them a bit smaller."; "Let's increase the maximum length of title in the
breadcrumb significantly. Why is the title a dropdown btw? What's being shown in
the dropdown? Let's move the active agents icons on the right side of the
title, before the logical separator with the white buttons. Let's remove the
copy button as it's a bit unclear what's being copied."; "The download buttons
are nested under the share popup."

The task-details page, the home page and the Manager conversation page render
one header View, the row of the [Header model](#header-model-shared-by-tdp-areq2-5-6-8-9):

- **No progress bar.** The top bar has no progress bar and no "N/M" count. The
  pie of
  [WebUI-PRD.md → WHOME-AREQ8](WebUI-PRD.md#whome-areq8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count)
  follows the title and stands before the priority chevrons, and opens the
  progress popup (TDP-AREQ19). Title first (operator, 2026-11-24: "We can
  also move the title before the progress bar circle and the priority
  setter"; [top-bar.md](Design-System/WebUI/top-bar.md) TOP-63).
- **The title.** Its maximum width is at least 40 rem (it was 22 rem; default;
  operator may revise), and it still truncates first when the row is short. It
  is plain text with the full title in a tooltip, not a dropdown trigger; the
  sessions the old Session Navigator dropdown listed are the progress popup's
  Sessions view (default; operator may revise: the operator asked why the title
  is a dropdown and what it shows, and has not chosen yet).
- **No copy button** beside the title. The branch name, with its own copy
  button, is in the progress popup (TDP-AREQ19).
- **Active-agent icons** come after the priority chevrons, before the
  separator. Each
  is no larger than the header's other icons (default: 16 px; operator may
  revise) and is drawn as a plain role-colored glyph, without the ring and
  pulse decorations of 2026-11-18.
- **Icon buttons after the separator**: **Share** and **Open in IDE**, with the
  same size, shape and hover style as each other and as the priority control
  (TDP-AREQ5). Open in IDE uses an icon that reads as "open in an editor" (a
  code-editor glyph; default; operator may revise). The Share popup has a
  **Download** section: Markdown and HTML of the GUI view, and plain text
  instead of Markdown when the TUI view is shown (operator, 2026-11-18: "When
  the terminal is selected, the markdown becomes txt").
- Every popup the row opens (priority menu, Share, Open in IDE, the progress
  popup, search completion) is anchored to its control and has the shared popup
  look of [WebUI-PRD.md → WUI-AREQ2](WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page).
- _Observed by:_ a component test of the header's ordered `data-testid` slots
  on each page kind (branch-only slots absent on a Manager conversation); the
  TDP-AREQ9 overlap test on the single row; a component test of the Share
  popup's Download formats per view.

### TDP-AREQ19: The pie opens an anchored progress popup headed by the branch name

✓ Implemented (`TaskProgressViewer`, anchored under the pie of the top bar
and of the sidebar rows; `MilestoneTracker`'s Overall Progress with both
ratios). Operator requests of 2026-11-18 and 2026-11-19. The operator: "I way to
visualize the progress in a popup window is already defined by clicking the
progress indicator pie icons."; and on 2026-11-19: "I think the branch name can
appear in a top row of the dialog being displayed when I click the pie
indicator in the top bar. Instead of repeating the title there, we can put the
branch name with a copy button on the row where the [Milestones | Sessions]
buttons reside. This dialog should not be full screen. It should appear as the
other popup dialogs triggered from the top bar."

- Clicking a pie (in the top bar or on a sidebar row) opens the progress popup
  (the Task Progress Viewer) anchored below the pie, like the Share popup, never
  full screen. `Escape` or a click outside closes it and returns focus to the
  pie.
- Its top row holds the branch name (monospace, selectable) with a copy button
  that copies exactly the branch name, and on the same row the
  **[Milestones | Sessions]** switch. The title is not repeated in the popup.
  For a page with no branch (a Manager conversation) the row holds only the
  switch.
- **Milestones** shows the branch's milestone progress (the campaigns, their
  milestones and states), under an **Overall Progress** bar whose percentage
  is the pie's (deliverables checked over all, else milestones; WHOME-AREQ8)
  with both ratios under it, "9 of 19 deliverables · 0 of 3 milestones"
  (operator, 2026-11-24: "We should probably print both milestones and
  deliverable rations in tooltips and detailed progress popups."). This popup is the only place the sidebar's pages show
  milestone progress (no sidebar section, WHOME-AREQ2). **Sessions** shows the
  branch's sessions; choosing one opens it.
- _Observed by:_ a component test (anchored, not full screen, the branch name
  and copy, no title, the switch); a Storybook story where the stand-in serves
  the progress and records the copy.

### TDP-AREQ20: The search box completes in a dropdown below it

✓ Implemented (`TopBarSearch` in `PageTopBar`, and in the app's `Navbar`).
Operator request of 2026-11-19: "Clicking the search input box should also
not trigger the current full screen modal. Instead, a popup with completion
results should appear below the search box as the user types."

- Clicking or focusing the top bar's search box opens no modal and no overlay.
- As the operator types, a popup anchored below the box lists completion
  results from an injected search service (the scopes of
  [WebUI-PRD.md → Search Bar](WebUI-PRD.md#dashboard-layout); Storybook serves
  them from a stand-in). `↑`/`↓` move, `Enter` opens the highlighted result,
  `Escape` closes the popup (a second `Escape` leaves the box; Tab or leaving
  the box closes it too); with an empty query the popup is closed. Mod+K
  focuses the box, except inside a text field or the terminal.
- Below 1024 px the box rests as a 28 px square with the search glyph and
  widens to 14 rem while it has the focus; from 1024 px it is an 18 rem box.
- The box's background is the shared filter-box background (WebUI-PRD.md
  WHOME-AREQ9); the popup has the WUI-AREQ2 look.
- _Observed by:_ a component test of the keyboard contract and that no
  full-screen element is mounted; a story whose stand-in answers as the
  operator types.

<a id="tdp-areq21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox"></a>

### TDP-AREQ21: The status bar is one line: global shortcuts and the inbox on the left, contextual shortcuts on the right

☐ Proposed (operator, 2026-11-18 and 2026-11-19). Built except: the task page's
bar still holds the Session and Fork selectors when the task has several
sessions or forks, and the Playwright check at 360, 768 and 1280 px is not
written. The operator: "A lot of the
other buttons that currently appear in the top bar can be moved to the status
bar at the bottom (e.g. the number of halts prevented, snapshots recorder (only
when relevant)"; "We don't need to indicate "Agent Cloud Code" in the status bar
at the bottom [...]. We don't need to set priority from the status bar because
we have the control in the top bar. We don't need to have the "Starting point"
chips [...]. We don't need the launch editor picker in the status bar as well.
Thus, the status bar gets back to being a single line as before"; on "4 docs":
"What is this? it should be removed."; "let's try placing the prev <inbox> next
buttons in the bottom status bar, right aligned"; "I think the inbox control in
the status bar is a keeper and we can show the keyboard shortcuts for the Prev
and Next buttons [...]. My intention is that the status bar should be a single
row. [...] As the screen gets narrower, only the inbox control should remain the
footer."; "In the status bar "New task" should be renamed to "New
conversation""; and on 2026-11-19: "It should get back to displaying the
keyboard shortcuts in three groups (left, middle, right) as it did before. It
has gained a branch name [...]. There should not be a feedback required
indicator in the status bar. [...] We need to change the shortcuts for
prev/next to something that would work from a focused input box (e.g. an event
using a modifier key, so it can bubble up in the DOM). When we draw the
shortcuts in the status bar, we should put the shortcut before Prev and after
Next."

The status bar of the home, Manager conversation and task-details pages is one
row, never two. Important global shortcuts are on the left and the changing
contextual shortcuts on the right (the arrangement of the second amendment
below, which replaced the three groups of the reference design's footer,
[WebUI-PRD.md → Keyboard Shortcuts Footer](WebUI-PRD.md#keyboard-shortcuts-footer)):

- **Left (global), in this order:** the inbox's bell with the count of waiting
  items; `⌥] Next in inbox`, disabled when nothing waits; ☐ **Inbox by voice**
  with the microphone icon (16 px, the icon set's `mic`), a toggle that starts
  and ends the inbox voice mode
  ([WebUI-PRD.md → WCALL-AREQ6](WebUI-PRD.md#wcall-areq6-inbox-by-voice-turns-the-inbox-voice-mode-on-and-off-statusproposed)),
  disabled when nothing waits, as Next in inbox is (proposed: call-surfaces
  question 1, D3 (a), approved 2026-11-27 by Zahary Karadjov; reviewed by
  ux-home). Being
  disabled when nothing waits applies only to turning the mode on; while the
  mode is on, the toggle stays enabled, so it can always end the mode, even
  after the last item is answered. While on, it shows as pressed
  (`aria-pressed="true"`), in the on style of the status bar's other toggles,
  and its label or tooltip reads "Inbox by voice: on". The toggle in the bell
  dropdown's header mirrors it: the same state and the same action (_Approved 2026-12-17 by ZK (inbox voice brief event and toggle)._);
  `⌘N New conversation` (it replaces "New task"); `⌘? All shortcuts` (the existing
  shortcut-help key), which opens the list of every shortcut. Ctrl replaces ⌘
  and Alt replaces ⌥ on Linux and Windows. With no waiting item the bell has
  no number. The bell's badge never overlaps a neighbour.
- **Right, right-aligned (contextual):** the shortcut hints of the focused
  element.
- **Every shortcut shown is also a button.** Clicking a hint, global or
  contextual, does what its key does; each is focusable, has a visible hover
  and focus state, and is announced as a button with its shortcut. A hint
  whose action does not apply right now is disabled, not hidden.
- **Text size.** Every hint is set at the status bar's base size (default
  12 px).
- **Not in it:** a Prev button and a "Your input needed" label, the
  recorded-changes chip, the cost, context and halts chips (all in TDP-AREQ24),
  the agent chip, the priority control, starting-point chips, the
  launch-editor picker, a "N docs" item, the branch name, a feedback-required
  indicator and the session selectors.
- **Next and Prev keys.** Alt+] is Next in inbox and Alt+[ goes back to the
  previous item (⌥] and ⌥[ on macOS); Alt+[ has no button and is listed in the
  help. Both are matched on `KeyboardEvent.code` (`BracketRight`,
  `BracketLeft`) so the layout and macOS's Option characters do not matter,
  handled by a keydown listener that receives events bubbling from focused
  inputs and text areas, so they work while typing. The bare `[` and `]` keys
  no longer navigate
  ([Inbox-Prioritization.md](Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell)
  is amended to match); the shortcut registry, the help and the tests name the
  new keys.
- **Narrow.** As the page narrows, the contextual hints go first, then Inbox by
  voice, then New conversation, then All shortcuts; the bell and Next in inbox
  always stay.
  The row never wraps.
- ☐ Amended (operator, 2026-11-19, later): "The text in the status bar is a bit
  too small for the non-inbox shortcuts. We can try a different more obvious
  design for the inbox stating something like "Your input needed: [bell with
  number] [Prev] [Next]"." The shortcut hints are set at the status bar's base
  size (default 12 px, the inbox group's size). The inbox group reads
  `Your input needed: [🔔 N] [⌥[ ‹ Prev] [Next › ⌥]]`, with Prev and Next as
  visible buttons and the shortcuts still before Prev and after Next. With no
  waiting item it reads "No input needed", the bell has no number, and Prev
  and Next are disabled (default; operator may revise). The bell's badge never
  overlaps a neighbour. The recorded-changes chip leaves the status bar; it is
  in the instructions card's indicator group (TDP-AREQ24).
- ☐ Amended again (operator, 2026-11-19), replacing the arrangement above:
  "I still think the inbox controls are not quite perfect, so let's try one
  more arrangement. I think we can put the bell on the right edge of the
  status bar and show only few shortcuts that follow it: _) Switch to next
  item waiting for input (can we make this shorter?)_ New conversation .
  We'll make the other shortcuts right aligned. The logical rule is that
  important global shortcuts go to the left, changing contextual shortcuts
  go to the right." Following the stated rule, the bell is at the **left**
  edge (reading "right edge" as a slip; operator may revise).
  - **Left (global):** the bell with its count, then `⌥] Next in inbox` (disabled when nothing waits;
    operator on "Next input": "very unclear"), then `⌘N New conversation`
    (Ctrl on Linux and Windows).
    After them, `⌘? All shortcuts` (Ctrl on Linux and Windows; the existing
    shortcut-help key), which opens the list of every shortcut (operator: "I
    guess show all shortcuts is an important global shortcut").
  - **Every shortcut shown is also a button.** Clicking a hint (global or
    contextual) does what its key does; each is focusable, has a visible
    hover and focus state, and is announced as a button with its shortcut
    (operator: "All shortcuts displayed in the statusbar should also act as
    buttons (right now All shortcuts isn't)"). A hint whose action does not
    apply right now is disabled, not hidden.
  - **Right-aligned (contextual):** the focused element's shortcut hints.
  - The "Your input needed" text and the Prev button leave the bar. Alt+[
    still goes to the previous item and is in the help.
  - **Narrow:** the contextual hints go first, then New conversation, then
    All shortcuts. The bell and Next in inbox stay.
  - _Observed by:_ a component test of the order and the drop order; stories
    with 0, 1 and 12 waiting items.
- ☐ Amended (operator, 2026-11-25): asked whether the inbox item's place
  should show below 1536 px, where the footer hides the page's `start` group
  and with it the item strip ("Inbox · Normal priority · … · 1 of 3"), the
  operator answered "yes": below 1536 px, when the start group is hidden, a
  compact "1 of 3" shows next to the bell, with the item's reason on hover and
  on focus. It shows only while an inbox item is current (when the strip would
  say "n of N"), hides from 1536 px (`2xl:hidden`, the strip's breakpoint, so
  the two never show together), is keyboard-focusable, is named "Inbox item
  1 of 3: <reason>", and its tooltip reads "Inbox · <reason>"
  ([Design-System/WebUI/status-bar.md](Design-System/WebUI/status-bar.md)
  STAT-22).
  - _Observed by:_ a component test that the compact position renders in the
    footer while an item is current and not otherwise, that its tooltip and
    accessible name carry the reason, and that its class is `2xl:hidden`
    against the strip's `hidden 2xl:flex`.
- _Observed by:_ a component test of the order of the global hints, the
  contextual hints' alignment, the absent items and the drop order; a
  component test that every hint is a button doing what its key does; stories
  with 0, 1 and 12 waiting items; a test that Alt+] dispatched from a focused
  `<textarea>` navigates Next and that a bare `]` there types a bracket; a
  Playwright test at 360, 768 and 1280 px that the bar is one line and that at
  360 px only the bell and Next in inbox are visible.

### TDP-AREQ22: Outstanding feedback requests are rows at the top of the central column

✓ Implemented (`OpenQuestions`, `QuestionStrip`, `FeedbackResponse`,
`FeedbackFullScreen`; the `Pages/TaskDetailsQuestions` stories). Operator
requests of 2026-11-18 and 2026-11-19. The operator: "The feedback
requests should not appear in the sidebar. They are typically rendered in the
central column when I switch between the inbox items. If the current session
has active feedback requests, they should appear as clickable rows [...]
(clicking the row opens the feedback form)."; and on 2026-11-19, revising the
place: "I've changed my mind and the collapsed outstanding requests should be
placed at the very top of the central column. This way, they don't move the
content in the central column when expanded."; "The feedback forms can use rich
agent-written HTML as described in the specs, so make such examples. There
should also be a way to visualize mockups or screenshots in full screen from an
opened feedback request/question item."

- **Questions, from the user's side.** The UI calls open feedback requests
  **questions**: a row is labelled "Question" (an `information` request
  "Notice"), followed by who asks (the session or agent name) and the
  request's title. "Feedback request" stays the name in the specs, the API and
  the code.
- **Rows at the very top.** Each open feedback request of the shown session is
  one collapsed row at the very top of the central column, above the feed or
  the terminal, in the inbox's order. Clicking a row (or Enter or Space on it)
  opens it in place: the row grows into its feedback form, its header (the
  row) staying where it was and the form growing under it, the rows after
  it moving down with it. The grown strip lies over the column and stops
  above the Instructions Card: the feed, the terminal and the card do not
  move. `Escape` or the row again collapses it into the row (the operator,
  2026-11-25: "these popups can have more visual continuity with the
  collapsed rows of the feedback-requests/question, so the
  expansion/collapsing of the popup looks more natural";
  [feedback.md FB-26..FB-28](Design-System/WebUI/feedback.md#3-layout-and-density)).
- **Too many questions.** The rows take at most three row heights (default;
  operator may revise). With more, the strip's header reads
  `Questions 1–3 of N` with ‹ and › buttons that page by whole pages of three,
  and an "All N" button that opens a popup list of every question to jump to.
  Opening a question shows its page, and the open form gets the rest of the
  column.
- **Nowhere else.** Feedback requests are not in either sidebar
  ([Task-Details-Review-Sidebar.md → RS-AREQ12](Task-Details-Review-Sidebar.md#rs-areq12-feedback-requests-are-not-in-the-sidebar))
  and the status bar has no feedback indicator (TDP-AREQ21).
- **Inbox navigation.** When Next in inbox (or Alt+[ back) lands on a feedback
  request, the page shows it in the central column with its row opened, the
  strip paged to it.
- ✓ **A request with no session** (built 3b9b134366; operator, 2026-12-04, ah-manager-questions
  q6: "the agent activity feed may be displayed empty, with no instructions
  composer"). A request that names no session, such as a human-response wait's,
  is a row of its task's page. The page opens for a task with no session: the
  rows and the open form work as above, while the parts that need a session
  are empty or absent. The activity feed is shown empty, and there is no
  Instructions Card, no terminal, no live-agents pill, no TDP-AREQ26 glyphs
  and no running-items line; the right sidebar opens on the first of its tabs
  that has content, as always (RS-AREQ1). The empty feed says why in one line:
  "No session yet. This task waits for your answer." Once answered, the row
  goes; when the task then starts a session, the page shows that session as
  usual. Until then, Next in inbox moves on. The page is the task's own URL;
  it needs no session id.
  _Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._
- **Rich agent-written content.** The form renders the request as
  [Agent-Feedback.md](Agent-Feedback.md) specifies: its type and options, and
  the agent-prepared HTML, images and videos from the request's content
  directory in a sandboxed iframe under the CSP and the `postMessage` protocol
  defined there (§ Iframe rendering and the `postMessage` protocol). It is the
  surface [Design-First-Product-Development.md](Design-First-Product-Development.md)
  Stage 1 delivers mockups through. ([Manager-Agent.md](Manager-Agent.md)
  defines who raises requests and how they are routed, not their content.)
  The Storybook stand-ins include such requests: mockups, tables, images and
  option choices, an interactive `custom_form` that plots data, a comparison
  of three rendered designs, a confirmation carrying a diff and a diagram, an
  `information` request with a video, and a submit that succeeds or fails.
- **Full screen for everything presented.** From an opened request, every
  attachment (mockup, screenshot, image, video) and the `custom_form` itself
  opens full screen in a lightbox, as
  [Agent-Feedback.md → WebUI presentation](Agent-Feedback.md#webui-presentation)
  specifies; `←`/`→` move between the request's items and `Escape` closes it.
- _Observed by:_ a component test that opening a row leaves the feed's and the
  card's bounding boxes unchanged; a component test of the lightbox keys; a
  story per rich-content example; a component test that Next onto a feedback
  request opens its row and pages the strip to it; ✓ a component test that a
  task with no session renders the rows and the open form, the empty feed's
  line, and no card, terminal, pill or glyphs
  (`webui/app/src/pages/__tests__/task-details-sessionless-task.test.tsx`).
  _Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._
- ✓ Amended (operator, 2026-11-19, later; built):
  - **Wording from the user's side.** "The "FEEDBACK" label feels a bit
    strange to me. We describe the feature as "feedback requests", but this is
    from the perspective of the agent. The perspective of the user is that
    there is a new question from the agent." The UI calls them **questions**:
    each row is labelled "Question" (an `information` request is a "Notice"),
    followed by who asks (the session or agent name) and the request's title.
    "Feedback request" stays the name in the specs, the API and the code.
  - **Too many questions.** "The UI should somehow handle the degenerate case
    where there are way too many requests to fit the screen (or to leave room
    for the actual form when displayed)." The rows take at most three row
    heights (default; operator may revise). With more questions, the strip's
    header reads `Questions 1–3 of N` with ‹ and › buttons that page by
    whole pages of three, carousel-like, plus an "All N" button that opens a
    popup list of every question to jump to. Opening a question shows its
    page. The open form gets the rest of the column, and Prev and Next of the
    inbox page the strip to the question they land on.
  - **Richer agent-written content.** "The agent working on a particular
    session can design something very custom when presenting the user with an
    input request. It can for example, plot some data, ask the user to choose
    between several visual designs, etc." The stand-ins demonstrate, through
    the content and protocol of
    [Agent-Feedback.md](Agent-Feedback.md#webui-presentation):
    - an interactive `custom_form` that plots data and updates the plot from a
      control;
    - a variant comparison of three rendered designs with annotations;
    - a confirmation carrying a diff and a diagram;
    - an `information` request with a video.
  - **Full screen for everything presented.** Every attachment and the
    `custom_form` itself opens full screen (Agent-Feedback.md § WebUI
    presentation), not only images.
  - _Observed by:_ a component test of the paging (12 questions: four pages of three,
    "All 12" lists them, Next onto the 7th shows page 3); a story with many
    questions; a story per rich example above.

<a id="tdp-areq23-the-central-column-is-a-cardless-chat-feed-on-one-background"></a>

### TDP-AREQ23: The central column is a cardless activity feed on one background

✓ Implemented (the activity feed of
[activity-feed-gui.md](Design-System/WebUI/activity-feed-gui.md) FST-B-\*,
the one background and the quiet scrollbars since 5a63a90c6e). Operator
requests of 2026-11-18 and 2026-11-19. The operator: "Back when I
spent some time working on the design on the task details page, I had created
some designs for the actual activity feed that were "cardless". The content
looked a bit more like a modern chat app with the operators and agent messages
appearing with a leading avatar. Some of the way we display shell pipelines,
etc, were also a bit more refined."; "the chat will feature an avatar-like
indicators that indicate the model family through its logo (size of model can
be color coded perhaps or a tooltip on hover can show it)"; and on 2026-11-19:
"In the original design, we used a consistent background color with very
subtle borders between the sections. The scrollbars rails were disappearing
into the background and I think the scrollbars were completely auto-hidden when
the mouse in not over the relevant section."

- **Cardless feed.** The GUI view renders the activity feed (not "the chat":
  operator, 2026-11-24, FST-B-56) with no card border around a message, as in
  the reference design (the Storybook design of April 2026, intro of this
  spec, and the Activity Card Types of
  [WebUI-PRD.md → Task Details Page](WebUI-PRD.md#task-details-page)). An
  avatar is drawn only where the author or the model changes, floated at that
  entry's top-right with the text wrapping around it, with no avatar column
  ([FST-B-36](Design-System/WebUI/activity-feed-gui.md); operator,
  2026-11-23: "Didn't one your previous designs somehow rendering the avatars
  inline only where they are needed?"); a human message is its bubble and its
  avatar, with no leading name (FST-B-40). Shell
  commands use that design's unified command display (status-colored command
  names, inline pipe byte counts, no separate pipeline badges).
- **Model-family avatar.** An agent message's avatar is the logo of its model's
  family; the model's full name and size are in a tooltip on hover (default of
  the operator's two options; operator may revise). The status bar shows no
  agent chip.
- **One background.** The central column and the other sections of the shell
  (the sidebars, the top bar, the status bar) share one background color, and
  sections are separated by very subtle borders (one low-contrast 1 px border
  token), not by differing fills.
- **Quiet scrollbars.** Every scroll area of the shell uses one shared style:
  the track (rail) has the background's color, and the thumb is hidden while
  the pointer is not over that scroll area (shown on hover and while
  scrolling).
- _Observed by:_ stories of the feed per message kind compared with the
  reference design; a unit test that every scroll area of the shell carries the
  shared scrollbar class.

### TDP-AREQ24: The Instructions Card's bottom row: the view switch, the indicator group and the composer buttons

◐ Implemented except the Playwright checks at card widths and of the
group's position across the three views (the bottom row of
`TaskDetailsPageView`, `InstructionsCard`, `ModelSwitchDialog`,
`LlmTrafficTab`; component tests in task-details-top-bar.test.tsx). Operator
requests of 2026-11-18 and 2026-11-19. The operator: "The LLM
Traffic button should also be displayed there as a third option."; "The Rich
Text / Terminal / LLM Traffic toggle can be placed at the bottom of the
instruction card. When I choose Terminal or LLM traffic, the bottom row stays,
but the rest of the instruction input box disappears (the focus is moved to the
terminal where it's own input box will receive my input). The rest of the
bottom row has the dollar spend indicator and the context indicator (with
similar purpose as the currently implemented ones in the TUI session viewer.
Clicking these indicators brings similar popup menus as in the TUI session
viewer. The choice of agents is nested inside the popup menu for the money
spend. [...] When the Rich Text mode is selected, the instructions composer
should feature the typically used controls for attaching files, recording a
voice message, etc. These go to the right edge just before the send/go
button."; and on 2026-11-19, superseding "Rich Text" (2026-11-18) and the left
and right placement of the two indicators: "In the instructions card, we can
change the labels to GUI, TUI and RAW LLM. We can create a group for the spend
indicators and the context usage and position them in the center. The context
indicator can become a pie as well to make it smaller (it can have text in a
tooltip only on mouse over). We can add N halts prevented to this central group
of indicators."; "When the instructions card is squeezed, it drops the
indicators in the middle" / "No, I meant that they should be dropped".

- **The view switch** at the left of the bottom row has three options,
  labelled **GUI** (the activity feed, formerly "Activity" and "Rich Text"),
  **TUI** (the terminal) and **LLM** (the LLM traffic,
  [WebUI-PRD.md → LLM Request Viewer](WebUI-PRD.md#llm-request-viewer)). In TUI
  and LLM the card collapses to its bottom row; in TUI the terminal takes
  the focus. ✓ Amended (operator, 2026-11-23; built): the GUI choice is drawn
  `[[E] GUI]`, with the current GUI style's initial in a nested, slightly
  tinted box in front of the label (amended 2026-11-24; it followed the
  label before) that opens the GUI style menu
  ([Executive-Turn-Summary.md → ETS-AREQ2](Executive-Turn-Summary.md#ets-areq2-the-e-gui-control));
  the box is never dropped when the card is squeezed.
- **The central indicator group**, centered in the row, is chips with the
  WebUI's usual rounded chip border (amended, operator, 2026-11-19: "The
  money spend indicator should name the model outside of the popup as well I
  think. Chips like [model name | prices context] [N halts prevented] (if there
  is space) with the typical rounded borders that we use."):
  `[ <model> | <spend> <rate> <context pie> ]`, `[ N halts prevented ]` and
  `[ N changes recorded · S ]`. The order, model · spend · context · halts
  prevented · changes recorded, is also the order of the TUI session viewer's
  status bar
  ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)).
  - **The model name** is the main session's current model. Clicking it opens
    the **model selection dialog** (below).
  - **The spend** is the cost and the spending rate of
    [WebUI-PRD.md → WPAR-AREQ1](WebUI-PRD.md#wpar-areq1), shown separately as
    the TUI shows them (the aggregate, then the rate). Clicking it opens
    the spend popup, the TUI session viewer's cost popup
    ([Session-Viewer-Status-Bar.md → Popups](Session-Viewer-Status-Bar.md#popups)).
    It breaks the spend down per model, including the sub-agents', since a
    sub-agent may use a different model than the main session ("When I click
    on the money spent, the shown dialog will still show me the spend of
    sub-agents per model since sub-agents may use a different model").
    Money in it follows [WUI-AREQ1](WebUI-PRD.md#wui-areq1): the session's
    cost is the **Real cost** (subscription-equivalent dollars, the
    subscription requests' share of the plan price), with the
    **API-equivalent cost** labelled under it and, when the two differ,
    **Saved vs API rates** (or **Cost more than API rates**). The per-model
    table is headed **By model, with the sub-agents (API-equivalent)**: its
    dollars are API-rate equivalents, and the heading's tooltip says so in the
    cost popup's words.
  - **The context pie** is the context indicator drawn as a small pie whose
    figure is only in its tooltip ([WPAR-AREQ2](WebUI-PRD.md#wpar-areq2)).
    Clicking it opens the context breakdown popup.
  - **N halts prevented**
    ([Prevented-Halts-Metric.md](Prevented-Halts-Metric.md)), its count served
    by an injected service, with no symbol before N, is shown only when at
    least one halt was prevented and the row has room for it.
  - **N changes recorded · S** (the recorded changes and their disk space),
    with no symbol before N, is shown in the cases the TUI's Changes segment
    is (snapshots enabled, SVSB-AREQ1) and when the row has room for it. It is
    the first thing dropped as the card narrows, then halts prevented, then
    the spending rate.
  - Every popup and the dialog are anchored to their chip with the WUI-AREQ2
    look, and are served by injected services with Storybook stand-ins. The
    stand-ins cover: the model catalog per agent software, a model switch, an
    agent switch with its confirmation, a refused switch, and per-model spend
    with sub-agents.
- **The model selection dialog** changes the model of the **main** session.
  The operator: "By default the model selection dialog makes it easier to
  switch the model without switching the agent software, but agent harbor also
  allow the switching of the agent software by getting a confirmation from the
  user that the session will be stopped and resumed and some tool history
  fidelity might be lost."
  - By default it lists the models the session's current agent software
    offers. Choosing one switches the model in place
    ([Agent-Session-Supervision.md → 7.5 In-place agent/model transition](Agent-Session-Supervision.md#75-in-place-agentmodel-transition)),
    without stopping the session.
  - A secondary choice switches the agent software, with a model of that
    agent. Before it acts, the dialog asks for confirmation, stating that the
    session will be stopped and resumed under the other agent, and that some
    tool-history fidelity may be lost. This is the restart-backed profile
    transition of § 7.5, whose fidelity preflight supplies what the
    confirmation says. A refused or failed switch is shown in the dialog, and
    the session keeps its model and agent.
  - The choice of agents is in this dialog, not in the spend popup.
- **The composer buttons** (GUI only), at the right edge just before **Go**:
  attach files, record a voice message, and the launch options. Their box
  keeps its width in every view, so switching between GUI, TUI and LLM
  never moves the indicator group: in TUI it holds **Watch only**, in LLM
  it is empty.
- **Squeezed, the group is dropped.** As the card narrows (container queries
  on the card), changes recorded goes first (below 960 px), then halts
  prevented (below 740 px), then the spending rate (below 600 px); below
  440 px the whole central indicator group is hidden, so the view switch and the composer buttons keep their
  room; the row never wraps or clips.
- _Observed by:_ a component test of the labels and of the collapse in TUI and
  LLM; a Playwright test at card widths of about 360, 480 and 640 px and
  full width that the row is one line, nothing is clipped and the group is
  hidden exactly when it would not fit, the changes chip first, then the halts
  chip; a Playwright test that the group's bounding box is the same in the
  three views at 1280 px; a component test
  that the model dialog switches the model in place and asks for confirmation
  before switching the agent software; stories whose stand-ins serve the halts
  count, the popups, per-model spend with sub-agents, and the model dialog's
  states.
- ✓ Amended (operator, 2026-11-19, later; built):
  - **Order.** The group reads model · spend · context · halts prevented ·
    changes recorded, the order of the session viewer's status bar in the TUI,
    which is reordered to match
    ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)).
  - **Halts.** The chip is `N halts prevented`, with no shield-like symbol in
    front of N, in the GUI and the TUI.
  - **Spend** shows the aggregate and the rate separately, as the TUI does:
    "The spend indicator in the TUI has both aggregate value and rate
    displayed separately. I think this is useful."
  - **Changes recorded** is a chip in the same group as halts prevented, shown
    in the same cases as the TUI's Changes segment (snapshots enabled,
    SVSB-AREQ1): "It's also not always displayed in the first place (the modes
    are already implemented correctly in the TUI session viewer)". It replaces
    the status bar's recorded-changes chip (TDP-AREQ21). It reads `N changes
recorded · S`, with no symbol in front ("N changes recorded also doesn't
    need the special clock-like symbol"), in the GUI and the TUI.
  - **Squeezed,** changes recorded goes first ("it should go out first when
    there is no space"), then halts prevented, then the whole group.
  - **Stable position.** Switching between GUI, TUI and LLM does not move
    the indicators: "When I switch between GUI, TUI and RAW LLM, the cost
    indicators move around which is not ideal. It can be prevented by adding
    empty placeholder content on the right edge that takes the place of the
    buttons". The composer buttons' box keeps its width in every view, empty
    where the view has no buttons. In TUI that box holds **Watch only**
    (operator: "The "watch only" button can be placed in the place of the
    instruction card buttons in TUI mode"); in LLM it is empty.
  - _Observed by:_ a Playwright test that the group's bounding box is the same
    in the three views at 1280 px, and a component test of the drop order.

> **Feed presentation (2026-11-19).** Which events the GUI feed hides,
> coalesces and merges, and its verbosity knob, are specified once for the
> GUI and the TUI in [Activity-Feed-Presentation.md](Activity-Feed-Presentation.md).

<!-- model names -->

**Model names (operator, 2026-11-19).** "We should be able to translate the
technical ids of the models to a user friendly name like GPT 5.1 Codex." Every
place the WebUI or the TUI names a model shows its friendly name, from one
shared mapping (family rules plus an exceptions table, date suffixes and
provider prefixes dropped, the full id in the tooltip). The agent rows'
sender is the model that produced the event, else the session's model, never
a hard-coded name; a stand-in's session takes its agent and model from the
recording it replays.

### TDP-AREQ25: The feed follows new content only while it is at the bottom

✓ Implemented (`createStickToBottom` in
webui/shared/src/lib/stick-to-bottom.ts, used by the task page's
`ActivityFeed` and the home page; its unit tests in stick-to-bottom.test.ts).
Operator report of 2026-11-19, from Storybook, where scrolling up in the
central column kept snapping back to the bottom.

The central feed (the GUI view on the task-details page, the home page and the
Manager conversation page) is in **follow** mode only while it is scrolled to
the bottom: new content then keeps the newest content in view. Any scroll up by
the user (wheel, touch, keyboard, dragging the scrollbar) clears follow mode
immediately, and new content then never moves the view; it also cancels a
programmatic scroll still under way. Only a scroll by the user that reaches the
very bottom (within 1 px by default, which the first step of a smooth scroll
up cannot meet; operator may revise) restores follow mode. Content growth and the page's own programmatic scrolls, a smooth
scroll still under way included, never clear it and never restore it. It is
implemented once, in the shared follow-the-bottom helper (`createStickToBottom`)
that every feed uses.

- _Observed by:_ a unit test of the follow state (user scroll up clears it,
  growth and programmatic scrolls do not, reaching the bottom restores it); a
  Storybook story whose stand-in streams content, in which a scroll up stays
  put while content arrives.
- ✓ Amended (operator, 2026-11-19, later; built): "Sometimes it races with the scroll
  up events and prevents my scrolling." Follow mode is restored only when a
  scroll by the user reaches the bottom. The page's own scrolls, including a
  smooth scroll still under way, never restore it. A user scroll up cancels a
  programmatic scroll in progress. _Observed by:_ unit tests of a scroll up
  followed by a scroll event a few pixels above the bottom, of a scroll up
  during a smooth scroll to the bottom, and of content arriving after a scroll
  up.

- ✓ Amended (operator, 2026-11-19; built): "I don't think we need both the
  "Auto-follow paused" indicator and the "Jump to latest" button. The button
  is enough to signify that auto-follow is not enabled and jumping to latest
  should restore the auto-follow behavior. This button is too transparent
  right now". While follow mode is off, the only sign is the **Jump to latest**
  button, with the count of unseen events. A click scrolls to the bottom and
  restores follow mode. The button is opaque, on the popup surface, so text
  behind it never shows through. Amended (operator, 2026-11-23): "The Jump to
  latest button is currently too long and obscrures too much of the content.
  Making it smaller would be apprecaited." It is a small round icon button
  (32 px, a down arrow, no text label) in the feed's bottom-right corner, the
  unseen count a badge on its corner, its words ("Jump to latest (N new)")
  the tooltip and the accessible name
  ([activity-feed.md FEED-51](Design-System/WebUI/activity-feed.md)).

### TDP-AREQ26: Next shows the question's form first, and the top bar pairs the Manager with the agent it asks for

☐ Approved 2026-11-27 by ZK (ah-manager-questions q2); not built.
The operator: "what I see on my screen immediately after clicking the next in inbox button is
the special HTML form prepared for the particular question (the one that shows when I expand
the feedback-request or question item)", and "draw in a special way the attached manager next
to the session that originally asked the question in the top bar where we display the active
sessions. Then I can interact with the top bar to switch the currently displayed transcript."

- **The form first.** When **Next** lands on an item with a question, that question's row
  (TDP-AREQ22) is already open as its form, with focus on its first control. For a Manager's
  reframed question
  ([Manager-Agent.md → FM-AREQ55](Manager-Agent.md#fm-areq55-the-manager-answers-reframes-or-passes-on-a-sub-agents-question-as-the-answering-modes-allow))
  the form also shows the original agent's question in its header, collapsed to its text and
  options, so both are on screen, with **Ask the agent's question instead** as a secondary
  button.
- **The asking session inside the form.** A reframed question's form embeds the asking
  session's activity viewer, so the operator sees the whole original session without leaving
  the question (operator, 2026-11-29: "When I land on a reframed question, what I need is a way
  to easily see the full original session asking the question. I've suggested seeing its
  terminal, but it could also be the agent harbor session activity viewer (it can offer the
  usual switch betwen GUI, TUI and LLM - just embedded somehow within the reframed question
  popup)").
  - It is the task page's own viewer, with the same GUI / TUI / LLM switch (TDP-AREQ11): the
    GUI feed, the session's terminal (attached with `mode=auto`), or the LLM view. Its links
    open in the files sidebar. The form mounts the same viewer component the central column
    uses, with a property for its embedded size; there is no second feed or terminal wrapper.
  - A session's terminal has one xterm on the page. When the embedded view shows the TUI of
    the session the central column also shows, the xterm moves into the form and the central
    column shows "Terminal shown in the question"; it moves back when the form closes. Only
    the focused one of the two sizes the PTY (TSIZE).
  - The embedded view has a fixed height, the larger of 320 px and 40% of the form's height,
    and scrolls inside. The wheel passes to the form when the view reaches its end. The view
    is one Tab stop: Enter goes into it, and Esc leaves it back to the form. Below 600 px it
    starts collapsed to a "Show <session>" row, so the question stays in view.
  - It opens on the view the operator last used, the GUI feed at first, scrolled to the
    asking question. It shows the session live, and the operator can talk to the agent there
    when the terminal view has input.
  - It can be enlarged to the form's full height or full screen, as the form's other content
    can ([Agent-Feedback.md → WebUI presentation](Agent-Feedback.md#webui-presentation)).
    Enlarging follows `ui.motion`, and Esc returns from full screen.
  - This is in addition to the top bar's pairing below.
- **The Manager beside the asker.** For a reframed question, the live-agents pill
  ([WebUI-PRD.md → Session Breadcrumbs](WebUI-PRD.md)) draws the Manager's event fork as a
  purple `MG` glyph directly before the asking session's glyph, the two on one shared tinted
  fill (the Manager group's tint, with no border of their own), with the tooltip "Manager,
  asking for <session>". Clicking either glyph switches the central column's transcript
  (feed, terminal or LLM view) to that session, and the Instructions Card follows it. The
  glyph whose transcript is shown has the selected fill; both glyphs are toggle buttons
  (`aria-pressed`), reachable by Tab, named "Show the Manager's transcript" and "Show
  <session>'s transcript". The asking agent's terminal is that session's TUI view
  (TDP-AREQ11). While the form shows the embedded session view, the central column shows the
  Manager's transcript, and its glyph in the pair is selected. When the form is collapsed or
  closed, the central column returns to the asking agent's transcript (operator, 2026-11-27).
  _Approved 2026-11-30 by ZK (ah-manager-questions, ux-home A)._
  - Each session on the page has its own terminal and LLM models, so the column's TUI and LLM
    views of the Manager show the Manager's own terminal and traffic, never another session's.
    A model opens nothing until its view is first shown, and is disposed when its session
    leaves the page. An asking session that isn't on this page, as on the Manager's own page,
    shows "Open <session>" instead. The page's session set is the focused session and, while a
    reframed question is shown, the Manager: at most two.
  - Watch only is kept per session: the column's box shows and changes the value of the session
    whose terminal the column shows. The Manager's terminal starts interactive, like every
    other terminal. _Approved 2026-12-02 by ZK (ah-manager-questions q5)._
  - When no Manager is live, the pill shows only the asker, and the embedded view stays in the
    column.
- **Composing.** While the Manager composes a reframed question, the original item's row shows
  "Manager composing" with a stop button, and the operator can answer the original meanwhile.
  The indicator, like the revealed follow-up questions below, follows `ui.motion` and
  `ui.motionSpeed`, and the form's height changes use the shared size-change helper
  ([Design-System.md → Motion](Design-System/Design-System.md#motion)).
- **What the Manager did.** The item shows "Answered by the Manager", "Reframed by the
  Manager", "Passed on by the Manager" or "Proposal by the Manager", and "Answered in the
  agent's terminal" when the operator answered an owned original in its session, each drawn
  as one chip with the `MG` glyph in the Design System's chip style. A passed-on item shows the
  Manager's note as one line of plain secondary text above the agent's question (no border and
  no left rule), and **Send draft** when it has a proposal.
- **Async feedback requests.** For an `async_feedback` item the asking agent has likely moved
  on (operator, 2026-11-27), so the form's embedded session view shows the session's history
  from the request's creation, not its live state. Under the form the central column shows the
  Manager's transcript when a Manager reframed the request, and the request's own question and
  attachments otherwise.
- **Related options** ([Agent-Feedback.md → Related options](Agent-Feedback.md#related-options))
  are drawn in the form: unmet options unavailable with their reason and a link that makes the
  needed choice, a choice that loses its requirement cleared with **Undo**, follow-up questions
  revealed one level deep, and a matrix where two questions are chosen together and it fits.
- _Observed by:_ component tests that Next opens the form with focus in it and that the
  paired glyphs switch the transcript and show which is selected, and that the embedded
  session view switches GUI / TUI / LLM without a second terminal; the Pages/TaskDetails
  stories, over stand-ins with no network, of a reframed blocking question, a reframed async
  request, a passed-on item with a proposal, the composing state, and the related-options
  cases (a two-question tree, a matrix with cells that cannot be chosen, an invalidated choice
  with Undo, and the phone-width fallback), listed in
  [Design-System/WebUI/feedback.md → Review groups and captures](Design-System/WebUI/feedback.md#9-review-groups-and-captures).

## The contraction record

A session started from a named starting point shows its **contraction record** in a **Contraction** card right after the STARTED event at the top of the activity timeline. The page reads it once per focused session from the admitted contract (`GET /api/v1/sessions/{id}/execution-contract`, `contract.contraction`; [Named Starting Points](Named-Starting-Points.md) § "A contracted session (NSP4)"), never polls it, and does not wait on it. The card names the starting point, its cache mode and the remaining repositories, and lists each removed repository with why it was removed, in the canonical words of the record (`removed <repository>: <reason>`, the reason being admission's `removalReasons[repository]`, else the record's `reason`); a session over the full selection reads "full selection: nothing removed". The removed and rebuilt artifacts are behind the card's expand control. A session without a contract (`404`), or without a contraction, shows no card. Covered by `webui/e2e-tests/tests/nsp5-task-details-contraction.spec.ts`.

## Re-evaluation against the story design (2026-11-05)

The operator prefers the Storybook page designs and asked that the page View
and ViewModel be shared by production and Storybook
([WebUI-Testing-Architecture.md § Page Views and ViewModels](WebUI-Testing-Architecture.md#page-views-and-viewmodels),
WTA-AREQ3 to WTA-AREQ9). What the `Pages/TaskDetailsPage` story already shows,
checked in `stories/Pages.stories.tsx` on 2026-11-05:

| Requirement                                         | In the story on 2026-11-05          | Status on 2026-11-06                                                                                                                                                                                                                                                                             |
| --------------------------------------------------- | ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| TDP-AREQ1 instant Next                              | No inbox strip or Next              | **Closed.** Warm pages, hidden and inert, mounted beside the page on screen; passes in a real browser (one frame, no request, same element). The warm terminal follows and takes input when shown                                                                                                |
| TDP-AREQ2 one top bar                               | One header row                      | **Closed.** One control row and one info row, one breadcrumb, no global navbar on the page                                                                                                                                                                                                       |
| TDP-AREQ3 story is the reference                    | It is the reference                 | **Closed.** The story renders the production View; a parity test fails if they differ                                                                                                                                                                                                            |
| TDP-AREQ4 no card under the terminal                | No terminal                         | **Closed.** The card is hidden and inert in Terminal and back in Activity, a question is answered in the terminal, and the terminal's bottom edge is the footer's top edge (real daemon)                                                                                                         |
| TDP-AREQ5 priority light                            | No priority control                 | **Closed.** The light, its menu and the keys 1 to 4 are in the shared header                                                                                                                                                                                                                     |
| TDP-AREQ6, 8 menu                                   | No hamburger                        | **Closed.** The hamburger menu holds every destination in the shared header; the portal navigation spec follows it                                                                                                                                                                               |
| TDP-AREQ7 activity strip                            | No timeline scrubber                | **Mostly closed.** The strip replaces the scrubber; idle spans, nearest event, popup, links and keyboard are tested in component tests. Open: the hover and link test on the live page and `activity-<event id>` anchors in the feed for the diff, summary and question links                    |
| TDP-AREQ9 chip overlap                              | The overlap was in the story itself | **Closed.** No header control overlaps at 360, 768, 1280 and 1920 px, checked on the story in a real browser                                                                                                                                                                                     |
| TDP-AREQ10 sidebars and the terminal                | No terminal                         | **Closed.** The font is fixed, the pane follows its column, the viewer's cols by rows are reported; checked on a real session                                                                                                                                                                    |
| TDP-AREQ11 view switch                              | No terminal                         | **Closed.** Same xterm, socket and timeline nodes in a component test, and in a real browser three round trips create no WebSocket and bring back the same nodes                                                                                                                                 |
| TDP-AREQ12 sessions list never empties              | No live session list                | **Closed.** The last good list survives refused and failed reads with a stale notice and Retry (component tests), and after fifty rapid Next presses the sidebar still lists its sessions (real app) (before the 2026-12-19 decision; refused reads now remove the refused sessions, TDP-AREQ12) |
| TDP-AREQ13 highlight follows the route              | No live session list                | **Closed.** The highlight is derived from the route parameter and moves with it (component test); after fifty presses the current item is the one the URL names (real app)                                                                                                                       |
| TDP-AREQ14 Next is a route change                   | No Next                             | **Closed.** Next is a client-side route change: forty presses are one document load, checked in a real app                                                                                                                                                                                       |
| TDP-AREQ15 no infinite animation under the terminal | No terminal                         | **Open.** The scoped CSS rule is in; the terminal cursor blink and the bench job with the 15 ms budget are the terminal work's                                                                                                                                                                   |

So adoption closes the header composition (`AREQ2`, `AREQ3`) and removes the
second implementation that let the designs drift; everything the story does not
show is built once, in the shared View, and appears in the story with the mock
services.

## Visual evidence

Each requirement lands with Storybook and live-page screenshots whose paths
are reported to the manager. The screenshots are not an assertion; the checks
above are.
