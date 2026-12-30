<!-- cspell:words HLTH PLCS tccutil hyprctl focuswindow WINDOWID fevil fadmin ccount guiassert executin shuold instructionscard WINBOX WNOTES INBP collaprsed anwering changable -->

## WebUI — Product Requirements and UI Specification

<!-- cspell:words underutilization PLCS cardless lightbox Autoplay Unpair -->

### Product Summary

The WebUI provides a browser-based experience for creating, monitoring, and managing agent coding sessions backed by the agent-harbor REST Service. It targets:

- Engineering teams running on-prem/private cloud clusters.
- Individual developers preferring a graphical dashboard over CLI.

### Goals

- Zero-friction task creation with sensible defaults and policy-aware templates.
- Real-time visibility into active sessions: status, logs, and artifacts.
- One-click launch into preferred IDEs (VS Code, Cursor, Windsurf) pointing at the per-task workspace.
- Governance: tenancy, RBAC, audit trail.

### Non-Goals

- Full web IDE. The WebUI integrates with external IDEs.
- Replacing VCS flows. It assists delivery (PR/branch/patch) but does not host repos.
- Showing API list prices as what a session costs. Money is shown in subscription-equivalent dollars, with API-rate equivalents only as labelled detail ([WUI-REQ1](#wui-req1)).

<a id="wui-req1"></a>
<a id="wui-req1-no-dollar-costs-in-the-ui"></a>

### WUI-REQ1: Money in subscription-equivalent dollars

**Amended (operator, 2026-11-25).** The requirement was "No dollar costs in
the UI" until 2026-11-25. The operator corrected it as a misunderstanding of
their words.

_Original decision_ (operator, 2026-10-13, given while specifying
[Inbox-Prioritization.md](Inbox-Prioritization.md)). The operator's own words
were not kept. The spec recorded them as this non-goal (commit `adfe8e81c5`,
2026-10-14):

> Showing money. Provider prices are API prices, and what a subscriber pays is
> not their sum; a separate plan will estimate the value a subscription
> delivers. Until then the UI shows time left, never a cost, and the stake
> below is an internal ranking weight only.

On 2026-11-06 it was recorded product-wide as "No dollar costs in the UI": no
WebUI or TUI surface showed a dollar value derived from API prices for a
session, a task or an inbox item, with time-based signals instead.

_The amendment_ (operator, 2026-11-25, verbatim, about the fleet dialog's
Token burn details):

<!-- cspell:disable -->

> The WUI-REQ1 seems to be a misunderstanding of my words. I've requested
> money figures to be converted to subscription-equivalent dollars in various
> places (this is relevant for example where you want to know how much a
> particular sessions costs - but even these indicators in the session viewer
> UIs have popups where API rate equivalents are displayed). In the particular
> popup here, I think the user alreayd knows how much they are paying for
> subscriptions. We can show this if there is room (the user may actually not
> know it if they have set up agent harbor to acquire new subscriptions
> automatically), but many users do care just exactly how much their
> subscription is saving them.

<!-- cspell:enable -->

The requirement:

1. **Where a cost matters, money is subscription-equivalent dollars.** A
   request served by a subscription costs its share of the plan's price for
   the quota it used: its API-equivalent cost divided by the dollar capacity
   of the plan's window, times the plan's price per window
   ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost)).
   A request served by an API key costs what it was charged at API rates. A
   session's cost is the sum over its requests
   ([LLM-Request-Capture.md § LRC-REQ2](LLM-Request-Capture.md#lrc-req2)).
   This is the **real cost** that the session cost chips show by default
   ([SVSB-REQ6](Session-Viewer-Status-Bar.md#svsb-req6)). It is an
   estimate, marked `~` and shown with its basis wherever it is broken down.
   An account with no estimate (no prior and no measurement, or no plan
   price) has no subscription-equivalent cost, and the surface says so
   instead of guessing.
2. **API-rate equivalents appear in detail popups, labelled.** What the same
   tokens would cost at the provider's API list prices may be shown in a
   detail popup or area, always labelled as an API-rate equivalent and never
   as spend. The session viewer's
   [cost popup](Session-Viewer-Status-Bar.md#cost-popup) already does this:
   it shows the real and the API-equivalent figure side by side.
3. **Savings are a legitimate figure.** "Your subscriptions saved $X vs API
   rates" over a span is the API-rate equivalent of the tokens the
   subscriptions served, minus the subscriptions' price for that span (each
   plan's `plan_price_usd_month` prorated to the span). A negative result
   says the subscriptions cost more than API rates would have, in those
   words.
4. **The subscription price may be shown where there is room.** The user
   usually knows it. They may not when Agent Harbor buys subscriptions
   automatically ([Remedies.md → Spend authority](Fleet-Balance/Remedies.md#spend-authority)).

Price-free quantities used only for ranking and thresholds stay internal,
such as the inbox's cache stake in base-input-token equivalents
([Inbox-Prioritization.md § Stake](Inbox-Prioritization.md#stake)). A surface
whose signal is time, such as the inbox's "cache warm, 3:12 left", keeps it.
_Rationale:_ the operator wants to know what a session and the fleet's
subscriptions cost them, and how much the subscriptions save, in the dollars
they actually pay. API list prices are not what a subscriber pays, so a bare
API-price figure would mislead.
_Observed by:_ the task details page's cost chips and popup, and each task
card's and session list row's compact cost chip
([WPAR-REQ1](#wpar-req1)); the API-equivalent cost-if-cold that the account
switch confirmation states, labelled as such
([SVSB-REQ7](Session-Viewer-Status-Bar.md#svsb-req7)); and the fleet
summary's Token burn details: the API-rate equivalent per model and in total,
the savings, and the subscription spend where there is room
([Fleet-Summary.md → The tree of details](Fleet-Balance/Fleet-Summary.md#the-tree-of-details));
and the budget approval card's details: the paused window's spend as the real
cost (subscription-equivalent; the budget does not carry it yet, and the card
says so) and the labelled API-equivalent cost, with a refused top-up's dollar
detail labelled as API-equivalent dollars
([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md), operator decision
2026-11-25).
The operator approved the status-row cost features in the WebUI on 2026-11-12
and the compact cost chip on 2026-11-14, as exceptions to the earlier wording;
under the amended requirement they are its applications.

- **Design system**: [Design-System.md](Design-System/Design-System.md) — semantic tokens, typography, spacing, component patterns
- **Design brief**: [WebUI-Design-Brief.md](Design-System/WebUI-Design-Brief.md) — visual review criteria for this product
- **Implementation guide**: [How to Add WebUI Features](../docs/contributors/how-to-add-webui-features.md) — 7-layer development process
- **Visual design iteration**: [How to Iterate on Visual Designs](../docs/contributors/how-to-iterate-on-visual-designs.md) — screenshot-driven design review workflow
- **Commercial platform**: [Platform-Commercial.md](Platform-Commercial.md) — auth, billing, team management features built on top of this dashboard

### User Roles

- Admin: Enterprise administration (identity, members, access policies, audit, quotas) via the Enterprise Admin Console. In Platform Mode, tenant lifecycle and fleet/host management are operator-only (Operator Console), not customer-WebUI functions.
- Operator: Create/monitor sessions, manage queues, pause/resume.
- Viewer: Read-only access to sessions and logs.

### Key Use Cases

1. Create a new task with repo, runtime, and agent settings.
2. Watch live logs and events, inspect workspace details.
3. Stop/pause/resume a running session.
4. Launch IDE connected to the workspace.
5. Browse history, filter by status/agent/project, and inspect outcomes (PR/branch/patch).
6. Receive non-intrusive error notifications for failed operations without workflow interruption.
7. Get visual feedback on draft auto-save status for confidence in work persistence.

### Page Architecture

Operator decision of 2026-11-05: every page is a View driven by a page
ViewModel; a route only wires services into the ViewModel; Storybook page
stories render the same View and ViewModel with mocked services, and never a
story-local layout. The operator's words: "StoryBook is supposed to mock only
services used by the ViewModels." The numbered requirements (`WTA-REQ3` to
`WTA-REQ9`), the enforcement check and the parity test are in
[WebUI-Testing-Architecture.md § Page Views and ViewModels](WebUI-Testing-Architecture.md#page-views-and-viewmodels).
The Storybook page designs are the target design of the dashboard and the task
details page.

### WUI-PHONE-REQ1: The shell on a phone

_Approved 2026-12-02 by ZK (Phone-PWA PHN-M1, "a narrow-screen layout of the
shell's navigation"; revised after ux-home's review, together with the
Design Brief's `phone` review group; relayed by voice-mgr). The on-screen
keyboard bullet and its observation: approved 2026-12-03 by ZK (call-surfaces
q7: a live call's compact bar stays above the keyboard, its microphone state a
mute toggle)._

The shell's narrow widths are already specified: the sidebars show one at a
time below 808 px and open as full-screen overlays below 584 px
([top-bar.md](Design-System/WebUI/top-bar.md) TOP-69, WUI-SH-12), and the bar
hides the workspace name and Open in IDE below 640 px (TOP-40). A phone, and
the installed app of [Phone-PWA.md](Phone-PWA.md) in particular, adds the
following. Their design rules are in the Design System (top-bar.md TOP-70 to
TOP-72, status-bar.md STAT-29, Design-System.md § Touch targets and safe
areas).

- **Safe areas.** The installed app runs edge to edge
  (`<meta name="viewport" content="…, viewport-fit=cover">`), so the top bar
  keeps clear of the notch and the status bar by `env(safe-area-inset-top)`.
  The bottom band (TDP-REQ21: call bar, running-items line, status bar) pads
  its last row by `env(safe-area-inset-bottom)`, once for the band; toasts
  placed bottom-right (POP-27) sit above the band; the install banner and a
  full-screen overlay's last row pad their own bottom the same way. Held
  sideways, the top bar, the bottom band and a sidebar overlay also pad their
  sides by `env(safe-area-inset-left)` and `env(safe-area-inset-right)`; the
  content panels inherit that and do not repeat it. In a browser tab the insets
  are zero and nothing changes.
- **Touch targets.** On a touch screen (`pointer: coarse`) every control in the
  top bar, the bottom band, a sidebar overlay, a dialog or popup (POP), and the
  question and feedback forms (TDP-REQ22, TDP-REQ26) has a hit area of at
  least 44 × 44 px (the `--touch-target` token), as Apple's Human Interface
  Guidelines and WCAG 2.5.5 ask; the drawn icon keeps its size and only the hit
  area grows. Hit areas never overlap: where the controls do not fit at 44 px,
  the lowest-priority ones move into the bar's overflow menu in TOP-40's
  narrowing order, rather than shrinking. On a touch screen the status bar and
  the running-items line are 44 px tall. With a mouse, nothing changes.
- **The on-screen keyboard.** The viewport resizes for it
  (`interactive-widget=resizes-content` in the viewport meta), and the shell
  follows the visual viewport (`window.visualViewport`): while the keyboard is
  up, the bottom band (the status bar and its rows) hides, so the field being
  typed into keeps the room. A live call's bar is the exception: it stays on
  the keyboard's top edge in its compact form
  ([WCALL-REQ4](#wcall-req4-the-call-panel-and-the-call-bar-that-follows-the-user-statusproposed)),
  its controls 44 px tall like the other touch targets, and fits at 320 px
  wide.
- **No sideways scrolling.** At 320 px wide (WCAG 2.2 1.4.10 Reflow; also a
  360 px phone with larger text) the page never scrolls sideways; only content
  that is wide by nature (a diff, a terminal) scrolls inside its own panel.
- **Touch only.** No action depends on hover, a drag or a double tap; anything
  shown on hover is also reachable by a tap (as WCALL-REQ10). The focus ring
  is the shared token (3 px), not restyled for touch.
- _Observed by:_ Playwright on the Pixel 7 and iPhone 13 profiles of the phone
  suite:
  - at 320 px and at each profile's own width, the document is no wider than
    the viewport on the home, task-details, notes and settings pages, also with
    a sidebar overlay open and with a question form open;
  - each control of the top bar, the bottom band and an open overlay has a box
    of at least 44 px, and no two boxes overlap;
  - a sidebar toggle opens its overlay and Escape closes it;
  - the viewport meta has `viewport-fit=cover` and
    `interactive-widget=resizes-content`;
  - with simulated insets, the bands are padded once;
  - with a simulated keyboard (a reduced visual viewport, 360 × 640) the
    bottom band is hidden, and during a live call the compact call bar shows
    above the keyboard with the microphone toggle muting and unmuting and Hang
    up last.
    Storybook stories at 390 × 844 and 412 × 915 of the home, task-details, notes
    and settings pages, over stand-ins with no network, show the safe-area
    padding by setting `--safe-area-inset-*` in the story; their ids are listed
    in the WebUI Design Brief's `phone` review group.

<a id="home-the-conversation-page"></a>

### Home: the Conversation Page

Decided (operator, 2026-11-18; the layout as agreed with the ux-home session,
2026-11-19). The operator's words: "The UI I imagine is
mostly a chat window with the sidebar being cleverly managed by the system to
show me requirements I need to approve, other changes I can review and feedback
requests I must act on. [...] the initially shown page when you open the agent
harbor app should be the new conversation page (with the
conversations/initiatives/sessions sidebar on the left). The sidebar should have
something like a full screen button, which expands it to become the current
dashboard page - this is mostly useful as a way to put more initiative
indicators and more advanced filter controls on screen. The input box in the new
conversation doesn't name a model or repository by default. THese are advanced
setting that I can bring by clicking a settings icon (the current Advanced
Launch Task dialog which will allow me to precisely specify whether I'm sending
a prompt to a manager or not, under what model, etc). By default the messages
sent to the new conversation input box are first router through the simple
cheap model that decides whether this is a manager conversation or a web chat".

This section owns the page's layout. What it shows is owned elsewhere: the tree
by `FM-REQ20` ([CLI/session.md → Observed sub-agents](CLI/session.md#observed-sub-agents)),
the conversations by [Manager-Agent.md → Manager Conversations](Manager-Agent.md#manager-conversations),
the changes sidebar by [Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md),
and the router by [External-Conversation-Routing.md → The conversation-kind router](External-Conversation-Routing.md#the-conversation-kind-router).
The TUI's matching layout is [TUI-PRD.md → Home](TUI-PRD.md#home-the-conversation-layout).

### WHOME-REQ1: The app opens on the new-conversation page; the dashboard is a page of its own

Opening the WebUI or the Agent Harbor GUI shows the **new-conversation page**
at `/` (the GUI's window loads the WebUI's root):
the left tree sidebar, an empty activity-feed column headed **"What should your
fleet work on?"** with the normal composer (`InstructionsCard`) focused, and
the live **Fleet** sidebar on the right (WHOME-REQ6). Sending the first message
turns the page into that conversation's page (`/c/<id>`, its task-details page
in the GUI view;
[WebUI-Task-Details-Page.md → TDP-REQ17](WebUI-Task-Details-Page.md#tdp-req17-a-manager-conversation-is-a-chat-with-the-changes-sidebar)),
where the right sidebar switches back to **Changes**;
a session's page stays `/tasks/<id>`. The home, the conversation page and the
task-details page are one shell: the same top bar, status bar and sidebars
(WHOME-REQ7).

The **dashboard** of [Dashboard Layout](#dashboard-layout) is a page of its
own at `/dashboard`, reached from the hamburger menu, and evolves separately
from the sidebar (ux-home design, agreed with the operator, 2026-11-19: "most
likely it's going to diverge from being a simple session list viewer"). Its old
links and bookmarks keep working, and a user's setting can make `/dashboard` the
start page (decided 2026-11-19; ☐ not built yet). The new-conversation page
was served at `/home` while it was built; it is `/` since 2026-11-24 (decided
by the coordinator, prompted by the operator's question "Is the task details
page now the default screen of the WebUI and the Electron app?"), and `/home`
redirects to `/`, its query kept.

Operator decision (2026-11-21, Q7): "`/dashboard` uses the new one-line status
bar (TDP-REQ21: New Conversation left, contextual shortcuts middle, inbox
group right), replacing its old app footer. Reuse the component the home/task
pages use." The dashboard renders the home and task pages' page status bar,
so the app frame's footer is the same one row there: the inbox's bell and
Next in inbox with New conversation and All shortcuts, then the focused
element's hints
([WebUI-Task-Details-Page.md → TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)).

<a id="whome-req2-the-left-sidebar-is-a-tree-conversations-then-initiatives"></a>

### WHOME-REQ2: The left sidebar is a tree: conversations, then Active Branches

☐ Amended (operator, 2026-11-18). The initiatives group is named for what it
holds: "I guess we can also call it what it is - "Active Branches"?" (approved:
"OK, sounds good."), and "In the active branches list, let the top level item be
an actual branch name". There is no separate group of other sessions: "other
sessions probably also have go into branches, so I'm not sure it should exist
as a separate category". Feedback requests are not in the sidebar (they are
Questions rows at the top of the central column): "The feedback requests
should not appear in the sidebar. They are typically rendered in the central
column when I switch between the inbox items"
([TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).
"There is only one sidebar, both pages should get the same."

The left sidebar is the tree of live work (`FM-REQ20`, the
[Active tree](#task-details-page) of the task-details page made the default),
in this order (ux-home design, agreed with the operator, 2026-11-19):

1. **Manager conversations**: a **New Conversation** entry, capitalized so
   (operator, 2026-11-18: "New Conversation should be capitalized"), heads the
   group; the active conversations follow, newest activity first, then the
   settled ones, dimmed, until hidden
   ([Manager-Agent.md → FM-REQ46](Manager-Agent.md#fm-req46-conversations-can-be-settled-and-settled-ones-sink-and-hide)).
2. **Active Branches**: one top-level row per active branch
   ([Glossary → Active branch](Glossary.md)), labelled with the branch name (for
   example `ux-home`; with its repository when two repositories have a branch of
   that name). Every live session is listed under the branch it works in; there
   is no separate "Other sessions" group. A branch's progress over its
   milestones campaigns is its row's pie (WHOME-REQ8) and the progress popup
   the pie opens
   ([TDP-REQ19](WebUI-Task-Details-Page.md#tdp-req19-the-pie-opens-an-anchored-progress-popup-headed-by-the-branch-name));
   the row shows no numbers for it.
3. Expanding a branch row shows its sessions; a session, its sub-sessions,
   forks and observed sub-agents, down to the leaves `FM-REQ20` names, as an
   indented tree.

A row shows only a pie (its state), the title and the sub-session count
(WHOME-REQ8); clicking the count collapses or expands the subtree. Rows carry
no numeric progress, badge, tag or unread marker. Branches are ordered by inbox
rank, recomputed at most once a minute, and a hovered or focused row never
moves (below). Past sessions and chats sit under a collapsed **History** group
at the bottom, searched by the sidebar's filter box (WHOME-REQ9), which speaks
the shared filter language and whose placeholder ends "Type ? for help"
(decided 2026-11-19; ☐ Open: what History rows show, and whether History is the
final placement). Clicking a row opens its page. The tree is computed from
records with no LLM call (`FM-REQ11`).

**Branch order changes slowly.** The operator (2026-11-18): "I think the
reordering of branch rows should be slow. I don't want constant fights between
which branch has the latest activity. The ordering should roughly follow the
inbox priorities if possible to get this right." The Active Branches rows are
ordered by the inbox rank of the highest-ranked inbox item under each branch
([Inbox-Prioritization.md → Next-item selector](Inbox-Prioritization.md#next-item-selector)),
branches with no inbox item after them in their previous relative order. New
activity alone never moves a row. The order shown is recomputed at most once a
minute (default; operator may revise), and a row the pointer is over or that
has keyboard focus does not move (the inbox's
[Stability](Inbox-Prioritization.md#stability) rule).

**One sidebar.** The home page, the Manager conversation page and the
task-details page render the same sidebar View and ViewModel, with the same
rows, the same row height and spacing (those of the task-details page's sidebar
as of 2026-11-18, which the operator likes: "I like the spacing and size of the
rows in the task details page"), and no section of its own on either page (no
milestones-progress section: "why have you invented a new section in the
sidebar for the task details page (the one displaying the milestones
progress)").

- _Observed by:_ a ViewModel test of the tree (sessions grouped under their
  branch rows, no other-sessions group, no feedback request rows, the order
  following the inbox rank and stable within the minute and under the
  pointer); a parity test that the home page and the task-details page render
  the same sidebar DOM for the same services.

**How the tree stays current** (_amendment from OBS-M16, the operator's
request-volume review, 2026-12-01; proposed_). The review found the sidebar
re-reading `GET /api/v1/manager/conversations`, `GET /api/v1/initiatives` and
`GET /api/v1/sessions` every 5 s while visible (`HOME_POLL_MS`): 363 reads in
ten minutes. The sidebar now follows the
[session lifecycle feed](REST-Service/API.md#session-lifecycle-feed-federated-remote-daemon-m2):

- The session list is read once when the sidebar is shown, and again on
  `resync`. Each `lifecycle` frame is applied to the session rows in place,
  through the tree that is reconciled by id, so scroll, focus and expansion
  stay. A frame that names a session the tree does not hold is followed,
  300 ms later and together with the others named meanwhile, by a read of that
  one session (`GET /api/v1/sessions/{id}`) and one read of conversations and
  initiatives, since the session may belong to a plan or a conversation's fork.
  More than 20 such sessions at once re-read the list instead.
- Conversations and initiatives have no feed. They are read on the shared
  backed-off poll at its slow rates: every 15 s while shown (`POLL_IDLE_MS`),
  and a tick every 30 s while hidden (`POLL_HIDDEN_MS`) that reads nothing.
- When the feed is unavailable (501 from a server that keeps no journal, a
  refusal, a network error, a stream that drops and cannot be reopened), the
  sessions join that slow poll. The feed is retried meanwhile, with a doubling
  delay with 20 % jitter: from 2 s to 60 s, or from 60 s to 10 min after a
  501 answer. A stream that had been up for 30 s and drops is reopened after
  1 s, from its cursor, and the sessions are not polled meanwhile.
- A hidden tab reads nothing, as before. Its stream stays open and its frames
  are applied; a stream dropped while hidden is reopened from its cursor when
  a tab is shown again, and the reads that waited (a `resync`, a session to
  look up) run then.
- Browsers allow about six HTTP/1.1 connections per origin across all tabs,
  and a hub reached over plain HTTP (a local daemon, a load balancer without
  TLS) speaks HTTP/1.1. So one tab of the browser holds the stream and relays
  its frames to the others on a `BroadcastChannel`. The owner is elected with
  a Web Lock; when it closes, the next tab takes the lock and reconnects from
  the last relayed cursor. A browser without Web Locks or `BroadcastChannel`
  opens one stream per tab.

In ten minutes, shown, the sidebar now sends 41 reads of conversations, 41 of
initiatives and 1 of the session list with the feed up (plus one session read
per new session), and 41 of each with the feed down.

- _Observed by:_ `components/sidebar/__tests__/sidebar-request-budget.test.ts`
  (the requests over ten minutes on a fake clock, with the feed up, down and
  absent, and while hidden); `lib/__tests__/session-lifecycle-feed.test.ts` (the
  retry, the resume cursor, and the cross-tab owner and relay); the
  `LiveLifecycle` story and a View test where a session appears, changes
  status and ends from the stand-in feed's frames.

<a id="whome-req3-a-full-screen-button-expands-the-sidebar-into-the-current-dashboard-page"></a>

### WHOME-REQ3: Widening a sidebar reflows it; a double click on its toggle maximizes it

☐ Amended (operator, 2026-11-18), replacing the full-screen button that opened
the dashboard. The operator: "I imagined that the sidebar should be reactive
with breaks at certain widths and then the gesture to expand it to full screen
is just about making it larger (potentially with a very fast animation) which
then naturally reflows the content to use multiple columns with cards."; "the
dashboard is the menu, but it's not working in the way I described: gradual
resizing of the sessions sidebar turns it into a card grid similar to the
current dashboard. A simple gesture resizes the sidebar to take the whole
screen with a fast animation instead of the current transition which feels
harder and changes the URL. We can still have the dashboard as another page
that will keep evolving on its own"; "the full screen side bar buttons should
be removed in favour of implementing maximizing through double click on the
toggle buttons. You can remove the row inside the sidebar that say "Agent
Harbor [maximize]"."; and, revising the single click: "it seems more natural
to me that a single click while the sidebar is shown full screen should bring
it back to its normal state, while a double click should hide it completely. If
one of the sidebars is in full screen, toggling the other should also break the
full screen and bring back the first one to a normal expanded state."

- **Reflow by width.** The left sidebar lays its rows out by its own width,
  with breakpoints: narrow, it is the list of WHOME-REQ2; past a breakpoint
  (default 480 px; operator may revise) the branches and conversations reflow
  into a grid of cards like the dashboard's task cards (an auto-fill grid with a
  320 px minimum column, as [Dashboard Layout](#dashboard-layout)), gaining
  columns as it widens. Resizing it with its handle moves through the
  breakpoints gradually; narrowing it reverses them.
- **The toggles.** Each sidebar has one toggle button in the top bar, and both
  behave alike. A sidebar is _hidden_, _normal_ (its last resized width) or
  _maximized_ (the whole width of the page beside the other sidebar's toggle
  bar). From hidden, a click shows it normal. From normal, a click hides it and
  a double click maximizes it. From maximized, a click restores it to normal and
  a double click hides it. Maximizing and restoring animate the width fast (at
  most 150 ms; default, operator may revise), the content reflowing as above. A
  double click acts once: the click that begins it does not also toggle.
  Toggling one sidebar while the other is maximized restores the other to
  normal. Maximizing never changes the URL and never navigates.
- **No full-screen button.** Neither sidebar has a full-screen button, and the
  sidebar has no "Agent Harbor [maximize]" row.
- **Every toggle works on every page.** The left and right toggles show, hide
  and maximize their sidebar on the home page, the Manager conversation page,
  the task-details page and in their Storybook stories (the operator reported
  on 2026-11-18: "The button for toggling the right sidebar also still doesn't
  work").
- **The dashboard is a page of its own.** The dashboard of
  [Dashboard Layout](#dashboard-layout) stays at `/dashboard`, reached from the
  hamburger menu, and evolves on its own ("most likely it's going to diverge
  from being a simple session list viewer"). It also shows the undelivered
  inventory beside the active branches, as
  [Manager-Agent.md → FM-REQ44](Manager-Agent.md#fm-req44-the-undelivered-inventory)
  specifies. The maximized sidebar is what full screen means; it is not the
  dashboard (WHOME-REQ1).
- _Observed by:_ a unit test of the toggle state machine (every state, click
  and double click, and the other sidebar's toggle while one is maximized); a
  component test that the sidebar renders the list below the breakpoint and the
  card grid above it; a Playwright test that a double click maximizes the
  sidebar within the animation time, shows cards and leaves `location.href`
  unchanged.

### WHOME-REQ4: The input names no model or repository; settings open the Advanced Launch Task dialog

The new-conversation input box shows no model, agent, repository or branch
selector by default. A **settings icon** beside the send button opens the
**Advanced Launch Task dialog**, the [Advanced Options Modal](#advanced-options-modal)
extended with a **Send to** choice: **Auto** (the router decides; the default),
**Manager conversation**, **Web chat** or **Coding task** (decided
2026-11-19; the operator named "a manager or not, under what model, etc"), and,
for each, the
settings that apply (the Manager's model, the web chat services, or the agents,
repository and branch of a coding task). A choice made there applies to the
next message and is shown as a chip above the input box until cleared.

Built for **Coding task** (branch `ux-gaps`, 2026-11-24; the operator: "You should build
the gaps that were identified."): the dialog offers the task's Agent (the agent catalog),
Repository ("No repository" and `GET /repos`) and Branch, then the Account row of that agent
(WPAR-REQ4), Fleet and Scheduling (POP-29); the next message is sent as
`POST /api/v1/tasks` and opens the task, or, with Scheduling on, as `POST
/api/v1/scheduled-tasks` and opens the scheduled task. Web chat from this page is still not
wired (the input says so and keeps the text).

### WHOME-REQ5: Messages go through the router unless a mode is forced

With **Send to: Auto**, every message sent from the new-conversation input
first goes through the conversation-kind router, which picks a Manager
conversation or a web chat, and its trigger words force a mode
([External-Conversation-Routing.md → The conversation-kind router](External-Conversation-Routing.md#the-conversation-kind-router)).
The page shows which way the message went and a one-click **Send to … instead**
that re-sends it the other way (decided 2026-11-19). A message typed in an existing conversation goes
to that conversation; the router runs only for new conversations.

### WHOME-REQ6: The right sidebar shows live Fleet state on a new conversation, and Changes inside a conversation

✓ Amended (operator, 2026-12-17). On the **new-conversation page** (`/`), instead
of an empty Changes placeholder, the right column displays the live **Fleet**
sidebar (`HomeFleetSidebar`): moment-to-moment operational state wired to the
real live services — active/waiting/queued sessions, live token throughput and
fleet balance/remedies (sharing the left sidebar's `FleetPulseVM`), connected
fleet machines/executors (`GET /api/v1/fleet/servers` + live executor CPU and
per-machine activity), and live subscription/account-pool headroom
(`GET /api/v1/account-limits` + SSE stream, degrading gracefully when
unavailable). It contains only live operational metrics (no feature-ad or
marketing copy) and uses the same top-bar right toggle ("Toggle the fleet
sidebar"), resize handle, and double-click maximize controls of WHOME-REQ3.

Once inside an existing conversation (`/c/<id>`) or session (`/tasks/<id>`),
the right column switches back to the **Changes** sidebar
([Task-Details-Review-Sidebar.md → RS-REQ9..RS-REQ14](Task-Details-Review-Sidebar.md#rs-req9-requirements-are-a-tab-of-their-own-and-come-first)):
in a Manager conversation it shows the requirements to approve and the changes
of the branches the Manager created; in a branch session it shows that branch.
Feedback requests are Questions rows at the top of the centre column, not in
the sidebar (RS-REQ12; ☐ amended, operator 2026-11-18,
[TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).
It opens on what needs the operator and follows the toggle of WHOME-REQ3.

### WHOME-REQ7: The home page is the task-details page's shell, Views and ViewModels, with one definition

☐ Proposed (operator, 2026-11-18). The operator: "It should have reused more of
the existing view models and views from the task details page. I think we should
be iterating on this fast through storybook if we are still building
prototypes."; and "Why does the home page look different in the demo and in
StoryBook? I expect that a single definition exists and it looks the same. I
also expect that the sidebar or the entire 3-columns shell of the page in
general is the same, so the resizing controls work in the same way, the buttons
for collapsing the sidebars are there, etc."

- The home page and the Manager conversation page are built from the
  task-details page's Views and ViewModels wherever they fit: the three-column
  shell, the sidebar tree (WHOME-REQ2), the chat and terminal views, the
  changes sidebar with its diff viewer
  ([RS-REQ20](Task-Details-Review-Sidebar.md#rs-req20-code-is-the-task-details-pages-diff-viewer)),
  the Instructions Card and the Advanced Launch Task dialog. No parallel
  component exists for any of them.
- The three pages share one shell: the same top bar
  ([TDP-REQ18](WebUI-Task-Details-Page.md#tdp-req18-the-top-bar-is-one-decluttered-row-shared-by-every-page)),
  status bar
  ([TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)),
  left and right sidebars, resize handles and toggles (WHOME-REQ3).
- There is one definition of each page: the route and its Storybook story
  render the same View and ViewModel and differ only in the injected services
  ([WebUI-Testing-Architecture.md](WebUI-Testing-Architecture.md#page-views-and-viewmodels)
  WTA-REQ3 to WTA-REQ7, WTA-REQ10), so the demo and the story look the
  same for the same data.
- The page is iterated on in Storybook: there is a story for the page and for
  each of its parts in each of its states (the tree, the conversation view,
  the changes sidebar, the empty and the loading states), and every
  interaction works in them (WTA-REQ11).
- _Observed by:_ the WTA-REQ6 enforcement check and a WTA-REQ7 parity test
  for the home page (the route and the story render the same ordered list of
  shell `data-testid` slots).

### WHOME-REQ8: A sidebar row is a pie, a title and a sub-session count

✓ Implemented (`ProgressDot`, the home tree and the top bar; deliverable
counting and both ratios since 2026-11-24, 47451327df). Operator requests of
2026-11-18 and 2026-11-19. The operator: "Something
else we can try is circular progress bar that also double as activity
indicators (the green/yellow bullet-like circles in left sidebar). A subtle
difference in the main color can be used to render a pie chart indicator."; "I
like the pie indicators but they might look better if we make them colored
outlines with an empty center."; "We can have some kind of indicator for the
active number of sessions at the end of the row (if there are more than one).
Then when I click this button, I would expand the list of nested sessions (the
full tree with indentation)"; and on 2026-11-19: "it doesn't need to display
numeric indicators for the milestones progress. The pie, the title and the
number of sub-sessions is what is shown on each row. Clicking the number of
sessions acts as a collapse/expand button for the entire sub-tree."

- **Exactly three items.** Each row of the left sidebar shows, left to right:
  the pie, the title, and, at the row's end when the row has more than one
  active session under it, their number. Nothing else: no numeric milestone
  progress, no progress bar behind or below the title, no badge.
- **The count is the sub-tree's toggle.** Clicking the number expands or
  collapses the entire sub-tree under the row (every level, indented);
  clicking the title opens the row's page.
- **The pie.** One component is the progress and activity indicator everywhere
  (sidebar rows, the top bar,
  [TDP-REQ18](WebUI-Task-Details-Page.md#tdp-req18-the-top-bar-is-one-decluttered-row-shared-by-every-page)):
  a ring drawn as a colored outline with an empty center. Its color is the
  state's status token (Design-System.md § Status, through the one map
  `status-tone.ts`): running `--status-active` blue, starting violet, waiting
  `--status-waiting` amber, paused slate, stuck orange, failed red, idle and
  done neutral grey (done is a filled disc, so the shape tells it from idle);
  the progress is an arc in a subtly
  different shade of the same color. The arc counts **deliverables**: the
  deliverable checkboxes checked over all the deliverables of the row's plans
  (a branch: its campaigns'; a campaign: its plan's; a session: the plan it
  works through), amended by the operator on 2026-11-24: "We can count the
  deliverables for the circles. We should probably print both milestones and
  deliverable rations in tooltips and detailed progress popups." (This
  replaces "completed over total milestones of the branch's campaigns": a
  branch with 9 of 19 deliverables done and no milestone completed reads
  47 %, not 0 %.) A running ring animates, slower than on 2026-11-18
  (operator, 2026-11-18: "Let's try slightly slower pie indicators
  everywhere"; default: twice the period; operator may revise). The ring is
  smaller than the 12 px default of 2026-11-18 (operator, 2026-11-19: "The pie
  indicators still haven't been made a bit smaller as I requested"; default:
  10 px in rows; operator may revise). Clicking a pie opens the progress popup
  of
  [TDP-REQ19](WebUI-Task-Details-Page.md#tdp-req19-the-pie-opens-an-anchored-progress-popup-headed-by-the-branch-name)
  for that row.
  - _Both ratios._ The pie's tooltip and accessible name, the top bar pie's
    (TOP-12), the progress popup's overall progress (TDP-REQ19), the
    milestones viewer and a session card's progress row print the
    deliverables first, then the milestones:
    "9 of 19 deliverables · 0 of 3 milestones".
  - _Edge cases._ A deliverable counts as done only when its checkbox is
    checked; a milestone marked completed does not check its unchecked
    boxes. When the deliverables are not known (a record that counts
    milestones only, such as a campaign of `GET /api/v1/active-branches`
    without `deliverablesTotal`, or a plan whose milestones list none) the
    arc falls back to the milestones completed over total and the text
    prints the milestones alone ("2 of 5 milestones"). A branch sums its
    campaigns' deliverables only when every campaign knows them, otherwise
    every campaign's milestones (the two units are never mixed in one arc).
    A plan with neither deliverables nor milestones draws the state ring
    with no arc. A rounded percentage reads 100 % only when everything is
    done and 1 % once anything is.
- _Observed by:_ a component test of a row (three items only, the count hidden
  at one session, a click on the count toggling every level of the sub-tree);
  Storybook stories of the pie in each state and progress.

Operator decisions (2026-11-21):

- **Q4, History rows end with a relative date.** "History rows (home tree's
  collapsed History group, WebUI and TUI if the TUI has it): the usual pie,
  title and sub-session count, plus a short relative date at the row's end
  (\"3d\", \"2w\"), from the conversation's last activity. Use the existing
  relative-time helper." A History row is the three items above and then its
  last activity as `now`, `5m`, `3h`, `3d`, `2w`, `4mo` or `1y`, the full time
  in its tooltip; rows outside History have no date. The TUI has no History
  group yet.
- **Q5, a fork's name is part of its title.** "Fork name is part of the
  title. No separate slot. [...] If a fork's title does not already carry the
  fork name, make the displayed title include it (e.g. \"<title> · <fork
  name>\") — only for a fork, never for the original." A forked session's
  record carries its parent's prompt (or the message injected at the fork),
  and the name given at the fork is the name of the AgentHarborFS branch that
  backs it, so the task page's header and its Files view title read
  `<title> · <fork name>` when the title does not already contain the name.

### WHOME-REQ9: The sidebar filter box speaks the filter language and says how to get help

☐ Proposed (operator, 2026-11-18 and 2026-11-19). The operator approved the
filter language with sigils and the `?` key menu ("OK, I approve your filter
ideas. I think typing ? can be something special bringing a completion menu
for the key terms ?key: would be a valid alias for key:, but the completion
menu would collapse to key without a question mark for aesthetic purposes"),
and asked: "The filter input boxes need placeholder text. It should end with
"Type ? for help"." and "the background on these filter boxes stands out a bit
too much. We can move it a bit closer to the blue background of the entire
interface. I guess the search box should use the same background."

- The filter box at the top of the left sidebar is the History search box,
  speaking the shared filter language of
  [Encrypted-Chat-History-Database.md → the 2026-11-19 amendment](Encrypted-Chat-History-Database.md#filter-language-shortcuts):
  `key:value` terms, the sigils `#`, `@` and `!`, `-` for negation, `?` opening
  the menu of keys, `?key:` as an alias of `key:`, and the menu inserting
  `key:` without the `?`.
- Its placeholder ends with "Type ? for help" (for example "Filter branches…
  Type ? for help"). So does every filter box of the WebUI that speaks the
  language (the right sidebar's,
  [RS-REQ19](Task-Details-Review-Sidebar.md#rs-req19-the-tab-bar-fits-one-row-and-the-filter-box-sits-below-it)).
- The filter boxes of both sidebars and the top bar's search box share one
  background, a shade close to the interface's blue page background (one
  shared token; default: the page background lightened slightly; operator may
  revise) instead of a contrasting fill.
- The filter boxes of the two sidebars are at the same vertical position
  (RS-REQ19).
- _Observed by:_ the filter-language tests of the amendment above; a
  component test of the placeholder; a Playwright test that the two filter
  boxes' top edges are equal.

### WHOME-REQ10: Ctrl+Enter sends from the new-conversation page and stays there

☐ Proposed (operator, 2026-11-24): "On the new task page, there should be a
keyboard shortcut (e.g. Ctrl+Enter) that sends the tasks for executin while
keeping the user on the same page. This is useful for rapidly firing new
conversations/tasks".

- In the new-conversation input, **Enter** (or Go) sends the message and opens
  the conversation it started, as before; **Shift+Enter** inserts a new line.
- **Ctrl+Enter** (**⌘+Enter** on macOS) sends the message, keeps the page, and
  clears the input at once with the focus left in it, ready for the next
  message. Several messages may be in flight at once: the input is not locked
  while one is being sent. The Send to choice (WHOME-REQ4) applies to each
  and stays for the next: with **Coding task** each message creates a task
  with the dialog's agent, repository, branch, account, server and schedule
  (`POST /api/v1/tasks`, or `POST /api/v1/scheduled-tasks`); otherwise it
  starts a Manager conversation.
- Each message sent this way gets a row in a **Sent from this page** list
  under the input (hidden until at least one backgrounded session is sent),
  newest first: a spinner and "Starting…" while it is sent,
  then a check, a link to what it started (the conversation's title, or the
  task's page) and its live updating status ("Conversation started", "Task
  started", "Task scheduled", then live session/conversation state as work
  progresses), or an alert glyph, "Not sent", **Retry** and, on its own line,
  the server's reason when it failed. Sending in the background also inserts
  the new conversation or session into the left sidebar right away and keeps
  its status live.
  A message's destination and options are fixed when it is sent: **Retry**
  resends the row's own message with the Send to choice, agent, repository,
  branch, account, server and schedule it was sent with, whatever the dialog
  holds by then, and under the same `Idempotency-Key` as its first attempt
  ([REST-Service/API.md](REST-Service/API.md)), so a first attempt that
  reached the server but whose answer was lost starts nothing twice
  (☐ Proposed 2026-11-30).
  Each row has a dismiss button; **Clear started** removes the rows of the
  messages that started. The list is a polite live region. It lives as long
  as the page (leaving the page drops it); a failed message is never lost
  silently.
- In an open conversation (and on the task page) Ctrl+Enter sends as Enter
  does: there is no page to leave.
- With a completion menu open (WAC-REQ4), Enter takes the highlighted
  completion; Ctrl+Enter still sends and stays.
- `InstructionsCard` stays the normal composer with no extra inline "Send &
  stay" button. Instead, the right side of the status bar displays the
  contextual shortcut (`Ctrl+Enter` / `⌘Enter` **"Send in background"**) on
  the new-conversation page only, and the All shortcuts panel lists it under
  Composer ([Task Launch Keyboard Shortcuts](#task-launch-keyboard-shortcuts)).
  It conflicts with no other shortcut: the other Ctrl+Enter bindings (saving a requirement card's edit, the comment and suggestion composers, the arena prompt)
  act only in their own fields.
- _Observed by:_ `webui/app/src/pages/home/__tests__/home-page.test.tsx`
  ("rapid fire"): Ctrl+Enter starts conversations without navigating, clears
  the input, lists each with a link, shows a failure with Retry;
  `home-gaps.test.tsx` ("fired with Ctrl+Enter"): coding tasks the same way;
  the stories `pages-home--rapid-fire` and `pages-home--rapid-fire-coding-tasks`.

### Dashboard Layout

Amended (operator, 2026-11-18; 2026-11-19): this dashboard is a page of its own at
`/dashboard`, reached from the hamburger menu; the app opens on the conversation page,
and maximizing the left sidebar reflows it into cards without opening the dashboard
([Home: the Conversation Page](#home-the-conversation-page), WHOME-REQ1, WHOME-REQ3).

The main page is the **Agent Harbor Dashboard** (formerly "Task Feed"). It follows
a simple, task-focused design with two main areas:

- **Header**: Navigation controls, centered search/breadcrumbs, input required indicator, and account menu.
  - **Input Required Indicator** (the dashboard's header bar; on the home, Manager conversation and task-details pages the bell is at the left end of the status bar, followed by **Next in inbox**, [TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)): A notification bell icon with counter badge showing the total number of tasks requiring user input. Two urgency levels:
    - **Blocked** (high urgency): The agent has stopped working and is waiting for the user's response. These are displayed with a red/amber accent.
    - **Feedback** (normal urgency): The agent is still working but has asked a question. These use the standard cyan accent.
    - ✓ Implemented (Inbox Prioritization M5, 2026-11-05): the Input Required Modal is retired; clicking the bell lists the waiting items in a dropdown, and two buttons immediately beside it, **‹ Prev** and **Next ›**, walk the inbox order through each item's own page — the task-details page focused on the waiting session and its question card, or the feedback request screen ([Inbox Prioritization → Navigation](Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell)). The modal shrank the screen the decision is made on, and the task-details page offers richer context than a modal can.
  - **Auto-show Inbox Toggle** (✓ retired with the modal, Inbox Prioritization M5; kept here for the record): was a dashboard filter-bar toggle: A toggle button with bell icon and "Auto-show Inbox" label. When active:
    - Any new task that requires input immediately displays the Input Required Modal
    - The toggle glows amber to show auto-show inbox is active
    - After the user addresses all pending input, the modal closes but auto-show inbox stays on --- it re-opens automatically for the next request
    - The user can turn auto-show inbox off at any time via the toggle
    - This is a dashboard-only feature --- it does not appear on the task details page

  #### Input Required Modal

  > ✓ Retired (Inbox Prioritization M5, 2026-11-05; proposed 2026-10-21), replaced by Prev / Next beside the bell
  > and the question card on the task-details page
  > ([Inbox Prioritization → Navigation](Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell)).
  > Its content — the context panel, the input form, voice input — moves to that
  > page. The description below is the current behaviour.
  > ☐ Its successors (the bell's list with Next beside it, and the `/inbox` page)
  > show every question's tags and originating session as clickable pills, take a
  > tag or session search, and step Next / Back through the matches only
  > ([WINBOX-REQ4](#winbox-req4-the-inbox-is-searched-by-tag-or-session-and-next-and-back-walk-the-matches)).

  A focused, full-screen modal for addressing all tasks that need user input. Designed like a mail inbox with next/prev navigation.
  - **Trigger**: Clicking the Input Required Indicator, clicking a task card that's in waiting state, or automatically via auto-show inbox
  - **Content**:
    - The modal shows one task at a time, starting with the task that was clicked (or the most urgent)
    - **Context panel**: Recent agent activity for the task (last ~10 activity events) so the user can understand what the agent was doing before requesting input
    - **Input form**: The feedback request (question, options, confirmation) with media attachments
    - **Navigation**: "← Prev" and "Next →" buttons to cycle through all tasks requiring input, sorted by urgency (blocked first, then feedback requests, each group sorted by creation time). ☐ Proposed: the order and "Next" come from the next-item selector, which weighs session priority and prompt-cache warmth ([Inbox Prioritization](Inbox-Prioritization.md#next-item-selector))
    - **Quick nav to full details**: A "View full task details" link that navigates to the TaskDetails page for deeper investigation
    - **Progress indicator**: "2 of 5 tasks need input" with dots showing position
  - **Dismissal**:
    - After answering the current task's input, the modal automatically advances to the next task requiring input
    - When all tasks are addressed, the modal closes. If auto-show inbox is on, it enters the watching state (no modal, but ready to re-open)
    - The user can close the modal at any time without answering (the tasks remain in the requiring-input state)
  - **Voice input**: The modal supports voice input with three user-selectable modes (configured in settings, remembered per session):
    - **Click to talk**: Press a microphone button to start recording, press again to stop and send
    - **Hold to talk**: Press and hold the microphone button to record, release to stop and send
    - **Always on**: Microphone continuously listens while the modal is open; silence detection auto-segments utterances
    - The voice mode selector is shown in the modal header. Spoken input is transcribed and sent to the active task as text. The audio goes through the domain error correction pipeline described in [Voice Transcription](Voice-Transcription.md) — which uses the Semantic Index and the currently visible screen context to improve speech-to-text accuracy. On the task-details page, which carries this voice input now, it is read back for confirmation before it is sent ([WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md)).
  - **Level-triggered**: Feedback requests persist until answered or dismissed. They are not transient notifications — they remain visible across page loads and browser sessions.

  ##### Task Card Input States

  Task cards (on the dashboard and in the task sidebar on the TaskDetails page) display input-required state prominently:
  - **Blocked (agent stopped)**: Card has a strong visual highlight — amber/red pulsing border, "Needs your input" label, and the card is sorted to the top of the list. Clicking opens the Input Required Modal focused on this task.
  - **Feedback requested (agent still working)**: Card shows a subtle feedback badge (existing "Needs Follow-up" badge) with the question preview. Clicking opens the Input Required Modal.
  - **No input needed**: Standard card appearance.

  ##### Needs Input: Requirements

  "Needs your input", the Input-Required inbox and its Prev / Next buttons
  ([Inbox-Prioritization.md § Navigation](Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell))
  all show one state of a session: waiting on the operator. The states, the
  signals each agent gives and the detector are designed in
  [Session-Activity-States.md](Session-Activity-States.md).

  ###### NI-REQ1: A session whose sub-agents run does not need input

  ☐ Planned (operator request R15, 2026-11-05).

  A session needs input only when it waits on the operator. A session whose
  agent ended its turn while sub-agents, background commands or other work
  that will resume the agent by itself still run is **not** waiting for input:
  it is not shown as "Needs your input", it is not an inbox item, and Prev /
  Next skip it. It needs input once that work has ended and the agent has
  ended its turn with nothing left running.

  Decided by the operator, 2026-12-11
  ([NI-OD4](Session-Activity-States.md#ni-od4-a-question-while-sub-agents-run)):
  a session needs input as soon as it asks the operator a question, a
  permission or a login, whatever runs at that time.
  - _Rationale:_ the operator: "Most of the sessions that have been brought up
    for my attention in the inbox's Next/Prev buttons are not idle. They have
    sub-agents working on something." On one fleet host's 189 recorded
    Claude Code sessions, about nine in ten of the turn ends the classifier
    reported as needing input went on by themselves
    ([Session-Activity-States.md § Evidence](Session-Activity-States.md#evidence)).
  - _Observed by:_ the scenario tests of NI-REQ2, and the read-only sample
    of the real hub in
    [the milestone file](../milestones/2026-11-05-Needs-Input-Classifier.milestones.org).

  ###### NI-REQ2: Scenario files that exercise sub-agents prove the classification at every step

  ☐ Planned (operator request R15, 2026-11-05).

  Scenario files exercise sub-agents and background work, and each step
  states the session's expected state. A test plays every scenario through
  the real recorder, daemon and REST server and asserts that the reported
  state, "needs input" and the inbox match the expectation **after every
  step**, not only at the end. Each scenario whose sessions wait on
  background work fails on the classifier that predates NI-REQ1; the
  others are controls that it already gets right.
  - _Rationale:_ the operator: "We can surely get this right by designing
    scenario files that exercise sub-agents and making sure our detector
    matches the expected states at any time."
  - _Observed by:_ `tests/scenarios/session-state/*.yaml` and the tests that
    play them (milestones NI-M1 and NI-M3).

  ###### NI-REQ3: A session whose agent's login expired waits on the operator, and its wait goes to credential rotation

  _Approved 2026-12-10 by ZK (login_expired)._ Relayed by fm-mgr.

  A turn that ends because the agent's login expired puts the session in
  `waiting_on_operator` with the wait reason `login_expired`. It is shown as
  "Needs your input", it is an inbox item of kind `login_expired`, and Prev /
  Next stop on it, as for the other wait reasons (a question, a permission
  gate, a login request, an ended turn). It is never shown as `idle`, and it is
  not answered by typing a reply: its item is routed to credential rotation,
  which renews or replaces the session's login and then resumes the session
  by itself with a continuation prompt. A Manager may run the whole rotation.
  The detector recognises the expiry from the agent's own expired-login
  message and from the `401` the LLM proxy passed to the agent
  ([Session-Activity-States.md § An expired login](Session-Activity-States.md#an-expired-login)).
  - _Rationale:_ on 2026-12-08 four Claude Code sessions on home-pc ended
    their turns on "Login reached its time limit · Please run /login" and were
    reported as IDLE, so nothing showed that they needed the operator or that
    a credential had to be renewed.
  - _Consistency:_ `login_expired` is the agent's own login lapsing mid-session.
    It differs from `login_request`, a login Agent Harbor itself needs
    ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)), and from
    a sign-in dialog the agent shows on its screen, which is an
    [AQA-REQ4](Agent-Question-Automation.md#aqa-req4) prompt of kind `login`
    (`promptKind: login`). Credential rotation can raise a `login_request`, and
    `/login` can make the agent show its `login` prompt. Each is then its own
    wait, and the `login_expired` wait stays open until the session is resumed.
  - _Observed by:_ a scenario of NI-REQ2 that plays Claude Code's
    expired-login transcript line and a proxy-passed `401`, and expects
    `waiting_on_operator` / `login_expired` after the turn end and `working`
    after the resume.
  - **Search Bar** (centered): Trigger button with search icon + "⌘K" shortcut hint.
    ☐ Amended (operator, 2026-11-19): on the home, Manager conversation and task-details pages the search box opens no full-screen overlay; completion results appear in a popup anchored below it as the operator types ([TDP-REQ20](WebUI-Task-Details-Page.md#tdp-req20-the-search-box-completes-in-a-dropdown-below-it)).
    The completion popup searches across (the full-screen `GlobalSearchPanel` it replaced was removed, 2026-11-24):
    - **Specs and milestones**: Specification documents and milestone progress
    - **Task titles**: All task/session titles (current and historical)
    - **Session contents**: Full coding session content (when indexing is enabled)
    - **Semantic search toggle**: Enables AI-powered conceptual search for specs
      and task titles (uses vector embeddings). Session content search always uses
      keyword/full-text search regardless of this toggle.
  - **Analytics** (top-bar navigation menu): An **Analytics** entry in the top-bar navigation
    menu opens the [Session Analytics](Session-Analytics.md) screen, which presents the
    per-session, per-project, and global metric views (prevented halts, agent wait time,
    CPU/IO ratio, context-size heatmaps per project and per agent role, models used per
    project, tokens per workspace, and snapshot storage). On the commercial platform the
    global view also hosts per-user token totals and the equivalent API-rate cost per
    subscription/credentials account (see
    [Platform-Analytics.md](../platform/specs/Platform-Analytics.md)). The view scope
    follows the current context (a selected session/project, or global). On the commercial
    platform, scoping the screen to a user **may** open that user's **Prompt Feed** — a review
    surface that prominently displays only that employee's messages (with agent responses and
    activity as secondary, explorable context) so a reviewer can judge their prompting; it
    applies no automated quality scoring. The per-user Prompt Feed is **off by default for every
    enterprise tenant** — the default `tenant_policy.privacy_mode` is `aggregate_only`, which
    exposes only aggregate, k-anonymized metrics and **no** per-user prompt content. It appears
    only when the tenant has explicitly opted in to a prompt-review privacy tier (recorded policy
    acknowledgement + audit, per
    [`Enterprise-Control-Plane.md` §5.1](../platform/specs/Enterprise-Control-Plane.md)) and
    the viewer holds the authorized role (see
    [Platform-Analytics.md](../platform/specs/Platform-Analytics.md) §Per-User Prompt
    Feed).
  - **Portal** (top-bar navigation, Account-Limits-Dashboard AL46, AL47): a
    **Portal pages** menu that reaches every portal page this deployment
    offers, and the pinned **Account limits** link beside it. See
    [Portal navigation from the home screen](#portal-navigation-from-the-home-screen).
  - **Account Menu** (upper-right corner):
    - **Platform version**: User avatar/name dropdown with team and executor info
    - **Local version**: Hamburger/settings icon (single user, no teams)
    - See [Account Menu](#account-menu) section below for full specification.
  - **Footer**: Keyboard shortcuts on left, "Agent Harbor v{version}" on right.

- **Tasks**: Chronological list of recent tasks (completed, active, merged) displayed as bordered cards, with draft tasks always visible at the top, sorted newest first.
  - **Adaptive Grid Layout**: Task cards use an auto-fill responsive grid with `auto-fill grid with 320px minimum column width`. Cards adapt their size tier based on how many active tasks exist:
    - **1 task (Hero)**: Full-width card with rich detail --- phase badge, elapsed time, phase-specific panels (research threads, feature catalog, milestone timeline), expanded activity log (up to 8 lines), larger typography (18px title, 12px metadata)
    - **2--3 tasks (Expanded)**: Medium cards with phase badges, phase-specific panels, 5 activity lines, 15px titles
    - **4+ tasks (Compact)**: Dense cards with inline phase badge, 3 activity lines, 13px titles
    - Draft cards always span full width (not gridded)

<a id="managers-strip"></a>

#### Managers Strip

☐ Proposed (2026-10-21). A single row above the task cards lists every live manager
session ([Manager-Agent.md → Manager Roles](Manager-Agent.md#manager-roles)): the
fleet manager first, then each campaign manager. Each chip shows the alias, the plan
it drives with its progress (`M4/9`), its state (working, waiting on the operator,
idle) and the plan's `:executive_summary:` on hover. Clicking a chip opens the
manager's task-details page, where the operator talks to it through the ordinary
Instructions Card; a terminal icon on the chip copies
`ah session attach @<alias> --split none` for opening it in a multiplexer window.
The TUI dashboard shows the same row ([TUI-Dashboard-MVP.md](TUI-Dashboard-MVP.md)).

#### Task States

Tasks display in different states with optimized heights:

- **Completed**: Compact card (dimmed surface, checkmark icon) — no activity area needed
- **Failed**: Compact card with the failed status pill (no left-edge accent; Design-System.md, "Borders", rule 7)
- **Active**: Adaptive-height card driven by card size tier and execution phase
- **Draft**: Variable height card with text area and controls (keyboard navigable, Enter to submit)

#### Adaptive Card Sizing

Cards intelligently scale based on task count. The parent container computes the `cardSize` prop:

| Active Tasks | Card Size | Title | Activity Lines | Phase Panels      |
| ------------ | --------- | ----- | -------------- | ----------------- |
| 1            | hero      | 18px  | 8              | Full panels       |
| 2-3          | expanded  | 15px  | 5              | Phase panels      |
| 4+           | compact   | 13px  | 3              | Inline badge only |

#### Phase-Specific Content

Cards display different content sections depending on the current execution phase:

- **Research phase**: Research Threads panel showing active/completed `ah research` and `ah ask` queries with status dots. Active threads pulse. Clicking a thread jumps to its session.
- **Planning phase**: Feature Catalog panel showing status breakdown bar (proposed/approved/in-progress/completed) and top features by priority. Provides at-a-glance view of the feature catalog as it builds up.
- **Implementation phase**: Milestone Timeline panel listing all milestones with status dots (completed with line-through styling, in-progress pulsing, pending dimmed). Current milestone highlighted.
- **Review phase**: Standard activity with prominent feedback banner. Review status visible in executive summary.

#### Task Feed Cards

Each active task displays as a card with the following content:

- **Phase badge**: Colored pill showing current execution phase (Research/Planning/Implementation/Review). Displayed prominently in hero/expanded, inline with progress bar in compact.
- **Elapsed time**: Time since task started (hero/expanded only)
- **Title**: Human-readable task description (truncated in compact, full in hero)
- **Progress bar**: Clickable milestone progress indicator (opens TaskProgressViewer). Blue fill (not cyan — cyan reserved for feedback state).
- **Current milestone**: Name of the milestone currently being worked on
- **Executive summary**: One-line high-level status from the `:executive_summary:` property (max 120 chars). Updated by the Manager Agent. 11px in compact, 13px in hero.
- **Phase-specific panels**: Research threads, feature catalog, or milestone timeline (see above). Only shown in hero/expanded size.
- **Activity preview**: Last N lines of agent activity with elapsed time indicators (N depends on card size tier)
- **Input state color coding**:
  - **Blocked (needs input)**: Amber/warm accent border — agent has stopped and awaits response
  - **Feedback requested**: Subtle cyan accent — agent is still working but has a question
  - **Normal**: Standard card border
- **Quick actions**: Stop, Cancel (contextual)
- **Keyboard navigation**: Arrow keys (↑↓) navigate between cards
  - **Keyboard-only selection**: Cards display blue border **ONLY when selected via keyboard**
  - **Click behavior**: Click title to navigate to task details; click progress bar for TaskProgressViewer
  - **Draft card keyboard behavior**: When a draft card is keyboard-selected:
    - The task textarea automatically receives focus
    - User can immediately start typing
    - Pressing Enter submits the task (equivalent to clicking "Go" button)
    - Arrow keys still navigate between cards (when textarea is not focused)
- **Focus management**: Selecting a different card removes focus from any previously focused textarea
  - **Textarea blur on navigation**: When navigating away from a draft card via keyboard, the textarea loses focus immediately
  - **Viewport scrolling**: When keyboard navigation selects a card outside the current viewport, the UI automatically scrolls to make the card visible
- **Dynamic shortcuts**: Footer shortcuts change based on current focus:
  - **Draft textarea focused**: "Enter" displays as "Launch Agent(s)" (plural if multiple agents selected)
  - **Session card selected**: "Enter" displays as "Review Session Details"
  - **No selection**: Default shortcuts displayed
- **Enter to open**: Pressing Enter while a session card is selected navigates to the task details page

**Completed/Merged Card Layout (Compact - 2 lines):**

Line 1: Status icon • Task title (clickable) • Action buttons
Line 2: Repository • Branch • Agent • Timestamp • Change summary (N files +A -D)

**Change Summary**: Completed/merged cards show the total impact:

- Format: `{N} file(s) changed (+{added} -{removed})`
- Example: `3 files changed (+42 -18)`
- Matches the TUI card display format

**Active Task Card Layout (the TaskCard look, adopted 2026-11-05):**

Line 1: Status icon • Task title (clickable, up to two lines)
Line 2: Status pill • Agent • what to notice (awaiting input, priority, cache warmth, reported outcome, failure reason, origin or host)
Line 3: Repository • Branch • Timestamp • delivery, change summary, account and feedback badges (one compact line)
Lines 4-6: **ALWAYS 3 fixed-height activity rows** (never empty, never more, never less)
Last row: the actions (Share, Stop, Cancel), right-aligned

The card follows the reviewed dashboard design (the `TaskCard` of the Storybook
`Pages/Dashboard` story). The agent moved from the metadata line to the status
line, next to the status pill, and the action buttons moved from the title row to
the foot of the card; every datum and action the card had is kept, and a field a
session has no data for (a milestone, a summary) is not shown rather than invented.

**Activity Row Requirements (Active Tasks Only):**

- **Pre-populated from SSR**: Server fetches last 3 events for each active session during page generation
- **Never shows "Waiting for agent activity"**: Always displays the 3 most recent events
- **Fixed height rows**: Each of the 3 rows has fixed height (prevents UI "dancing")
- **SSE updates scroll existing rows**: New events scroll up, oldest disappears, newest appears at bottom
- **Height never changes**: Card height remains constant as events scroll

**"Needs Follow-up" Indicator**: Tasks awaiting user input display a distinctive visual cue:

- **Visual**: Accent-colored border and/or bell icon on the task card
- **Trigger**: Agent has requested feedback or is paused waiting for user input
- **Behavior**: Draws attention to tasks requiring user action

#### Sessions beside tasks

### WDASH-REQ1: The dashboard lists every session the server knows `[status:delivered]`

Operator request R1 (2026-11-05): every `ah <agent>` session the hub knows is
listed on the dashboard and opens its task-details page, from
`GET /api/v1/sessions`, beside the tasks of `GET /api/v1/tasks`. Delivered by
`fix(webui): list every session the hub knows on its dashboard`; check
`test_hub_dashboard_lists_direct_sessions`. The design follows.

Operator decision (2026-11-05): every session the server knows can be listed
on the dashboard and opens its task-details page, including the sessions that
have no task on it. On a fleet hub those are most of them: sessions launched
directly on fleet hosts (`ah <agent>` in a tmux pane) and registered with the hub by each
host's daemon, and sessions started from the CLI.

- **What is listed.** The dashboard lists the server's tasks and, below them,
  every listed session that none of those tasks shows (a task names its
  sessions in its `loop_state.sessionIds` and `activeSessionId`). This
  includes the fleet sessions a workstation daemon lists (Self-Hosted-Fleet
  M15). The dashboard loads the first page of tasks (50), so a session of a
  task beyond it is listed as a session of its own. Without tasks, the
  dashboard lists the sessions alone, as before.
- **The card.** A session card shows the session's status, whether it awaits
  input, its agent, when it started and, for a session that names one, the
  host it runs on (a VM session names its VM; a fleet session shows its
  origin badge instead). Its title is the prompt; for a session whose prompt the
  server does not know, the operator's description of the launch
  (`--description`), else, for a fleet session, the server it runs on, else
  its agent and host ("Claude on nixos-ci-bare-002"). A direct session's
  registration carries no prompt, working directory or repository
  (Auto-Daemonization.md, "Daemon as local proxy", item 6), so a default
  label drawn from the working directory is not shown; that is an open
  decision (`issues/2026-11-02-a-direct-session-on-the-hub-has-no-label-without-description-and-no-branch-or-commit.org`).
- **Opening it.** The card's title links to `/tasks/<session id>`.
- **Paging, filter and order.** The newest 50 sessions are loaded first and
  "Show more" loads 50 more, up to the newest 1000, with "Loaded the newest N
  of M sessions". The status filter is applied by the server (`status` on
  `GET /api/v1/sessions`), so it covers every session, not only the loaded
  ones; the repository filter still applies to the loaded sessions only.
  "Inbox order" orders the listed sessions as it does without tasks.
- **Live activity.** A card follows its session's event stream only while it
  holds one of four live slots shared by the dashboard's cards; the others
  wait in order. A browser keeps at most six connections per origin over
  HTTP/1.1 (how a hub on the LAN is reached), so a stream per running card
  held all of them and the page's own requests queued behind the streams. A
  card without a slot shows its status and whether it awaits input from the
  session list, refreshed every 30 seconds.
  Over HTTP/2 (TLS through the load balancer, approved 2026-11-17), a card that is on
  screen opens a per-session watch stream at the `card` level for its status,
  awaits-input and cost, and the 30-second refresh keeps only list membership and
  order. Over HTTP/1.1 the four event-stream slots and the 30-second refresh stay as
  described above. The design is at
  [REST-Service/API.md § Session watch streams](REST-Service/API.md#session-watch-streams).

### WINBOX-REQ1: "Show all" in the bell's list opens the inbox page, every item as a long list of cards `[status:proposed]`

Operator request, 2026-12-03, verbatim: "the popup displayed when clicking
the inbox bell icon should offer a way to take the user to a dedicated page
where all inbox items are displayed as a long scrollable list (the same type
of display we use to list all issues or requirements). Focusing a card or clicking
links inside it would still use the right column to load relevant content.
The list should be sorted by the regular inbox priority and auto updated from
time to time (not constantly as this may be too noisy)." (operator,
2026-12-03). Design brief:
[Design-System/WebUI/inbox-page.md](Design-System/WebUI/inbox-page.md).

- **The link.** The bell's list
  ([TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox))
  has **Show all** beside its heading, "Waiting for you": a link to the
  inbox page in the scope the current page was opened in (`org_id`,
  `project_id`). Following it closes the list. It is there whatever the list
  holds, an empty, loading or failed list included.
- **The route.** `/inbox`; `?item=<session id>` names the focused item, so a
  focus survives a reload and can be linked. The page has the workspace
  index's shell
  ([WSIX-REQ4](Workspace-Index.md#wsix-req4-the-browse-page-lists-filters-sorts-and-shows-one-item-in-detail-statusapproved)):
  the shared top bar (the title "Inbox", the global search), the left sidebar
  of running sessions, the centre column, the right sidebar, the shared status
  bar with the bell.
- **The list.** The centre column is the browse page's card list, the one the
  workspace index lists issues and requirements with (`CardList`), in its column
  layout: one column of full-width cards (at least 600 px wide when the centre
  is, so the related-options matrix fits), a listbox whose cards are its
  options. There is no second list implementation. A card is the item's
  answerable surface (WINBOX-REQ2); collapsed, it shows what a row of the
  bell's list shows (one component draws both). The page lists the whole inbox
  (`GET /api/v1/inbox` does not page; the inbox is the items waiting on one
  operator, tens, not thousands).
- **The order.** The server's: `GET /api/v1/inbox` in its `position` order
  (the next-item selector,
  [Inbox-Prioritization.md § Next-Item Selector](Inbox-Prioritization.md#next-item-selector)),
  taken through the same navigator the bell uses. The page sorts nothing
  itself and offers no other sort.
- **Focus and links load the right column.** A click on a card, `j` / `k`
  and the arrows (one Tab stop: the list; the focused card is its active
  descendant) focus a card and show its context in the right sidebar: the
  item's header and **Open session** above the session's changes (the changes
  sidebar in the session's branch scope, as on the task page,
  [RS-REQ9](Task-Details-Review-Sidebar.md): its changes and requirements). A click on
  the session's name in a card does the same: it does not leave the page (a
  middle click or "open in new tab" opens the task page, the link's address).
  The right sidebar holds no form: decisions are made in the cards
  (WINBOX-REQ2). Only **Open session** goes to the item's task page, as a
  click in the bell's list does (the app's inbox then has it on screen, so Next
  and Prev walk on from it).
- **The refresh rule.** The page reads the inbox when it opens, then once
  every 60 s while the tab is visible (the shared backed-off poll). A failed
  read doubles the wait before the next one, up to 5 min, so a failing server
  is not asked every minute; a read that answers, or Retry, brings the minute
  back. While the tab is hidden it reads nothing; coming back reads at once if
  the last read is 60 s old or more. A read never moves a card or the focus: it updates the
  cards already shown in place (their explanation, chips, question), and
  marks a card whose item no longer waits ("No longer waiting"), without
  removing it. New items, a changed order and the items that left are held
  back and counted by a quiet control in the list's toolbar, a row of fixed
  height above the cards ("2 new · order changed · 1 no longer waiting");
  choosing it shows the last read's order, the focused card still focused and
  brought into view if it moved. While nothing is shown (the first read, an
  empty inbox) a read is shown as it comes. Retry reads at once and shows what
  it read. When the WebUI reads the inbox stream
  ([API.md § The inbox stream](REST-Service/API.md#inbox-stream), FES-M13),
  the page reads on its `changed` frames instead of polling, still at most
  once every 60 s, under the same rule.
- **States.** Loading: card-shaped skeletons in the list, never an
  empty inbox. Empty: "Nothing waits for you", and that the list is read again
  every minute. A failed first read: why, and Retry, in the centre. A failed
  later read: the cards stay, and the toolbar says "Not refreshed: <why>"
  with Retry. A connected server whose items are missing and a server still
  indexing its sessions are said in the toolbar, as in the bell's list.
- **Keyboard.** The list is one Tab stop with the `focus-ring`. When not
  typing: `j` / ArrowDown and `k` / ArrowUp move one card, Enter moves into the
  focused card's form (its first control), `p` or Space opens its peek
  (WINBOX-REQ3), Escape leaves a form back to the list and, from the list,
  clears the focus; Alt+[ and Alt+] still walk the inbox. Keys typed into a
  field, a composer or a terminal are the field's. The controls in a card and
  in the right sidebar are Tab stops with the `focus-ring`.
- **Motion.** Under `ui.motion` and `ui.motionSpeed`
  ([Design-System.md § Motion](Design-System/Design-System.md#motion)): the
  cards' hover and focus changes use the motion tokens; scrolling a card into
  view is instant; the skeletons pulse only while motion is on. Nothing
  animates when a read arrives.

### WINBOX-REQ2: The cards are where the work happens, each kind answered in place `[status:proposed]`

Operator requests, 2026-12-03, verbatim: "So, what goes into the inbox as data
now? My expectation was that it will show the questions/feedback-requests forms
in their expanded state (or perhaps allowing me to switch between all expanded
or all-collaprsed initially, but clickable to expand), sessions that have ended
their turn and wait for input, sessions that require some kind of security
approval, etc." — "And actually, under an active manager, I expect that pretty
much everything will be questions and approvals" — "So the design should be
optimized for this" (operator, 2026-12-03). Design brief:
[Design-System/WebUI/inbox-page.md](Design-System/WebUI/inbox-page.md) § 1,
INBP-3, INBP-9..INBP-12.

The design target is a Manager-active inbox: nearly every item a (reframed)
question or an approval, worked top to bottom in the cards.

- **A card is the item's own form**, the component the task page (or the
  changes sidebar) uses for it, mounted as is, submitting through the same
  call: a blocked question or permission gate the question form; a Manager's
  reframed question the reframed form with its related-options matrix and the
  agent's original under "Ask the agent's question instead" (TDP-REQ26), not
  the raw agent question; an async feedback request the feedback form; an
  ended turn the agent's last message (bounded, **more** expands it) and the
  reply composer that sends the session's next turn; an approval request, a
  budget pause and a login request their task-page cards; a security approval
  (sudo or egress) the task page's gate card; a requirement approval the changes
  sidebar's requirement card (Approve / Reject / Comment); an interactive command its
  terminal ([Agent-Anti-Halting.md → AAH-REQ5](Agent-Anti-Halting.md#aah-req5-the-agent-hands-a-stuck-interactive-command-to-a-person-through-the-inbox-statusapproved)).
  Approvals show the decision first (what will happen, Approve / Reject), the
  evidence under **more**. An item the Manager acted on shows its one-line note.
- **Expanded by default, collapsible.** A toolbar toggle, **Expand all** /
  **Collapse all**, remembered per viewer in this browser; a collapsed card
  shows the summary row and expands on its own on a click or Enter.
- **After an answer** the card collapses to "Answered · Undo" and keeps its
  slot until the next read is applied (no other card moves); the focus moves
  to the next card's first control.
- **A read never takes a form away.** A card whose form has unsent input or
  the focus keeps what it shows; its fresh copy is held behind the refresh
  control like a new order (WINBOX-REQ1, "The refresh rule").
- **New kinds.** Security approvals, requirement approvals and interactive commands
  are inbox items
  ([Inbox-Prioritization.md § Inbox Items](Inbox-Prioritization.md#inbox-items),
  [REST-Service/API.md § Inbox](REST-Service/API.md#inbox)). Gap (2026-12-03):
  the server does not produce them yet; the WebUI renders them from the
  stand-in.

### WINBOX-REQ3: Every card can peek into its session's activity `[status:proposed]`

Operator request, 2026-12-03, verbatim: "Typically each card should allow me to
somehow quickly peek into the activity feed of its originating session
somehow" (operator, 2026-12-03). Design brief: INBP-13.

- **Peek** on every card (and `p` or Space when not typing) opens the session's
  latest activity under the card: the task page's activity feed in its embedded
  size (as TDP-REQ26's embedded session view), read-only, scrolled to the end,
  `max(320px, 40vh)` high, one Tab stop; Escape closes it.
- One peek is open at a time. It reads the session's events only when opened;
  a closed card reads nothing. It follows `ui.motion`.
- **Open session** still opens the task page.

<a id="winbox-req4-the-inbox-is-searched-by-tag-or-session-and-next-and-back-walk-the-matches"></a>

### WINBOX-REQ4: The inbox is searched by tag or session, and Next and Back walk the matches `[status:approved]`

The inbox search takes a tag name or a session name. While a search has matches, Next
and Back step only through them. A displayed question shows its tags and its
originating session, and each is clickable: it moves the UI to that tag's or that
session's search result. The tags themselves are
[Agent-Feedback.md → AFB-REQ8](Agent-Feedback.md#afb-req8-a-question-carries-free-form-tags-agents-change-at-any-time).
Operator, 2026-12-23, verbatim: "free-form tags associated with the questions. This
should be present both in the current old school fleet development question anwering
system and in the future agent harbor inbox. The tagging can be exposed through the
CLIs. The tags should be changable by the agents at any time. The search function
within agent harbor's inbox path and the question answering webui should allow a tag
name or a session name to be entered. Active search with matches then changes the set
of questions the user iterates through with the next/back buttons. When a particular
question is being displayed, the UI should show both its tags and the originating
session. Both indicators are clickable which then focuses/navigates the UI to the
equivalent of a search result for the particular session name or tag name ... and
yes, the search should allow entering a session name too". This page covers Agent
Harbor's WebUI. The old-school fleet question-answering web UI (the fleet tooling's
FastHTML questions app) is tracked there, not here. _Why:_ an operator working many
sessions answers one theme or one session's questions in a run, and needs the inbox to
narrow to that run and stay narrowed while they step through it. Design:
[Design-System/WebUI/inbox-page.md § 3](Design-System/WebUI/inbox-page.md#3-search-tags-and-the-originating-session)
(INBP-14..INBP-19; _Serves: AFB-REQ8, WINBOX-REQ4_). Grammar and scoped walk:
[Inbox-Prioritization.md § Searching the inbox](Inbox-Prioritization.md#searching-the-inbox).

- _Observed by:_ the shared matcher's case table (Rust and TypeScript), the
  navigator's and the page ViewModel's tests (scoped Next / Back / `j` / `k`,
  auto-advance, the empty match, `?q=` round trip, held forms through a tag
  change), the page's component tests (pills render, click and keyboard
  activation set the search and focus its first match; typing across the
  debounce, Enter and Escape in the field) and the bell's list tests (a pill opens
  the page on its first match; **Clear search** drops `?q=`).

<a id="wnotes-req1-the-notes-page-lists-the-rough-notes"></a>

### WNOTES-REQ1: The Notes page lists the rough notes `[status:proposed]`

_Approved 2026-12-04 by ZK (mobile-pwa, WNOTES-REQ1)._ It details the
Notes page that [Communication-Channels.md → Rough Notes](Communication-Channels.md#rough-notes)
names (approved 2026-11-27), over the notes routes of
[API.md](REST-Service/API.md) (`GET /api/v1/voice/notes`, its audio and
`DELETE`).

- **Where.** `/notes`, with "Record a note" opening `/notes/new`
  ([Phone-PWA.md § Voice Notes on the Phone](Phone-PWA.md#voice-notes-on-the-phone)).
- **Which notes.** Unreviewed by default; a choice of Unreviewed, Reviewed and
  All, kept in the URL (`?status=`). Oldest first, as the route returns them.
- **Each note** shows when it was captured (relative, the exact time on
  hover and to screen readers), the surface it came from, the page that was in
  focus as a link when there was one, and the transcript. A note whose
  transcription failed says "Couldn't transcribe this note" with the reason. A
  note with secrets removed says how many ("1 secret removed"). While its audio
  is kept, a Play control plays it from the audio route; once
  `retention_days` have removed it, the note says "Audio no longer kept".
- **Delete**, on each note, asks once ("Delete this note and its audio?") and
  removes it from the list; a failure says so on that note and keeps it.
- **Nothing yet.** With no notes in the choice: "No unreviewed notes" (or
  "No notes"), and "Record a note".
- **Distil** is not on this page until the Manager's distil step exists
  ([Manager-Agent.md → Distilling voice notes](Manager-Agent.md#distilling-voice-notes)).
- On a phone it follows [WUI-PHONE-REQ1](#wui-phone-req1-the-shell-on-a-phone).
- **A browse page.** _Approved 2026-12-05 by ZK (mobile-pwa, the Notes page
  amendment after ux-home's review)._ `/notes` is drawn in the shell that the inbox page
  and the workspace index share (WINBOX-REQ1, WSIX-REQ4): the task page's
  top bar with the sidebars' toggles and the search box, the left sidebar,
  and the status bar. The notes are that shell's card list in the centre
  column, below the status choice and "Record a note": one Tab stop; `j` and
  `k` move between notes, Enter moves into the focused note's controls, and
  Escape clears the focus. A note is drawn on the shared card surface, not in
  a box of its own, in the shell's grid of cards, and shows its lines, the
  first three lines of its transcript, its audio and Delete, so a phone, where
  the sidebars give way, needs nothing more. Clicking a note focuses it. The
  right sidebar ("Contents") shows the focused note in full: its whole
  transcript, its lines, its audio and Delete. `?note=<id>` focuses a note
  (`?status=` is left out while it is Unreviewed). Choosing another status
  clears the focus; deleting the focused note focuses the next one, or the
  previous one when it was the last.
- _Observed by:_ the page ViewModel's tests (the choice, the states, delete
  and its failure, the focus and its keys, over a stand-in notes API);
  Storybook stories of a list, a focused note, an empty list, a failed
  transcription, a deleted audio and a phone width, in the
  `states-notes-page` and `phone` review groups; and Playwright on the Pixel 7
  profile against a real hub, where a note captured at `/notes/new` is listed
  with its transcript and then deleted.

#### Human Feedback System

When an agent requests human feedback during a long-running task, the WebUI provides
a structured interaction flow:

**Feedback Request Activity Card** (in the timeline):

- Appears as a distinct activity card with type label "FEEDBACK REQUEST"
- Shows the agent's question prominently in a bordered container with `border-brand-primary` accent
- If predefined choices are provided, renders radio-style option buttons for selection
- Includes a textarea for free-text responses (always available, even when choices exist)
- "Submit Response" button triggers response submission to the server
- Status badge indicates the request state: pending (pulsing accent), responded (green check), expired (muted)
- Timestamp of when the request was created

**Feedback Response in Timeline** (after submission):

- Displayed as a UserCard-like entry authored by the person who answered
  (`respondedBy`): "YOU RESPONDED" for the viewer's own answer, "<name>
  RESPONDED" for another operator's
- Contains the selected choice (if applicable) and/or free-text response
- Timestamp of when the response was submitted

**Blocking Question Activity Card** (in the timeline — the agent is STOPPED):

A synchronous, blocking `agentQuestion` (the third-party agent asked the user a question through
its own mechanism and **blocked its own turn** until answered — see
[Agent-Question-Automation.md](Agent-Question-Automation.md)) is distinct from an async feedback
request: the agent is **not** still working, it is **stopped** waiting for this exact answer.
When the question's category is **not** in the Manager's mandate (so the Manager will
not answer it automatically), the WebUI surfaces it as an **inline, answerable card in the
activity timeline**:

- Type label **"AGENT QUESTION"** (distinct from "FEEDBACK REQUEST"), rendered with the
  **blocked** visual treatment (amber/red pulsing accent, "Agent stopped — needs your answer"),
  not the cyan "still working" accent used by feedback cards.
- Renders the question prompt, and — per the question kind — radio options (single-choice),
  checkboxes (multi-choice), a free-text field (free-form), or approve/reject buttons
  (confirmation). Keyed off the proposed `SessionEvent::AgentQuestion` timeline event.
- The human answers **inline**; on **Submit**, the answer is delivered through
  `Session::deliver` and the agent **unblocks and continues** — the response then renders as the
  responded entry described above.

**Inbox-on-stop.** If the session **stops / goes dormant** while a blocking question is
unanswered, it is routed to the **Input-Required inbox** (see §Header Input Required Indicator /
Input Required Modal) exactly like a session whose agent **ended its turn** awaiting user
action. It lands in the **Blocked (agent stopped)** bucket — sorted ahead of async feedback
requests — with the same amber/red pulsing highlight and "Needs your input" label used for
ended-turn sessions. Answering from the inbox delivers through the same `Session::deliver` path
(resuming the session if it went dormant). This reuses the `SessionAwaitingInput` →
blocked-bucket / `WebUiInbox` routing in [Notification-Routing.md](Notification-Routing.md).

**"Needs Follow-up" Badge** (on session cards in the task feed):

- Small badge rendered next to the status indicator on SessionCardView
- Text: "Needs Follow-up" (single pending) or "N pending" (multiple pending)
- Uses `bg-brand-light` background with `text-brand-primary` text
- Subtle CSS pulse animation draws attention to pending requests
- Hidden when no feedback requests are pending

**SSE Event**: The server emits a `feedback_request` event with payload:

```json
{
  "id": "fb-uuid",
  "question": "The agent's question text",
  "choices": ["Option A", "Option B"],
  "context": "Additional context for the user"
}
```

Active tasks show live streaming of agent activity (3 fixed-height lines):

- Thoughts: Single line with description
- File edits: Single line with filename and diff stats
- Tool usage: Single line showing tool name and status, or two lines (tool + indented last_line output)
- **Live updates via SSE**: Active session cards continuously update by scrolling events upward as new events arrive

**Draft Card Layout (Variable height):**

- Text area for task description (expandable)
- Single row of compact controls (repository, branch, model selectors + Go button)
- Keyboard navigable: Arrow keys select, automatic focus on textarea
- Enter key submits task when textarea is focused

#### Task Entry Card (InstructionsCard)

A single unified task entry component is used across all contexts — task feed,
new task page, session activity chat, and fork points. This ensures a consistent
user experience everywhere. The component is identical in all contexts, with
only the "Fork Point" label and yellow accent added at fork points.

Repository and branch selection is delegated to the manager agent and the
Advanced Options Modal — not shown in the main action bar. This keeps the
card clean and focused on the task description and model selection.

An empty task card is always visible at the top of the task feed for immediate task creation:

- **Always-visible text area** for task description with markdown support
- **Single line of compact controls** below the text area:
  - Left side: Agent Selector (displays agent software + model pairs, with arena modes)
  - Right side: Save status indicator, context usage %, "Options" button (≡), "Go" button
  - All controls fit on one row for a clean, horizontal layout
- **Agent Selector** (ModelsDropdown component):
  - Displays agent/model pairs (e.g., "Claude Opus 4.6", "Codex", "GPT-4o")
  - Arena modes at the top of the dropdown, separated by a divider (see [ArenaMode.md](ArenaMode.md))
  - Arena mode is mutually exclusive with individual agent selection — arena modes have a minimum count of 2 (a pair of agents to compare)
  - Multi-select with per-agent instance counters (+/-)
  - Selected agents appear as badges with inline −/+/× controls
  - Consistent height whether empty or populated (no visual jumping)
  - Width grows naturally as badges are added (w-fit), starts compact
  - **Keyboard Navigation** (matches TUI agent selector in [TUI-PRD.md](TUI-PRD.md)):
    - Clicking the control area or pressing any key opens the dropdown with focused filter input
    - Typing filters the dropdown list in real time (fuzzy matching)
    - Up/Down arrows navigate through filtered options, highlighting the current item
    - Enter adds the highlighted option as selected (or toggles arena mode)
    - Left/Right arrows adjust instance count for the highlighted item
    - Escape closes the dropdown without changes
  - **Dynamic Dropdown Positioning**: Dropdown opens above the control when the InstructionsCard is near the bottom of the viewport (task details), and below when near the top (fork points). Position is calculated dynamically based on available space.
  - **Save Status**: A small, unobtrusive indicator (not a button-sized badge) — shown only when unsaved/saving/error, hidden when saved
  - **Persistent Selection**: Last-used agent selection is persisted via `GET/PUT /api/v1/user/preferences/agent-selection` so choices made in the TUI are reflected in the WebUI and vice versa. On first load, the selector pre-populates from this endpoint.
- **TAB navigation** between controls
- **Multiple draft tasks** supported - users can have several draft tasks in progress, new ones inserted at the top. The delete/remove button on each draft card is only shown when there are 2 or more drafts on screen. When there is exactly 1 draft, the delete button is hidden since the user always needs at least one draft card.
- **Auto-save drafts** to server and restore across sessions and devices (debounced, 500ms delay)
- **Default values** from last used selections
- **Context-sensitive keyboard shortcuts**:
  - While focus is inside the new task text area, footer shows: "Enter Launch Agent(s) • Shift+Enter New Line"
  - "Agent(s)" is plural if multiple agents are selected
  - Enter key launches the task (calls Go button action)
  - Shift+Enter creates a new line in the text area
- **Validation messages wait for the user**: an untouched card is incomplete,
  not in error, and shows no validation message ("Prompt is required",
  "Select at least one model", "Select a repository"). They appear once the
  user edits the card (types in the prompt, changes the models or the
  repository) or tries to launch it (Enter in the text area while the card
  cannot launch); from then on every requirement still unmet is listed, so a
  disabled Go button always has its reason beside it. Focusing a control,
  hydrating a saved draft and filling a default branch are not edits.

##### Task Description Text Area

- **Multi-line editor** with auto-expand up to a maximum height
- **Placeholder**: "Describe what you want the agent to do..."
- **Auto-save indicator**: Visual indicator in bottom-right corner
  - Unsaved (gray) → Saving... (yellow) → Saved (green) → Error (red)
- **AI assistance indicator**: Shows when AI suggestions are available

##### Repository Selector Details

- **Dropdown with fuzzy search** using TOM Select
- **Enterprise mode**: Curated list from workspace configuration
- **Local mode**: Auto-populated from previously used repositories
- **Validation state**: Shows reachability check status
  - idle → validating (spinner) → valid (green check) → invalid (red X with error message)
- **Recent repositories**: Quick access to recently used repos
- **Repository-free option**: The selector always offers an explicit
  "No repository" entry (`repo.mode = "none"`), which launches a
  local-runtime task against an enrolled executor without a Git checkout.
- **Default selection**: A newly created draft starts **repository-free**
  (`repo.mode = "none"`). See the decision note under
  [Branch Selector Details](#branch-selector-details).

##### Branch Selector Details

- **Shown only for drafts that have a repository.** When the selected
  repository is the repository-free entry (`repo.mode = "none"`) the branch
  selector is **not rendered at all** — a task with no checkout has no branch
  to pick.
- **Dropdown with fuzzy search** using TOM Select (when rendered)
- **Live autocomplete** from git repository
- **Branch caching**: Per-repository branch cache with debounce refresh
- **Validation state**: Branch existence check
- **Default**: Current branch or main/master — applies once a repository is
  selected, not to the repository-free default.

> **Decision note (repository-free default).** This behaviour was decided
> deliberately; it is not drift. Commit `0d3a9a45f`
> ("feat(drafts): persist repository-free task drafts") changed the new-draft
> default from `repo: { mode: 'git', url: '', branch: 'main' }` to
> `repo: { mode: 'none' }`. The previous default was **unpersistable**: an
> empty `url` fails `url::Url::parse` in the drafts handler, so a draft
> carrying it could never round-trip through `POST/PUT /api/v1/drafts`. It
> only ever "worked" because the dashboard never sent it to the server.
>
> An earlier revision of this section required the branch selector to render
> unconditionally with a `"Branch"` placeholder, and
> [WebUI-Test-Scenarios.md](WebUI-Test-Scenarios.md) asserted the same. Those
> requirements predate the repository-free default and were **stale**, not
> violated: the implementation in
> `webui/shared/src/components/task-feed/draft/DraftTaskCardView.tsx`
> (`<Show when={props.selectedRepository?.mode !== 'none'}>`) is correct, and
> this spec has been corrected to match it rather than the reverse.

##### Agent Multi-Selector Details

- **Multi-select interface** with instance counts
- **Display format**:
  - Single model: "Claude 3.5 Sonnet"
  - Multiple models: "Claude 3.5 Sonnet, GPT-4o"
  - With counts: "Claude 3.5 Sonnet ×2, GPT-4o"
- **Instance controls**: +/- buttons to adjust instance count per model
- **Model status**: Real-time availability indicators
- **Model capabilities**: Hover tooltip with context window, pricing

##### Arena Mode (Blind Model Comparison)

Arena mode enables blind, head-to-head comparison of AI models with ELO-based
pairing. See [ArenaMode.md](ArenaMode.md) for the full specification.

- **Activation**: Arena options appear at the top of the model picker dropdown
  (not as a separate toggle button). Options: Arena High Effort, Arena Balanced,
  Arena Low Cost, Arena Random.
- **Display**: When selected, model badge shows "Arena: Balanced" (or selected mode)
  instead of specific model names. Models are revealed only after the user votes.
- **Pairing**: Server-side, ELO-based pairing ensures comparable-strength models
  compete. "Arena Random" disables ELO matching for truly random pairings.
- **Active Card Display**: When running, card splits into side-by-side panes showing:
  - Left pane: Primary agent (name, status, elapsed time, token count, output)
  - Right pane: Opponent agent (same layout)
  - Each pane has independent scrolling for output
- **Resolution**: Winner/Loser determined by completion; user can "Keep" either result
- **Card Title**: Prefixed with ⚔ when arena mode

##### Advanced Options Modal

Accessed via an Options button, the Advanced Options Modal provides:

- ☐ **Send to** (the operator, 2026-11-18, asked to choose "whether I'm sending a prompt to a manager or not, under what model"): Auto (the router), Manager conversation, Web chat, or Coding task (decided 2026-11-19); opened from the home input's settings icon as the **Advanced Launch Task dialog** ([WHOME-REQ4](#whome-req4-the-input-names-no-model-or-repository-settings-open-the-advanced-launch-task-dialog))
- **Execution strategy**: Auto (default), One-off, Planning, Research, Custom
- **Max iterations**: For iterative strategies
- **Review mode**: Enabled/disabled, parallel/sequential
- **Timeout settings**: Session duration limits
- **Account**: one row per agent of the draft, opening the [account picker](#webui-account-picker) (WPAR-REQ4): an account pins the launch to it, an Auto entry picks a strategy (ACCP-REQ2). The default is the `balanced` Auto entry. The launch request carries one `agents[]` entry per agent of the draft (with `count` when the draft has several instances of it), so each row's choice lands on its own entry.
- **Delivery options**: Target branch, PR creation settings
- **Context attachments**: Files to include in initial context
- **Scheduling**: Collapsed by default. See [Scheduling sub-section](#scheduling-sub-section-s8-deferred) below.

##### Scheduling sub-section (S.8 DEFERRED)

**Status**: backend REST surface (`POST
/api/v1/scheduled-tasks/validate-schedule`) ships in S.3 with
coverage in
`crates/ah-rest-server/tests/scheduled_tasks_validate_rest.rs`.
The WebUI section, its debounced preview and the Schedule path are
built (branch `ux-gaps`, 2026-11-24; the operator: "You should build the
gaps that were identified."): the dashboard's draft card and the home
page's Send to: Coding task mount it, and Schedule posts
`/api/v1/scheduled-tasks` with the task as `target: {kind: "task",
task_payload_json}` and opens `/scheduled-tasks/{id}`
(`webui/shared/src/viewmodel/scheduled-launch.ts`; tests
`scheduled-launch.test.ts`, `home-gaps.test.tsx`). Not built of the list
below: the RRULE/ISO-duration/natural-language inputs (the field is a
cron expression), the searchable timezone picker (a text field with the
browser's zone), the retention fields, the Name field (the name is the
prompt's slug) and the Playwright spec
(`webui_options_dialog_previews_next_fires`).

When the operator expands the Scheduling sub-section of the Advanced
Options Modal, the task entry card becomes a **Scheduled Task** editor:
on submit, the WebUI POSTs to `/api/v1/scheduled-tasks` instead of
`/api/v1/tasks`. Every other Advanced Options field carries over to
the stored `task_spec`. See [Scheduled-Tasks.md](Scheduled-Tasks.md)
for the full data model.

- **Enable Scheduling**: Toggle switch. When off (default), the
  remaining fields are hidden and the launch button stays as "Go".
- **Schedule Spec**: Single-line text input accepting:
  - 5-field POSIX cron (`"0 * * * *"`, `"@daily"`)
  - ISO 8601 duration (`"PT2H"`, `"P1D"`)
  - RRULE subset (`"FREQ=WEEKLY;BYDAY=MO"`)
  - Natural-language hint (`"every hour"`, `"every weekday at 9am"`)
- **Live preview**: As the operator types, a debounced (500ms) call to
  `POST /api/v1/scheduled-tasks/validate-schedule` returns the
  parsed canonical spec + the next 5 wall-clock fires in the
  configured timezone. The preview panel renders:
  - The canonical echo (`"Cron 0 9 * * 1-5 Europe/Berlin"`)
  - A bulleted list of the next 5 fires (relative + absolute)
  - Any parse errors inline (red, with the column index of the
    offending token).
- **Timezone**: Searchable IANA timezone picker (default `UTC`).
  Includes a "Use my browser timezone" affordance that pre-fills the
  detected `Intl.DateTimeFormat().resolvedOptions().timeZone`.
- **Concurrency Policy**: Radio buttons — `Allow` (default), `Forbid`,
  `Replace`. Hover tooltips explain each.
- **Misfire Policy**: Radio buttons — `RunOnce` (default), `RunAll`, `Skip`.
  Selecting `RunAll` reveals a numeric field for
  `catch_up_window_secs` (default 21600).
- **Jitter (secs)**: Numeric input 0..`scheduled_tasks.jitter_cap_secs`
  (default 0). Inline help: "Adds a random delay up to N seconds to
  each fire — useful when many scheduled tasks fire at the same
  cron boundary."
- **History Retention**: Two numeric inputs (`Max Completed Runs`,
  `Max Failed Runs`; defaults 100 / 100).
- **Natural-language Hint**: Optional free-text description stored
  verbatim on the row (used by the dashboard view and the manager
  agent).
- **Name**: Human-friendly name (used in dashboards). Defaults to a
  slug derived from the prompt's first sentence.

When the operator submits, the launch button label changes to
**"Schedule"**, the WebUI POSTs to `/api/v1/scheduled-tasks`, and
the response is used to navigate to the **Scheduled Task Detail**
page (see below).

##### Autocomplete System

Amended (operator, 2026-11-24): "Are all the auto-complete features of the
instructions composer in the old dashboard page migrated to the instructions
composer in the task details and new conversation pages? They should be. The
spec talks about some differences in behavior between auto completion in
running sessions and new tasks that must be honoured." and "It's quite
possible that the auto-complete is more developed in the TUI dashboard. Most
of its logic shuold exists in the server. The REST API related to it must be
feature complete".

Every instructions composer of the WebUI completes the same way, following
the TUI's ([Task-Entry-TUI-PRD.md §6.1](Task-Entry-TUI-PRD.md#61-autocomplete))
with the token rules of [`ah autocomplete`](CLI/completion.md#ah-autocomplete).
The completion is computed by the server
([API.md → Composer Autocomplete](REST-Service/API.md#composer-autocomplete));
the WebUI tokenizes, shows and edits.

###### WAC-REQ1: One autocomplete in every composer

☐ Proposed. The new-conversation page, a conversation's reply input, the task
page's follow-up, the Manager popup and the dashboard's draft card all use
one field (`ComposerField`), one ViewModel (`AutocompleteVM`,
`webui/shared/src/viewmodel/autocomplete-vm.ts`) and one menu
(`AutocompleteMenu`). A composer differs only by its **mode** and its context
(WAC-REQ2); no composer has a completion of its own.

- _Observed by:_ `webui/shared/src/viewmodel/__tests__/autocomplete-vm.test.ts`;
  the stories `task-details-instructionscard--autocomplete-*`.

###### WAC-REQ2: The mode decides what is offered and what it completes against

☐ Proposed. A composer is in **new-task** mode when what it sends starts
something (the new-conversation page, the dashboard's draft card) and in
**session** mode when it goes to a running session (the task page's follow-up,
the Manager popup, an open Manager conversation, which goes to the fork that
serves it).

|                                | New task                                                                                                                                                                           | Running session                                                                                                            |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Completes against              | the repository the task names, at its branch (the draft's chips); with none named (the new-conversation page, WHOME-REQ4), the workspace's, else the most recently used repository | the session's own workspace, so the files the agent added or changed are offered (`session_id`)                            |
| `@` files                      | the repository's tracked files                                                                                                                                                     | the session workspace's files, the agent's additions marked "added in this session"                                        |
| `/`                            | the repository's workflows (`.agents/workflows/`)                                                                                                                                  | the agent's commands (the harness's own slash commands, such as `/compact`), then the workflows                            |
| `` ` `` shell commands         | offered (the dashboard's command palette)                                                                                                                                          | not offered: the agent is not a shell ([CLI/completion.md](CLI/completion.md#ah-autocomplete): "a dashboard-only surface") |
| Workspace terms (a plain word) | when the deployment turns them on (`workspace-suggestions`, default off as in the TUI)                                                                                             | the same, from the session's workspace                                                                                     |
| `/` and `~` filesystem paths   | not offered: they complete the operator's own machine, which the browser does not have; the TUI keeps them                                                                         | not offered                                                                                                                |
| ↑ history (empty input)        | the operator's earlier task prompts in this context                                                                                                                                | the operator's earlier messages to this session                                                                            |
| Menu header                    | "Workflows", "Files"… "for the new task"                                                                                                                                           | "Agent commands and workflows", "Files"… "in this session"                                                                 |

###### WAC-REQ3: Token rules

☐ Proposed. A trigger counts only at a token start: the line's start, or after
whitespace, `"` or `'`; `src/lib.rs` and `user@example.com` open nothing. The
needle runs from just after the trigger to the caret and may hold `/` and `.`.
`@` opens from its first character; `/` and `` ` `` open on the trigger with
the cached list; `//` opens nothing. Caret movement (arrows, Home, End, a
click) re-evaluates the token under the caret. A completion replaces the whole
token, trigger included, followed by a space; a directory ends with `/` and
keeps the menu open to descend.

###### WAC-REQ4: Keys

☐ Proposed. While the menu shows candidates:

| Key                               | Does                                                                                                                                                             |
| --------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ↓ / ↑                             | highlight the next / previous row; the ends stop (no wrap), as the TUI's menu                                                                                    |
| Tab                               | one candidate, or a highlighted row: insert it; else insert the shared continuation, then the shortest completion's rest; nothing to insert: Tab moves the focus |
| Enter                             | insert the highlighted row, else the first                                                                                                                       |
| Escape                            | close the menu; it stays closed until the text changes                                                                                                           |
| Pointer                           | hovering highlights, a click inserts; the field keeps the focus and caret                                                                                        |
| Ctrl+Enter / ⌘+Enter, Shift+Enter | unchanged: send (and stay, WHOME-REQ10), new line                                                                                                                |

With no menu, ↑ in an empty input recalls the previous prompt of the history
and ↓ the next (Task-Entry-TUI-PRD §3.1 `keys:history-prev`); a recalled
prompt that is edited leaves the history. The TUI's Right-arrow quick select
is not taken: the TUI's own code does not implement it (its arrows move the
caret).

###### WAC-REQ5: Ghost text

☐ Proposed. At a line's end the field shows, after the caret, the shared
continuation of every candidate (the lighter dim) then the rest of the
shortest one (brighter); with a row highlighted, the rest of that row. Nothing
is drawn over typed text.

###### WAC-REQ6: The server completes

☐ Proposed. The composer asks `GET /api/v1/autocomplete` with the trigger, the
needle, the mode and the context (`repository_id` and `branch`, `session_id`,
or `workspace_id`), ~30 ms after the last keystroke, the earlier request
aborted. The rows (label, replacement, kind, detail) and their order are the
server's. Until the server serves that route, the composer asks the
per-repository `GET /api/v1/repositories/{id}/autocomplete` for the repository
the context names (a session: its `vcs.repo_url` matched to an indexed
repository), which offers neither the session's workspace nor the agent's
commands. The history is `GET /api/v1/prompt-history`.

###### WAC-REQ7: Every state is visible

☐ Proposed. The menu says "Searching…" while the first answer is awaited (a
repeated needle opens at once from the cache, then refreshes), "Nothing
matches “…”." when there is nothing, and "Completion is unavailable." with
the reason when it cannot ask (no indexed repository, the server lacks the
route, the request failed). It never fails silently.

###### WAC-REQ8: Accessibility

☐ Proposed. The field carries `aria-autocomplete="list"`, `aria-controls` the
listbox and `aria-activedescendant` the highlighted option; each row is an
`option` with `aria-selected`; the states of WAC-REQ7 are `role="status"`.
Each row shows its kind as a word and an icon, never by colour alone.

##### Task Launch Keyboard Shortcuts

In the composer (every page; the status bar shows those of the focused field,
and the All shortcuts panel lists them under Composer):

| Action                      | Shortcut                                                                               |
| --------------------------- | -------------------------------------------------------------------------------------- |
| Send / launch task          | Enter (in the text area; Go)                                                           |
| Send in background          | Ctrl+Enter / ⌘+Enter (new-conversation page, WHOME-REQ10; elsewhere it sends as Enter) |
| New line                    | Shift+Enter                                                                            |
| Completion: choose / insert | ↑ ↓ / Tab, Enter (WAC-REQ4)                                                            |
| Dismiss the completion menu | Escape                                                                                 |
| Previous / next prompt      | ↑ / ↓ in an empty text area                                                            |
| Open options                | Ctrl+Shift+O / Cmd+Shift+O                                                             |
| Next field                  | Tab                                                                                    |
| Previous field              | Shift+Tab                                                                              |

#### Task Details Page

Clicking on any task card navigates to a task-specific details page (route-linked), preserving browser history for back/forward navigation:

##### Operator Design Decisions (2026-11-05)

After using the page on the real fleet the operator called it "very user-unfriendly" and made the eight decisions below, and later reported that the Storybook top bar's status chips overlap the breadcrumb text (a ninth requirement, no overlap at any width), and two more: opening a sidebar resizes the terminal and hides none of it, and Activity and Terminal switch by visibility only. Each is a numbered requirement (`TDP-REQ1` to `TDP-REQ15`) with its design and observable check in [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md), tracked by the [milestone ledger](../milestones/2026-11-05-WebUI-Task-Details-Page.milestones.org). They are operator decisions: the quoted text is verbatim, and where a bullet elsewhere in this section contradicts one of them, the decision wins and the other bullet is corrected when it is next touched. The Storybook task-details design of April 2026 (`Pages.stories.tsx` `TaskDetailsPage` as of commit `c82ebc612f1`, with `SessionBreadcrumbs`, `HeroCard`, `InstructionsCard` and `SessionTimelineScrubber`) is the **reference design** for the page and the live route follows it (see the departures table below).

1. **Instant "Next" through pre-loading and off-screen rendering.** _"The UI should perform some pre-loading and off-screen rendering, so when I click the Next button, this is an immediate change (just something in the DOM gets hidden and another thing gets unhidden)."_
   - The page keeps the **next inbox item** (the one the [next-item selector](Inbox-Prioritization.md#next-item-selector) would pick) mounted off-screen: its page content, its terminal attachment and its latest snapshot are loaded and rendered, hidden with `hidden`, `inert` and `aria-hidden`, so activating Next swaps visibility and nothing else. No fetch, route load, WebSocket handshake or xterm.js mount happens on the click path.
   - A warm item is **read-only until shown**: its terminal attaches as a watch-only follower (no keystrokes are forwarded, whatever the input focus), its question form cannot be submitted and it records no "seen" marks. Showing it upgrades it to interactive; the item that was shown stays warm for Prev.
   - The warm set is bounded (shown, next and previous). An item leaves the set when the selector stops proposing it or the set overflows, and its terminal attachment is closed then. A hidden terminal obeys Terminal size & column layout below: attaching it never changes the PTY size.
   - If the selector re-ranks while an item warms, the stale warm item is dropped and the new answer warms. Next shows the item that is warm for the current selector answer and falls back to a normal load only when none is ready (the first click after a cold start).
   - Ownership: the selector and its navigation (the status bar's bell and Next in inbox, and Alt+[ back, TDP-REQ21) belong to the inbox work; this section specifies only the warm-cache contract that navigation relies on.
2. **One top bar, no redundant breadcrumbs.** _"The top-bar design doesn't match the spec IMO. It has two redundant breadcrumbs."_
   - The page has exactly **one** header row, the [Header model](WebUI-Task-Details-Page.md#header-model-shared-by-tdp-req2-5-6-8-9) of 2026-11-18/19: left sidebar toggle, hamburger menu (decision 8), workspace selector, title (title first, TOP-63), pie, priority chevrons (decision 5), active-agent icons, then the Share and Open in IDE icons, search and the right sidebar toggle; the inbox is in the status bar (TDP-REQ21). The global navbar's `workspace / task` trail and the `SessionBreadcrumbs` workspace segment are the same information twice. On this route the global navbar is **not rendered**, and `SessionBreadcrumbs` is the only breadcrumb; its first item is the workspace selector (amended 2026-11-18, TDP-REQ2), shown once; the hamburger menu's Dashboard entry is the way back.
3. **The earlier Storybook design is the reference.** _"In the past I've worked on the design of the task details page in StoryBook ... see if the design I had created back then is still there."_ It is; see the departures table below.
4. **No Instructions Card while the terminal is shown.** _"When the terminal is displayed, the agent instructions card at the bottom of the screen doesn't need to be displayed because the native TUI of the third party agent has its own input box."_
   - In the TUI and LLM views the bottom Instructions Card collapses to its bottom row (the view switch, the indicator group and, in TUI, **Watch only**; [TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)) and the terminal takes the rest of the space. The GUI view keeps the whole card. For an ended or watch-only terminal the composer stays hidden too; instructions to such a session are sent from the GUI view.
5. **Priority is a light indicator in the top bar.** _"The row that is used to specify the priority is not needed. The priority can be visualized as some kind of light indicator (with multiple upward pointing chevrons) to indicate the priority. Clicking on it brings a menu to set the priority. This can be just in front of the task name in the top bar."_
   - The priority part of the inbox strip row is removed. A **priority light** sits between the pie and the task title: upward chevrons laid side by side, with a glow in the existing priority tones (three chevrons are always drawn; `urgent` lights three, `high` two, `normal` one, `low` none). It has an accessible name ("Priority: high") and a tooltip. Clicking opens a menu with one entry per level, the current one checked; choosing calls the same priority API the row used.
   - Warmth and the selector's explanation line are not priority: they stay with the inbox strip.
6. **Portal and Account limits leave the top bar.** _"The Portal and Account limits links should not take space in the top bar."_ They live in the hamburger menu (decision 8).
7. **The session timeline is a discreet strip on the top bar.** _"I think the timeline is interesting, but I think we can make it much more discreet by drawing it as the bottom layer of the top bar. The primary value for me is the fact that it can quickly show the moments this task was idle. Placing the mouse over the timeline can show a tooltip-like popup with the nearest event (where events are things like started sessions, compactions, commits, etc). These events can have clickable information that allows you to examine the respective item of interest."_ (This replaces the earlier request to make the control self-explanatory with a legend.)
   - The scrubber becomes a thin strip along the top edge of the viewport, above the header row (amended 2026-11-18, TDP-REQ7), in subtle low-contrast tones. Its main encoding is active versus idle time (idle spans drawn distinct, using the idle model of Session-Analytics.md). Hovering shows a popup with the nearest event (session started or ended, compaction, commit, question, sub-agent, turn end, recorded moment) whose links open the item: the commit's diff, the moment's screen (click-to-seek), the compaction summary, the session. Fork here (the "Create Branch" of before, renamed by the operator on 2026-11-18) stays reachable from the popup on a snapshot moment. Details and checks: TDP-REQ7. Two further requirements come from the operator's report that the sessions sidebar empties after rapid Next and does not follow the focused session: it keeps the last good list and says when it is stale (TDP-REQ12), and its highlight is the route's session (TDP-REQ13).
8. **The brand label becomes a hamburger menu.** _"The 'Agent Harbor' label in the top bar can just be hamburger menu where everything is discoverable."_
   - The logo and label are replaced by a hamburger button opening a menu with **every navigation destination**: Dashboard, Portal (every portal page the deployment shows), Account limits, Analytics, Org & Heartbeat, Settings and any other destination the navbar carries. Only task-relevant controls remain in the top bar. The menu is built from the nav registry, so a new destination is added there, not in the bar. It is keyboard operable (Enter/Space opens, arrows move, Escape closes and returns focus) and every entry is a real link.

**Operator decisions of 2026-11-18 and 2026-11-19.** The operator's later
decisions about the shared page shell (one top-bar row, the status bar, the
timeline at the top edge, the Instructions Card's bottom row, the cardless
feed, the feedback rows) are TDP-REQ18 to TDP-REQ25 in
[WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md); the left sidebar,
the sidebar toggles and the home page are WHOME-REQ2, WHOME-REQ3 and
WHOME-REQ7 to WHOME-REQ9 above; the right sidebar is RS-REQ9 to RS-REQ20 in
[Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md). Where a bullet
in this section differs from them, they win.

###### Departures from the reference design

| Reference design (Storybook)                                        | Shipped page before 2026-11-05                                               | Resolution        |
| ------------------------------------------------------------------- | ---------------------------------------------------------------------------- | ----------------- |
| One header row: toggle, menu, one breadcrumb, inbox, search, toggle | Global navbar (logo, label, links, trail) stacked above a second header      | Decisions 2, 6, 8 |
| Breadcrumb is task title, fork name and a thin progress bar         | Navbar trail `workspace / task` plus `SessionBreadcrumbs` `workspace → task` | Decision 2        |
| No priority row                                                     | Separate strip row for priority and warmth                                   | Decision 5        |
| Instructions Card only under the activity feed                      | Card also shown under the terminal, duplicating the TUI input                | Decision 4        |
| Scrubber explained, marks labelled                                  | Marks carry only an aria-label; no legend                                    | Decision 7        |
| Navigating between items stays in the page                          | Each item loads on click                                                     | Decision 1        |

- **Header**: Task ID, status, repository, agent, timestamps, duration
- ☐ **Inbox context** (when the page was reached through **Next**, or a session of the task waits for the operator): a strip under the header with the selector's explanation line and position ("2 of 5"); for a session the operator is [unfamiliar](Inbox-Prioritization.md#the-operators-memory-of-a-session) with, the executive summary above the timeline; and the waiting item's question card — with the manager's draft when there is one — docked above the Instructions Card, so it is answered in place
- **Layout**: Header plus a three-column design with collapsible sidebars
  - **Header**: Contains sidebar toggle buttons and session breadcrumbs
    - **Left Toggle**: VS Code-style sidebar icon (left edge of header bar), toggles task list panel
    - **Right Toggle**: VS Code-style sidebar icon (right side), toggles files/diff panel
    - **Session Breadcrumbs**: Displayed in the header alongside the Agent Harbor logo
      - **Session Graph Model**: Sessions within a task form a directed acyclic graph (DAG), not a simple tree:
        - **Branching**: A session can spawn child sessions (e.g., implementation → reviewers)
        - **Merging**: A session can have multiple parents (e.g., supervisor merges implementation + review outputs)
        - **Compaction continuations**: When an agent's context is compacted, the continuation session is the same logical session in a new context window. Compaction is visually indicated (not hidden) so users can inspect the starting prompt after compaction and understand where context boundaries fell.
        - **Parallel roots**: Multiple agents starting independently on the same task create multiple root sessions
      - **Breadcrumb Bar**: the workspace selector, then the pie, the priority chevrons, the title and the active-agent icons (the [Header model](WebUI-Task-Details-Page.md#header-model-shared-by-tdp-req2-5-6-8-9)); until 2026-11-18 it was "workspace → task description → fork name [progress bar]"
        - ☐ Amended (operator, 2026-11-18/19): the breadcrumb is the workspace selector, then the pie, the priority chevrons, the title (plain text, longer maximum width, not a dropdown) and the active-agent icons; there is no progress bar, no "N/M" count and no copy button. The pie opens the anchored Task Progress Viewer, whose top row holds the branch name with its copy button. Where the bullets below differ, [TDP-REQ18](WebUI-Task-Details-Page.md#tdp-req18-the-top-bar-is-one-decluttered-row-shared-by-every-page) and [TDP-REQ19](WebUI-Task-Details-Page.md#tdp-req19-the-pie-opens-an-anchored-progress-popup-headed-by-the-branch-name) win.
        - **Workspace selector**: the first item; the workspace name with a dropdown of the workspaces ([Workspace Navigation](#workspace-navigation), TDP-REQ2). The hamburger menu's Dashboard entry leads to the dashboard.
        - **Pie and priority**: the progress-and-activity ring (WHOME-REQ8), which opens the **Task Progress Viewer** anchored below it (TDP-REQ19), then the priority chevrons, laid side by side (TDP-REQ5).
        - **Task description**: Human-readable task title, plain text with the full title in a tooltip (maximum width at least 40 rem, truncates first with ellipsis). There is no copy button beside it; the branch name and its copy button head the Task Progress Viewer (TDP-REQ19).
        - **Fork name**: not in the row, which has no slot for it (Header model, 2026-11-18). As specified before: the currently viewed execution fork. Default name matches the selected agent name (e.g., "Claude Opus 4.6"). When the user explicitly forks the timeline, Agent Harbor assigns a descriptive fork name. No dropdown chevron — the fork name is plain text.
        - **No progress bar** and no "N/M" count (TDP-REQ18). The **Task Progress Viewer** the pie opens is an anchored popup, never full screen, whose top row holds the branch name with its copy button and the **[Milestones | Sessions]** switch.
      - **Compaction Inspection**: When viewing a compaction continuation session:
        - The activity timeline shows a **compaction boundary card** at the top: "Context compacted — continued from [session]" with a clickable link to the prior segment
        - An expandable section shows the **starting prompt after compaction** — the summary/context that was injected to bootstrap the continuation session
        - The breadcrumb shows the segment number: "Implementation (2/3)" indicating part 2 of 3 compaction segments
      - **Session Navigator** (☐ amended 2026-11-18: the title no longer opens a dropdown; the sessions are the progress popup's Sessions view, TDP-REQ18, a default the operator may revise): the **Sessions** view of the Task Progress Viewer, which the pie opens, is a grouped navigator showing all sessions for the current task:
        - **Grouped by role**: Manager, Implementation, Reviews, Coordination, Research
        - **Status indicators**: Colored dots (`--status-success` completed, pulsing `--status-active` running, `--status-error` failed, `--status-queued` queued)
        - **Compaction display**: Continuations shown as a chain within the session entry. Each compaction segment is individually clickable. A compaction icon (⟳ or chain-link) visually distinguishes compaction transitions from true forks. Clicking a segment navigates to that session and shows the compaction boundary card with starting prompt. Segment count displayed, e.g., "Implementation (part 2 of 3)".
        - **Merge indicators**: Sessions with multiple parents show a merge icon; hover reveals parent names
        - **Indentation**: Child sessions indented under parents within the same role group
        - **Current session**: Highlighted with brand accent
      - **Auto-generated Names**: Session names generated by summarizing the branching prompt or defaulting to the role name

      ##### User Interactions

      | Action                                                                  | Behavior                                                                        |
      | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------- |
      | Click the workspace selector in the breadcrumb bar                      | Open the dropdown of the workspaces                                             |
      | Click the pie in the breadcrumb bar                                     | Open/close the Task Progress Viewer, anchored below the pie                     |
      | Click Sessions in the Task Progress Viewer                              | Show the Session Navigator                                                      |
      | Click a session entry in the Session Navigator                          | Navigate to that session's activity timeline; the popup closes                  |
      | Click a compaction segment pill in the Session Navigator                | Navigate to that specific compaction segment; show its compaction boundary card |
      | Hover over a merge node icon in the Session Navigator                   | Tooltip shows "Merges: [parent session names]"                                  |
      | Click outside the Task Progress Viewer                                  | Close it and return focus to the pie                                            |
      | Press Escape while the Task Progress Viewer is open                     | Close it and return focus to the pie                                            |
      | Click the "continued from [session]" link in a compaction boundary card | Navigate to the prior compaction segment                                        |
      | Click the expand toggle on a compaction boundary card                   | Expand/collapse the starting prompt after compaction                            |
      | Hover over a status dot in the Session Navigator                        | Tooltip shows status text (e.g., "Running", "Completed")                        |
      | Click a role group header in the Session Navigator                      | Collapse/expand that role group (optional, for large session counts)            |
      | Click a leaf agent avatar in the live-agents row                        | Retarget the bottom Instructions Card and activity panel to that session        |
      | Click the chevron next to the Manager avatar                            | Open/close the Manager-message popup                                            |
      | Press Ctrl+M / ⌘M anywhere on the task details page                     | Open the Manager-message popup and focus its textarea (no-op while typing)      |
      | Click outside the Manager popup                                         | Close the Manager popup                                                         |
      | Press Escape while the Manager popup is open                            | Close the Manager popup                                                         |

      <a id="active-agents-row--manager-popup"></a>

      ##### Active Agents Row & Manager Popup

      Long-horizon tasks usually have several Sessions alive at once (a [Manager Agent](Manager-Agent.md), an Implementation Agent, one or more parallel Reviewers, possibly a Supervisor or Research session). The breadcrumb bar surfaces these as a compact **live-agents pill** after the title, the pie and the priority chevrons, before the separator that precedes the Share and Open in IDE icons:
      - **Live count**: an `{N} live` label at the leading edge of the pill (e.g., `4 live`).
      - ☐ Amended (operator, 2026-11-18): the active-agent icons sit right of the title, before the separator, smaller and simpler than below (TDP-REQ18).
      - **Leaf avatars**: one icon per non-Manager active session, no larger than the header's other icons (default 16 px). Each is a plain glyph in the same role color palette as the [Session Graph](#session-data-model-for-navigation) (cyan implementation, green reviewer, orange coordinator, yellow supervisor, pink research, blue planning): a 2–3 character glyph (`</>`, `RV`, `CO`, `SV`, `RS`, `PL`), without a ring or a pulsing status dot. Clicking a leaf avatar re-points the bottom Instructions Card and the activity timeline at that session — the same effect users get from the Session Navigator, but one click away.
      - **Manager chip + chevron**: the Manager session is rendered last and wrapped in a purple bordered group containing the avatar (purple `MG` glyph) plus a small chevron-down. The chevron toggles a popup dedicated to sending follow-up instructions to the Manager.
      - ☐ **The Manager paired with an asker** (approved 2026-11-27 by ZK (ah-manager-questions q2); not built): when the shown item is a Manager's reframed question, the Manager's event fork's glyph is drawn directly before the session it asks for, the two on one shared tinted fill with no border of their own, and either glyph, a toggle button, switches the transcript ([WebUI-Task-Details-Page.md → TDP-REQ26](WebUI-Task-Details-Page.md#tdp-req26-next-shows-the-questions-form-first-and-the-top-bar-pairs-the-manager-with-the-agent-it-asks-for)).

      The popup is anchored to the chevron and:
      - Has a purple-tinted strap with the Manager avatar, the label `Manager — {session label}`, and a right-aligned hint `⇧ Appends to .ah/instructions.md`. A close button (×) dismisses it.
      - Contains an Instructions Card with the full feature set (model selector, context-window indicator, advanced options, attachments, autocomplete) — the same component used for leaf-session follow-ups, just re-pointed at the Manager.
      - Submits a message by appending it to the task's `instructions` Context File (`POST /api/v1/tasks/{taskId}/context-files/instructions/append`). The next Manager heartbeat reads the inbox and routes accordingly. See [Long-Horizon Task Execution §Context Files API](Long-Horizon-Task-Execution.md#context-files-api).
      - Stays open on submission error so the user can fix the message and retry. Closes on successful append, click-outside, the strap close button, or Escape.

      The **task title** in the breadcrumb is the only `flex-1 min-w-0` element in the top bar: when the page is narrow (deep DAGs, many live agents, or a small viewport) the title is the first thing to truncate so the live-agents pill, Manager chevron, search box, and other top-bar controls remain visible at their natural width.

      Backing data: the live-agents projection is derived from `GET /api/v1/tasks/{id}/sessions` by keeping the Manager (always shown when present) plus any leaf session whose status is actionable (`running`, `paused`, `queued`). The same endpoint feeds the Session Navigator.

      ##### Session Graph as History Navigator

      The Session Graph is not just a status display — it is the primary tool for examining development history and forking from any point. The currently viewed session determines what the activity timeline and file diff panel show.
      - **Current session highlight**: The session whose activity and file state are currently displayed has a strong visual highlight — left cyan accent border, cyan-tinted background, and a "viewing" label. This makes it immediately obvious which point in the execution history the user is examining.
      - **Click to navigate**: Clicking any session in the graph switches the activity timeline and diff panel to show that session's agent activity and corresponding file state (filesystem snapshot at that point in time).
      - **Fork from any point**: After navigating to a historical session, the user can fork — creating a new session branch from that point with a new prompt. This enables trying alternative approaches without losing the original execution history.
      - **Parallel implementations side by side**: When multiple agents run the full execution loop independently (e.g., arena mode), their histories are displayed in side-by-side columns sharing the Manager root. The user can click sessions in either column to compare their approaches, file states, and review outcomes.

      <a id="session-data-model-for-navigation"></a>

      ##### Session Data Model (for Navigation)

      Each session exposed via `GET /api/v1/tasks/{id}/sessions` includes:

      | Field                | Type     | Description                                                                        |
      | -------------------- | -------- | ---------------------------------------------------------------------------------- |
      | `id`                 | string   | Session UUID                                                                       |
      | `name`               | string   | Display name (auto-generated from prompt or role)                                  |
      | `parent_session_ids` | string[] | All parent sessions (empty for roots, multiple for merge nodes)                    |
      | `continues_from`     | string?  | If compaction continuation, the session it continues                               |
      | `compaction_prompt`  | string?  | The starting prompt injected after compaction (for inspection)                     |
      | `role`               | string?  | Session role: manager, implementation, coordinator, reviewer, supervisor, research |
      | `status`             | string   | Session status: queued, running, completed, failed, cancelled                      |
      | `iteration`          | number?  | Loop iteration number                                                              |
      | `created_at`         | string   | ISO timestamp                                                                      |

  - **Left Column** (collapsible, ~280px): Unified Session & Task list sidebar
    - **Top row: fleet pulse strip and + New** (operator, 2026-11-24, [FBAL-REQ11](Fleet-Balance/Fleet-Balance.md#fbal-req11-the-fleet-summary-is-specified-once-and-governs-the-tray-popup-and-the-webui)): at the top of the sidebar, the **fleet pulse strip** shows the working sessions and the sessions waiting for input as two lines with the operator response latency, the token burn rate against a target line, and "N/M executors" over the fleet CPU profile (one bar per executor, sorted, offline machines as empty slots); clicking it opens the fleet dialog (vital signs, balance, remedies, per-factor drill-downs). At its right, **+ New** (the New Conversation button, renamed from "New Task" on 2026-11-18) opens a fresh center column with InstructionsCard for a new conversation (WHOME-REQ2). Contract: [Fleet-Balance/Fleet-Summary.md](Fleet-Balance/Fleet-Summary.md)
    - **History Search Box**: One search box in the sidebar header that takes free text and `key:value` filters (`kind:`, `provider:`, `account:`, `profile:`, `origin:`, `model:`, `after:`, `before:`, `has:`), the shortcuts of the shared filter language (the sigils, `-` negation, `?` opening the menu of keys; [WHOME-REQ9](#whome-req9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)), a placeholder ending "Type ? for help", with key and value completion, token chips for recognized filters, and an **Advanced search** panel that edits the same query. It queries the unified encrypted session & chat history index (`GET /api/v1/chat-history/sessions` with structured parameters) and mirrors the query in the URL (`?q=`). There is no kind toggle: with no query the list shows both coding sessions and chats (interactive human chats and backfilled web conversations from ChatGPT, Claude, Gemini, and Grok). Contract: [`Encrypted-Chat-History-Database.md`](Encrypted-Chat-History-Database.md), section "Filter language and advanced search in the history sidebar", and its §7.2
    - **Unified Session List**: Compact entries showing status dot or chat provider badge (`ChatGPT`, `Claude`, `Gemini`, `Grok`), account/profile badge (`account_email` or `profile_name` when multiple accounts exist), truncated title/prompt, and optional progress bar or turn count
    - **Selected State**: Active coding task or chat session highlighted with brand accent
    - ☐ **Active tree** (proposed 2026-10-23; amended 2026-11-18): the left sidebar is the tree of live work — managers, the fleet agents they started, their sub-sessions, and the sub-agents third-party agents started for themselves (shown as observed leaves; [CLI/session.md → Observed sub-agents](CLI/session.md#observed-sub-agents)). Each node shows its pie (state and progress), its title and, with more than one active session under it, their count, and no badge ([WHOME-REQ8](#whome-req8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count)); clicking opens its task-details page. The tree is ordered as [WHOME-REQ2](#whome-req2-the-left-sidebar-is-a-tree-conversations-then-active-branches) and is no longer a toggle over the list above, which survives as the tree's **History** group.
  - **Center Column** (always visible): Agent activity timeline with chat interface (for coding sessions) or **Conversation History Viewer** (when a chat session is selected)
    - **The GUI view's feed** is the activity feed of [activity-feed-gui.md](Design-System/WebUI/activity-feed-gui.md) (2026-11-24: the former chat-style prototype, the one feed in the product): its rows, the GUI styles (Executive, Compact, Detailed, Full; the `[[E] GUI]` control in the view switch), group titles, times, avatars and the cards it keeps (questions, plans, sub-agents, delegations).
    - **Conversation History Viewer (Chat Sessions)**: When the user selects a `session_kind = "chat"` session from the sidebar, the Task Details center panel renders the full decrypted **Conversation History** (`GET /api/v1/chat-history/sessions/{id}`), displaying the conversation title, provider pill (`ChatGPT`, `Claude`, `Gemini`, `Grok`), authenticated account email / browser profile name, model badge, turn count, timestamps, and all user/assistant turns in a clean chronological transcript view. The turns are drawn by the agent activity feed of a coding session, not by a viewer of their own (amended 2026-11-26, the operator: one agent activity interface): the user's turns are the feed's own bubbles, the assistant's its agent prose with the turn's model mark and citation chips, a system turn its system divider (`chatHistoryTurns` → `ConversationFeed` → `ActivityFeed`; [activity-feed.md → FEED-41](Design-System/WebUI/activity-feed.md)). An empty chat shows the feed's empty state.
    - **View switch (GUI ⇄ TUI ⇄ LLM, Coding Sessions)** (☐ amended 2026-11-18/19: a three-way switch labelled GUI, TUI and LLM at the bottom of the Instructions Card, [TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons); GUI was "Activity", TUI was "Terminal"): For coding sessions, the center panel has three switchable views — **TUI**, the live terminal panel showing the session's native TUI; **GUI**, the structured activity timeline; and **LLM**, the session's LLM traffic ([LLM Request Viewer](#llm-request-viewer)). The switch at the left of the Instructions Card's bottom row flips between them; in TUI and LLM the card collapses to that row. The GUI and TUI views mirror the terminal SessionViewer's runtime native-TUI ⇄ Agent-Activity switch (see [`ah-agent-record.md`](ah-agent-record.md) §6.0.2), giving the WebUI and TUI the same two-view model of one session.
      - **Default** (amended 2026-11-04, terminal bridge): the **TUI** view is the default for a session that has one — every coding session whose agent runs under a PTY, live or ended with a recording. The GUI view is the default for a session that has no terminal: an ACP launch (`agent.acpStdioLaunchCommand` set), and an ended session whose recording holds no terminal output (the panel switches to GUI when the playback ends without a byte). The operator's direction: the WebUI is usable today through the proven native-TUI capture path, before the Activity feed is mature.
      - **The knob is remembered.** A click on the switch is the viewer's choice and is kept per browser (`localStorage` key `ah.taskDetails.centerView`, value `terminal` or `activity`); it then wins over the default on every session page, except that a session with no terminal still shows GUI. Storage that is unavailable (private window, blocked) only loses the memory, never the page.
    - **Live Terminal panel (xterm.js)**: A browser terminal (xterm.js) attached to the session's raw PTY stream.
      - **Output**: Renders the raw terminal bytes — backlog then live — from the session's PTY stream, reusing the mechanisms that already exist. The read-only stream is the existing `GET /api/v1/sessions/{id}/pty` (SSE emitting base64 `PtyData` / `PtyResize` frames); the terminal decodes and writes them to xterm.js. For finished/recorded sessions there is nothing new to build: the **AHR file already precisely recreates the native TUI** (its `RecData`/`RecResize` records replayed through the vt100 model), so the panel replays the recording read-only via the same path as `ah agent replay`.
      - **Terminal size & column layout**: Unlike the fluid Activity timeline, the agent's terminal is a **fixed grid** (cols×rows) set by the session PTY — from the recorded `meta`/`RecResize` for replay, or the live `PtyResize` frames. So switching to Terminal view **resizes the center (activity) column to accommodate the terminal** at a legible font: the center column widens (collapsing the right files/diff sidebar as needed); if the terminal grid is still wider than the available space, the panel scrolls horizontally at its fixed font, and when the column is larger than the grid it draws the grid top left and leaves the rest empty (operator decision 2026-11-05: fonts are never scaled; [WebUI-Terminal-Size.md](WebUI-Terminal-Size.md) TSIZE-REQ1). Agent Harbor **adapts the layout to the terminal rather than force-resizing the agent's PTY** — the PTY size is shared across all attached viewers and set by the agent/harness, and cannot be resized at all for a recording. This mirrors the terminal SessionViewer's **Terminal viewport preservation** (see [`ah-agent-record.md`](ah-agent-record.md) §6). On switching back to Activity, the column restores its previous width.
      - **Interaction**: For live sessions the panel is interactive like attaching to a tmux pane — keystrokes are sent back to the running agent's TTY. Because SSE is output-only, interaction uses a **bidirectional WebSocket** `WS /api/v1/sessions/{id}/terminal` (contract in [REST-Service/API.md](REST-Service/API.md)) that carries `PtyData`/`PtyResize` out and keystrokes in, bridging the server's session PTY fan-out (`TaskSocketHub`) outbound and the input-injection path (`InjectInput`) inbound — the same session-socket follower mechanism the terminal SessionViewer and `ah show-sandbox-execution` use (see [`Command-Execution-Tracing.md`](Command-Execution-Tracing.md), [`ACP.md`](ACP.md) §Command Execution & Terminals). Size is negotiated as tmux does: each viewer reports the grid its panel holds at its fixed font and whether it is active, and the PTY takes the smallest grid of the active viewers ([WebUI-Terminal-Size.md](WebUI-Terminal-Size.md), operator decision 2026-11-05, superseding the earlier "never automatic" rule).
      - **Multiple viewers**: Multiple browser terminals (and native followers) may attach to the same session simultaneously; each receives backlog + live output and any of them can type — consistent with the multi-follower model.
      - **Security**: Interactive input to a live agent's TTY is privileged; the WebSocket is gated by session ownership/authorization, and read-only viewers (no input capability) are supported for shared/observer access.
      - **Terminal bridge decisions** (2026-11-04, decided by the implementing agent under the operator's delegation: "My input is likely not needed for the details"). The panel is the browser counterpart of `ah session attach` ([CLI/session.md](CLI/session.md#ah-session-attach)) and consumes the same endpoint:
        - **Component**: xterm.js (`@xterm/xterm`, already the panel's terminal), DOM renderer, loaded client-side only. No second terminal implementation.
        - **Transport**: `WS /api/v1/sessions/{id}/terminal` with the JSON framing ([REST-Service/API.md § Attach Session Terminal](REST-Service/API.md)), for a local, a direct, an executor-placed or a connected-server session alike. Same origin as the page, so it authenticates with the page's own session cookie; no token is ever put in the URL. A session the daemon launched itself (a WebUI task) is recorded headless; that recording carries its terminal to the daemon over the same recorder control link an interactive recording uses, fed from its own follower session socket, so the daemon's hub has its terminal as it has any other session's.
        - **Snapshot on attach**: the first frames are the server's `hello`, the agent's grid (`resize`) and a **screen snapshot** — the visible screen, up to 500 lines of scrollback above it, the cursor position and visibility, the alternate screen, and the input modes (application cursor and keypad, bracketed paste, mouse reporting, focus reporting) — built from the serving side's terminal model, not a tail of raw bytes. A browser that attaches an hour into a session paints what a terminal attached from the start shows, and keys and pastes are encoded the way the agent asked for; live output follows with no gap and no duplicate, also while a reconnecting recorder resends output. The terminal model is the server's own for the sessions it relays from its terminal hub (local and direct sessions). A session placed on an enrolled executor is painted from its recorder's session socket, whose snapshot is Live-Upgrades LU-M3's, and until then from its byte backlog; so is a connected server's session in the local WebUI, which the daemon relays over that server's binary framing. Not restored by a snapshot: the main screen behind an active alternate screen, a scroll region, origin mode, the window title and the cursor style. The snapshot frame carries the PTY offset it stands at, so link spans (`anchor_byte`) keep mapping onto the grid after it.
        - **Input mode**: the browser asks for `mode=auto`: read-write when the viewer holds `executor.attach_terminal` for the session (its owner and operators), read-only otherwise. The `hello` frame names the granted mode and, when read-only, the reason, which the panel shows above the terminal. "Watch only" asks for `mode=observer` explicitly. Read-only stays enforced on the serving side.
        - **Keys, paste and focus**: every keystroke xterm.js produces is sent as one `input` frame, including control keys; a paste arrives as one `input` frame, wrapped in bracketed-paste markers exactly when the agent enabled that mode. The terminal takes keyboard focus when the Terminal view opens on a read-write attachment and on click; with focus reporting on, focus changes reach the agent as `CSI I` / `CSI O`. Browser shortcuts that are not terminal input (e.g. Ctrl+T, Cmd+C with a selection) keep their browser meaning.
        - **Resize** (operator decision 2026-11-05, R2, superseding "never automatic" and **Fit agent to window**): the PTY is sized to the smallest grid of the active viewers, tmux's rule; fonts are fixed, a viewer's grid is its panel's size divided by its cell size, a hidden or idle viewer stops counting and the PTY grows back, a flicker does not resize it, and the agent gets `SIGWINCH` only when the effective grid changes. Requirements TSIZE-REQ1 to TSIZE-REQ8: [WebUI-Terminal-Size.md](WebUI-Terminal-Size.md).
        - **Reconnection**: a dropped socket reconnects with capped exponential backoff (1 s doubling to 30 s), and every reconnect starts with a fresh snapshot, which replaces the screen (it begins with a terminal reset), so nothing is painted twice. A browser attached to a session the server relays from its own hub is repainted from a new snapshot when it falls behind the live stream or when the recorder's stream moves (a reconnect's resend, or skipped bytes), instead of drawing a gap or a duplicate; on the other paths a follower that falls behind still skips frames. An `exit` frame ends the attachment; the panel then shows the recording.
        - **Electron**: the Agent Harbor GUI loads the daemon's WebUI ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md)), so the same component, defaults and transport apply unchanged; nothing in the panel is browser-specific beyond `WebSocket` and `localStorage`.
        - **Tests**: the snapshot model round-trips (feeding its snapshot to a fresh terminal reproduces screen, cursor and modes); the hub keeps it across recorder reconnects (resent bytes skipped, a gap rebuilt from `recording.ahr`); the WebSocket serves `hello` + snapshot to a follower that attaches after the start of the stream has left the in-memory backlog, and `mode=auto` grants read-only to a role without `executor.attach_terminal`; unit tests for the panel (hello, focus, default view and its memory); and a headless-browser test against a real daemon and a real session that renders a screen painted before the backlog's horizon, types into it, and pastes with bracketed paste.
      - **Click-to-open in the terminal**: Identifiers (file paths, commits, milestone, issue and requirement ids, sessions, URLs) in the xterm.js buffer are linkified from the executor's source map, which arrives as ordinary session events on the existing `GET /api/v1/sessions/{id}/events` stream (`RecAgentEvent` link-span records) and is overlaid on the terminal grid by `anchor_byte` — the same correlation snapshot indicators use, no new PTY frame. Clicking opens in the files/diff sidebar via the same map-driven logic as activity-text links (see [`Clickable-Identifiers.md`](Clickable-Identifiers.md)).
      - **Smart links** (operator decision 2026-11-05, R24: _"Smart processing of the terminal output in the WebUI such that certain things like session identifiers and file paths are automatically turned into clickable links. File paths are loaded in the sidebar. Session names switch to other sessions."_): beyond the executor spans above, the panel recognizes session ids (UUIDs and short ids of 8 or more characters), session names the hub knows (`description`, `@<label>`, `<host>:<label>`), session handles (the tmux `host:window` slug the hub reports as `handle`, operator decision 2026-11-06, R32: they are "exactly the strings agents quote in their output"), file paths with `:line[:col]`, and `http(s)` URLs in its own buffer through an xterm.js link provider, never by rewriting the byte stream. A token links only once it resolves: sessions against the hub's session list, paths through the executor span, then `resolve-path`, then a file-metadata check. A file opens in the files sidebar at its line, a session switches the page by a client-side route change (warmed on hover, TDP-REQ1 and TDP-REQ14), a URL opens in a new tab. Links are underlined with a tooltip naming the action, reachable from the keyboard (Ctrl+Shift+L, **Links…**), followed by read-only viewers too, and correct across wrapped rows and the alternate screen. Requirements TLINK-REQ1 to TLINK-REQ9: [WebUI-Terminal-Links.md](WebUI-Terminal-Links.md).
      - **Predictive local echo (planned)**: Over a slow link, printable keystrokes are drawn dim at once and reconciled with the server's echo. Adaptive by measured round trip, on by default, toggleable per viewer, and off in read-only views. See [Live Terminal: Predictive Local Echo](#live-terminal-predictive-local-echo-planned) (LECHO-REQ1..7).
    - **Event Timeline**: Scrollable, time-travel-enabled activity stream
      - **Event Types**: Thinking events, tool usage, file edits, status updates
      - **Fidelity (requirements AFID-REQ1–7, `[status:proposed]`, operator request R19, 2026-11-05)**: the timeline preserves every fact the third-party agent's native TUI shows for each state (header, user prompt, thinking, status line, tool calls with full arguments, full tool output behind an expand, edits with their diff hunks, sub-agents as attributed cards with their nested events and a working drill-down, questions with option descriptions/previews/recommended flag, permission prompts, errors, compaction, plan mode, todos, cost/context, idle) in at least the native detail, in native order, with true attribution, no silent truncation, and truthful indicators. Plan, todo, error and status events produce cards. Tests assert a per-state checklist derived from the native screen, not the last accepted output. Full text: [Activity-View-Fidelity.md](Activity-View-Fidelity.md).
      - **Live Updates**: SSE-powered real-time streaming of agent activity
      - **Auto-scroll**: Automatically scrolls to show latest activity (can be paused for time-travel), only while the feed is scrolled to the bottom: a user scroll up stops it and reaching the bottom resumes it ([TDP-REQ25](WebUI-Task-Details-Page.md#tdp-req25-the-feed-follows-new-content-only-while-it-is-at-the-bottom), operator 2026-11-19)
      - **Event Details**: Expandable details for complex events (tool outputs, file changes)
      - **Hover Indicators**: Mouse hover between cards shows a horizontal line with "Branch here" label and branch icon
      - **Click-to-Branch**: Clicking the branch indicator moves the InstructionsCard inline into the timeline at that position (with fork mode styling — yellow accent border and "Fork Point" label). The bottom InstructionsCard is hidden. Entering a new prompt starts a sub-session from that moment.
      - **Edit-to-Branch**: Previously sent instructions/prompts feature an edit button turning them into the standard chat box, allowing the prompt to be edited and resent. This is another way to start a sub-session.
      - **Scroll Shadows**: Gradient overlays at top/bottom of the scrollable timeline area, fading in/out based on scroll position to indicate more content above/below
      - **Activity Card Types**: Cards use the cardless activity-feed layout: an avatar only where the author or the model changes, at the entry's top-right with the text wrapping around it, and no leading sender name ([activity-feed-gui.md](Design-System/WebUI/activity-feed-gui.md) FST-B-36, FST-B-40); an agent's avatar is the mark of its model's family, with the model's full name and size in a tooltip ([TDP-REQ23](WebUI-Task-Details-Page.md#tdp-req23-the-central-column-is-a-cardless-activity-feed-on-one-background)). No visible borders between entries and no alternating tints: the feed is on the shell's one background, and spacing gives the rhythm. Controls (copy, expand, timestamp) appear on hover.
        - **THOUGHT Card**: Agent thinking, markdown-rendered, neutral style
        - **RAN Card (Tool Execution)**: "RAN" label header, single unified command display with `$` prefix, truncated/expandable output
          - **Unified Command Display**: The command line itself conveys all status information — no separate pipeline badges or exit code lines
          - **Command Name Coloring**: Each command name in the command line is colored by its exit status: green (`--status-success`) for exit 0, red (`--status-error`) for non-zero, gray (`--text-muted`) for skipped/not executed, pulsing `--cmd-running` (the running colour, `--status-active-text`) for currently running
          - **Pipeline Byte Indicators**: For pipelines (`cmd1 | ~1.2 KB cmd2`), the pipe symbol is drawn normally and immediately followed by the byte count as a dim inlay hint (as IDEs inject inlay hints into code: smaller or dimmer, at most a subtle background, no border, no doubled pipes), in human-friendly units rounded to about two significant digits and marked `~` when rounded (`213 B`, `~1.2 KB`, `~14 KB`); the next command follows with normal spacing. Clicking it opens the output inspector on that pipe's bytes; the tooltip gives exact bytes, tokens and lines. One shared renderer draws it everywhere (Agent-Activity-TUI-PRD, activity-feed-gui.md FST-B-32/33).
          - **No Redundancy**: The command is displayed exactly once — the syntax-highlighted command line with status-colored command names replaces the separate pipeline visualization and exit code display
          - **Stderr Differentiation**: Show stderr output with distinct styling (e.g., red prefix or separate section)
          - **Output Display**: Truncated/expandable output with line numbers, inspect button showing total bytes and line count
        - **EDITED Card (File Modifications)**: List of modified files with file icon, path, and git-style `+A -D` stats per file. Subtle separators between entries. No total summary row. Click file to scroll to diff in right panel.
          - **File-path links (all activity text)**: Beyond the structured file lists in EDITED/READ/DELETED cards, file paths anywhere in activity text — thought content, tool output, and native-output blocks — arrive **already resolved to links**: because agents cite relative and partial paths and the browser has no workspace file list, the **executor** driving the session (co-located with the workspace) eagerly resolves paths (filename-index match at the viewed snapshot) and ships a **sidecar source map** with the content — relayed to the browser by the Agent Harbor server/daemon, which brokers but does not resolve (see [`Clickable-Identifiers.md`](Clickable-Identifiers.md)). The WebUI consumes the map to render links before display. Clicking a link opens it in the right files/diff sidebar: the diff for a modified file (the existing `handleFileClick` → session-diff path), or read-only content (`GET /api/v1/sessions/{id}/files/content/*path`) for an unmodified file. Links with multiple candidate targets open a small popover; text with no target is not a link.
        - **READ Card**: List of read files with file icon, path, and line ranges (e.g., "lines 50-100"). Same row layout and separator style as EDITED card for visual consistency.
        - **DELETED Card**: "DELETED" label header, deleted filenames with removal summary, red accent
        - **TASK COMPLETED Card**: "TASK COMPLETED" label, summary of accomplishments with markdown and code blocks, prominent success accent
        - **User Instructions Card (YOU WROTE)**: "YOU WROTE" or user name in collaborative mode, user's input message, primary accent color, optimistic state spinner while awaiting server confirmation
          - **Optimistic Display**: Card appears immediately when user submits, with spinner until server confirmation
          - **Confirmed State**: Spinner replaced with checkmark once server acknowledges the message
        - **PLAN Card (Todo List)**: "PLAN" label header, displays agent's current task plan
          - **Entry List**: Numbered or bulleted list of planned tasks
          - **Status Indicators**: Pending (○), In Progress (●), Completed (✓) for each entry
          - **Priority Display**: High priority items may have visual emphasis
          - **Update Mode**: When `is_update=true`, shows as incremental update rather than full replacement
        - **Anti-Halting Row (Native Expandable Feed Event)**: `anti_halting`, `command_handed_to_person`, and `command_returned` session events render inline within the activity feed using the same 24 px work-line density, token palette, and disclosure affordance as standard tool-use rows (never a separate demo or marketing panel).
          - **Collapsed row**: Status shield icon, concise category badge (e.g. `Interactive Prompt`, `Deadlock`, `Stall`, `Timeout Extended`, `Resumed`), command/summary, right-aligned metadata (diagnostic level, confidence, timestamp), and standard expand chevron.
          - **Expanded in-place**: Structured classification & confidence, diagnostic level (L0–L3), PID / `commandId`, recovery action taken, diagnostic evidence summary (blocked state, escalation ladder, stdout/stderr tail, process tree), and feedback delivered to the agent.
          - **Inline Interactive Subprocess Terminal**: When a backgrounded interactive subprocess PTY is attachable (`ptyAttachable=true`), expanding the row embeds the shared live `<TerminalPanel>` bridged to `WS /api/v1/sessions/{id}/subprocesses/{commandId}/terminal` alongside operator controls (**Send Ctrl+C**, **Hand back to agent**, **Kill**), letting the operator answer interactive prompts directly in Task Details and watch the agent seamlessly continue.
          - **Optional Sidebar Inspector**: Rows carrying substantial evidence, process trees, or an active interactive terminal offer an **Inspect in sidebar** / **Open terminal in sidebar** trigger that opens a dismissible right-sidebar inspector without leaving the timeline.
      - **Hero Card (Active State)**: The currently executing action, always docked below the scroll area
        - **Position**: Always docked above the Instructions Card, outside the scrollable timeline. Not rendered inline in the timeline.
        - **Style**: A running bullet, bottom gradient line; no left accent border (Design-System.md, "Borders", rule 7). No status bar or badge.
        - **Time display**: Elapsed duration (e.g., "00:45") shown on hover in the card's control area alongside copy button and timestamp. No always-visible timer.
        - **Stop button**: Shown on hover in the card's control area
      - **Card Control Box**: Each activity card has a control box in the header, visible on hover
        - **Copy button** (❐): Copy card content to clipboard
        - **Expand button** (▼): Toggle expanded/collapsed view
        - **Timestamp**: HH:MM format, dimmed
        - **Elapsed time** (hero card only): MM:SS format, shown alongside timestamp on hover
      - **Forking Behavior**: Users can branch the session by repositioning the Instructions Card (built as the inline fork composer, [TDP-REQ7](WebUI-Task-Details-Page.md#tdp-req7-the-session-timeline-is-a-discreet-activity-strip-on-the-top-bar): Fork here moves the card into the feed at the point; scrolled away, it sticks to the feed's top or bottom edge with a "Fork Instructions · from HH:MM ↑/↓" label)
        - **Fork tooltip**: "Click here to fork" appears on hover between cards
        - **Dimmed events**: Events after fork point are rendered dimmed
        - **Branch creation**: Submitting instructions from a fork point creates a new session branch
      - **Timeline Search Mode**: Incremental search within the activity timeline
        - **Trigger**: Ctrl+F or `/` shortcut
        - **UI**: A floating search bar at the top right of the centre column ([POP-33](Design-System/WebUI/modals-and-popups.md)), matching over all of the session's events ([FST-B-58](Design-System/WebUI/activity-feed-gui.md))
        - **Navigation**: Enter next, Shift+Enter previous
        - **Highlighting**: Matching cards/text highlighted
      - **Footer Shortcuts**: Context-sensitive shortcuts displayed at bottom, the status bar's right-aligned contextual hints ([TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox))
        - **Timeline focused**: "↑↓ Navigate • Enter Expand • Ctrl+↑↓ Move Fork • Ctrl+F Search • Ctrl+M Message manager"
        - **Input focused**: "Enter Send • Shift+Enter New Line • Esc Cancel"
        - **Search active**: "Enter Next • Shift+Enter Prev • Esc Cancel"
        - The Ctrl+M / ⌘M hint is shown only on task-details routes; it uses the same kbd styling as every other footer shortcut (no special color).
      - **Instructions Card (User Input)**: A persistent input area for providing instructions to the active agent
        - **Position**: Below the Hero Card, or movable for forking
        - **Components**: Text area for instructions, and the bottom row of [TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons): the view switch (GUI, TUI, LLM), the centered indicator group (`[ model | spend rate context-pie ]`, `[ N halts prevented ]`, `[ N changes recorded · S ]`; the model chip opens the model selection dialog, which switches the model or the agent software), and the composer buttons (attach, voice, launch options) before **Go**
        - **Forking behavior**: Dragging/positioning the card between events sets the fork point; events below fork point become "dimmed" (discarded timeline)
        - **CONTEXT indicator displayed within the instructions card**: Displays context window usage metrics
          - ☐ Amended (operator, 2026-11-19): the indicator is a small pie in the card's centered indicator group, its figure only in a tooltip; a click opens the context breakdown popup ([TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons))
          - **Visual Progress**: Circular progress indicator showing percentage used: the session's context occupancy as [LLM-Request-Capture.md § LRC-REQ3](LLM-Request-Capture.md#lrc-req3) defines it, the figure the session viewer's status bar shows
          - **Token Breakdown**: Shows input tokens, output tokens, and total used vs limit
          - **Warning States**: Yellow at 60-80% usage, red at 80%+ usage
          - **Hover Detail**: Tooltip with full breakdown and cost estimates: the context breakdown of [LRC-REQ4](LLM-Request-Capture.md#lrc-req4) and the session cost of [LRC-REQ2](LLM-Request-Capture.md#lrc-req2)
      - **Chat box** (bottom 20% of panel): Chat box for sending agent instructions/prompts
        - **Context Window Indicator** (upper right corner): Advanced token usage tracking
          - ☐ Superseded: the context pie in the card's indicator group (TDP-REQ24, above) replaced this indicator; its component was removed (2026-11-24)
          - **Visual Indicator**: Circular progress indicator with percentage display
          - **Color Coding**: Green (0-60%), Yellow (60-80%), Red (80-100%)
          - **Detailed Tooltip**: Hover shows breakdown (input/output tokens, remaining capacity, cost estimates)
            - **Model Performance**: The hover tooltip shows real-time metrics display
              - **Response Time**: Average response time for current model
              - **Tokens per second**: Running average of the observed TPS
              - **Success Rate**: Track successful vs failed responses
              - **Cost Tracking**: Real-time cost accumulation with budget warnings
          - **Model Comparison**: Side-by-side model performance metrics
          - **Real-time Updates**: Updates as messages are sent/received
        - **Context Management Panel** (upper left corner): Comprehensive context controls
          - **File Context Selector**: Advanced file picker with search, showing as a small popup window when triggered
            - **Fuzzy Search**: Type-ahead search across workspace files
            - **File Preview**: Hover preview of file content before adding to context
            - **Inclusion Modes**: Full file, markdown sections (heading and nested sub-headings), or line range selection
            - **Batch Operations**: Select entire directories
            - **Context Impact**: Shows token count for each file before adding
          - **Tool Configuration**: Granular tool enablement (popup window when activated)
            - **Tool Toggle Grid**: Visual grid of available tools with on/off switches
            - **Tool Categories**: Grouped by function (file ops, search, terminal, web)
            - **Tool Dependencies**: Visual indicators for tool dependencies
            - **Custom Tool Sets**: Save/load tool configurations for different tasks
          - **Attachment Manager**: Multi-modal content attachment
            - **File Attachments**: Drag-and-drop files with preview and size warnings
            - **Image Attachments**: Screenshot and image paste support with thumbnails
            - **Content Preview**: Expandable previews for attached files
            - **Attachment Limits**: Clear indicators for size/token limits
            - **Batch Attachments**: Select multiple files for bulk attachment
        - **Model Management** (lower left corner): Advanced AI model controls
          - **Model Selector**: Dropdown with model capabilities and status
            - **Model Cards**: Rich model information on hover (context window, capabilities, pricing)
            - **Model Status**: Real-time availability and performance indicators
            - **Model Switching**: Seamless switching between models mid-conversation
            - **Instance Management**: Control number of parallel model instances
        - **Message Composer** (lower right corner): Advanced message input with rich features
          - **Multi-line Editor**: Auto-expanding text area with syntax highlighting
            - **Code Blocks**: Syntax highlighting for code snippets
            - **Auto-complete**: the composer's one completion, in session mode ([Autocomplete System](#autocomplete-system), WAC-REQ1..WAC-REQ8): `@` the session workspace's files, `/` the agent's commands and the workflows
              - Escape hides the menu until another character is entered in the composer
              - The menu is the shared popup surface (rounded, the overlay surface of the theme), opening upward over the field
              - Caret movement re-evaluates completions using only the text from the trigger character to the caret on the same line. If no trigger is found, no match exists, or the only match equals the typed token, the menu stays hidden
          - **File Integration**: Seamless file referencing and inclusion
            - **File Path Completion**: Type `@` to trigger file path autocomplete
            - **File Preview Popup**: Hover over file references to see content
            - **Quick File Insert**: Click file references to insert full content
          - **Rich Attachments**: Support for multiple attachment types
            - **Drag & Drop Zone**: Visual drop zone for files and images
            - **Paste Support**: Paste images and formatted content directly
            - **Screenshot Tool**: Built-in screenshot capture for visual context
          - **Send Controls**: Advanced message submission options
            - **Send Button**: Primary send action with loading states
            - **Keyboard Shortcuts**: Enter (send), Shift+Enter (new line), Ctrl+Enter / ⌘+Enter (send; on the new-conversation page, send and stay, WHOME-REQ10)
            - **Draft Mode**: Anything typed in the chat box is auto-saved for later completion
        - **Real-time Features**: Streaming and interactive response handling
          - **Streaming Responses**: Real-time token-by-token response display
          - **Interactive Responses**: Click on code blocks, file references, tool calls
          - **Response Interruption**: Cancel long-running responses
          - **Response Branching**: Create alternative responses from any point
        - **Search & Navigation**: Advanced chat exploration tools
          - **Message Search**: Full-text search across chat history
            - ☐ Superseded: the feed's timeline search and the top bar's search completion (TDP-REQ20); the standalone conversation search was removed (2026-11-24)
          - **Thread Navigation**: Jump between conversation threads
          - **Export Options**: Export conversations as markdown/PDF
            - ☐ Superseded: the Share popup's Download section (Markdown, HTML, PDF); the separate export dialog was removed (2026-11-24)
        - **Accessibility & UX**: Comprehensive accessibility and user experience
          - **Keyboard Navigation**: Full keyboard control of chat interface
          - **Screen Reader Support**: Proper ARIA labels and announcements
          - **High Contrast Mode**: Support for accessibility color schemes
          - **Mobile Responsiveness**: Touch-friendly interface for mobile devices
  - **Right Column** (collapsible, flexible width): ☐ the **review sidebar**
    ([Review sidebar](#review-sidebar)), whose last tab, **Code**, is the
    interactive diff code viewer described here
    - **Diff Header**: Clickable "N files changed" summary with file list popup
      - **File List Popup**: Shows changed files with status dots, click to scroll to that file's diff
      - **Pin Toggle**: Pin the file list to keep it visible while scrolling
    - **Unified Diff View**: All modified files displayed sequentially in single scrollable view
    - **File Headers**: Each file section starts with a compact header showing:
      - **File Path**: Full repository path to the file
      - **Change Summary**: Lines added/removed, file size changes
      - **Expand Button**: "Load Full File" button to show entire file content
      - **Collapse Button**: Can undo expansions done through the expand button and reduce the file view to just the header
      - **Navigation Links**: Previous/Next file navigation buttons
    - **Diff Display**:
      - **Compact Mode** (default): Shows only changed sections with context lines
      - **Context Lines**: 3 lines before/after each change by default
      - **Line Numbers**: GitHub-style line numbers with additions/deletions
      - **Syntax Highlighting**: Code syntax highlighting for all file types
      - **Word Diff**: Highlighted intra-line changes (additions/deletions within lines)
    - **Interactive Controls**:
      - **Expand Sections**: Click "+ N more lines" to load additional context
      - **Collapse Sections**: Click "- N lines" to return to compact view
      - **File Navigation**: Click on any file in the left panel to scroll to that file's diff
      - **Scroll Synchronization**: Left panel file selection highlights corresponding diff section
      - **Download Options**: Download individual file diffs or complete patch
    - **Performance Features**:
      - **Virtual Scrolling**: Only renders visible portions of large diffs
      - **Lazy Loading**: Diff sections load as they come into view
      - **Memory Management**: Large file diffs are loaded on-demand

- **Actions**: Pause/Resume, Archive (Delete available through a dropdown menu triggered from the Archive button), Open in IDE (an icon button of the header row, after the separator, beside Share; TDP-REQ18)

<a id="review-sidebar"></a>

##### Review Sidebar

The right column of the task-details page is the review sidebar, which the
operator calls the changes sidebar. Its categories (Requirements, Specs,
Implementation Details, Tests, Code, as renamed on 2026-11-18/19), their order,
the scope per page, the requirement approval, inline editing, comment and undo actions,
its filter box and default width (there is no "Needs you" strip: feedback
requests are in the central column, TDP-REQ22), and the
`GET /api/v1/tasks/{id}/review-record` route are owned by
[Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md)
(`RS-REQ1`..`RS-REQ17`; since 2026-11-18,
[The Changes Sidebar](Task-Details-Review-Sidebar.md#the-changes-sidebar)), from
`FM-REQ10`, `FM-REQ11` and `FM-REQ29`. This page only places it: a
collapsible right column, opened by the right sidebar toggle of the header
([WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md)), and resized without
hiding the terminal (TDP-REQ10). The tabs are views of the milestones files and
the diff; nothing in them is written for the view
([Milestones-Files.md → What the gates enforce](Milestones-Files.md#what-the-gates-enforce)).

_Replaced (2026-11-18): this section held a copy of the tab table, the post-hoc
undo and pre-approval rules and the scope rules, which had drifted from the
owning spec; they live only there now._

<a id="no-llm-generated-screens"></a>

##### No LLM-Generated Screens

☐ A hard rule for every surface (WebUI, Electron, TUI, CLI): **no LLM tokens are spent
to render a screen.** What a view shows is parsed from records — milestones files,
session events, reports, diffs — or computed deterministically from them. Tokens may
be spent only to produce a **durable artifact** that agents maintain as part of their
work and that outlives the view: a plan's `:executive_summary:`, a Spec Changes
entry, a session's stored summary, a draft answer. A view that would need a model to
be useful is a sign the record is missing something, and the fix is the record.

#### Task/Session Model & Feedback UI

Supporting long-horizon task execution with multi-session management and human feedback integration.

##### Task/Session Hierarchy

A **Task** is the user's unit of work that may spawn multiple **Sessions**:

```
Task: "Implement user authentication with JWT"
├── Session 1: Planning (completed)
├── Session 2: Implementation (completed)
├── Session 3: Review + Fixes (in progress)
└── [Pending feedback: 1]
```

##### Task Details Header

The task header is the single row of the
[Header model](WebUI-Task-Details-Page.md#header-model-shared-by-tdp-req2-5-6-8-9);
the session-health chips are in the Instructions Card's bottom row
([TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)):

```
┌────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│ [◧] [☰] workspace ▾  ◔ ›››  Implement user authentication with JWT…  </> RV  |  [share] [ide]  [search…]  [◨]          │
├────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ … feed …                                                                                                               │
├────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┤
│ [GUI|TUI|LLM]  [Opus 4.7 | $1.20 $0.30/h ◔] [3 halts prevented] [5 changes recorded · 412 MB]  [+] [mic] [⚙] Go    │
└────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

☐ Amended (operator, 2026-11-18/19): the halts-prevented count and the
recorded-changes chip are in the Instructions Card's centered indicator group
(TDP-REQ24), the recorded-changes chip only while snapshots are enabled
(SVSB-REQ1); neither is in the header or the status bar. The task's sessions,
which this section's earlier drawing listed in the header, are the Sessions
view of the progress popup the pie opens (TDP-REQ19).

The indicator group carries two session-health chips:

- **N halts prevented** — the running count of prevented halts for the session: every
  time Agent Harbor kept the session progressing via anti-halting, the LLM proxy's silent
  recovery, a loop-driver restart, or a Manager reply. Definition and counting in
  [Prevented-Halts-Metric.md](Prevented-Halts-Metric.md); this chip replaces the former raw snapshot
  count. Clicking it opens the [Session Analytics](Session-Analytics.md) session view.
- **N changes recorded · S** — the session's recorded-change count (filesystem
  snapshots, one per top-level tool execution) and the disk space they consume (see
  [Session-Analytics.md](Session-Analytics.md) §Snapshots & disk footprint). Clicking it
  opens the recorded-changes management surface (the [AgentHarborFS Snapshot Browser](#agentharborfs-snapshot-browser),
  which supports deleting recorded changes to reclaim disk space).

<a id="webui-status-row-parity"></a>

##### WebUI parity with the status row

Approved by the operator on 2026-11-12. ☐ Planned (milestone M12 of
[the status-row plan](../milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org),
in parts M12a to M12d).

The WebUI offers the features of the TUI session viewer's status row
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md), SVSB) with
similar interaction. ☐ Amended (operator, 2026-11-18/19): the cost, spending
rate and context are now the Instructions Card's centered indicator group, the
context drawn as a small pie, and the choice of agents is in the model
selection dialog the group's model chip opens
([TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons));
the info row they were in until 2026-11-18 is gone.
They are chips of that group, in the order model · spend (cost, then spending
rate) · context · halts prevented · changes recorded, the order of the TUI's
status row; the runway has no chip of its own and is reached from the spend
popup (default; operator may revise;
[Header model](WebUI-Task-Details-Page.md#header-model-shared-by-tdp-req2-5-6-8-9)).
A chip opens a popup anchored to it, which closes on `Esc` or a click outside
and is operable from the keyboard; the chips never wrap or overlap: as the card
narrows, changes recorded and then halts prevented are dropped, then the whole
group (TDP-REQ24). The group is laid out by container queries on the card (the
card's width is the container's, not the window's); the thresholds, measured
from `InstructionsCard.tsx` and `StatusRowChips.tsx`, are:

- **Below 540 px** the whole centre group is not drawn.
- **From 540 px** the group is drawn; the spend chip's spending rate is drawn
  only from 600 px.
- **From 740 px** the halts chip is drawn, and **from 960 px** the changes chip.

Within the drawn group the chips sit in one row that does not wrap, and no two
drawn chips overlap where the card is at least 540 px wide. A requirement here
**references** the SVSB and
[LLM-Request-Capture.md](LLM-Request-Capture.md) (LRC) requirements for what is
shown and defines no figure: labels, the `~` mark, thresholds and colors,
"shown when" conditions and every popup's content are the status row's, and a
key or hit zone those name has a click, `Enter` or `Space` on the chip as its
WebUI counterpart. The figures for a session equal the TUI's for the same
usage records ([LRC-REQ1](LLM-Request-Capture.md#lrc-req1)); the WebUI does
not carry its own price table or ledger rules: the server computes them
([Where the figures come from](#webui-parity-data)).

<a id="wpar-req1"></a>

###### WPAR-REQ1: Cost and spending-rate chips, with the cost popup

The indicator group shows the session's cost and spending rate, separately
([SVSB-REQ6, SVSB-REQ10](Session-Viewer-Status-Bar.md#svsb-req6);
[LRC-REQ2](LLM-Request-Capture.md#lrc-req2)). A click opens the
[cost popup](Session-Viewer-Status-Bar.md#cost-popup): the **Show real cost**
checkbox chooses which figure the chips show, the other figure (the alternative
value) is always shown in the popup, and the popup carries the rate, the
sparkline and the breakdowns. The checkbox choice persists across sessions as a
per-user WebUI preference. Each task card and session list row shows the cost
figure alone, as a compact cost chip (the figure the checkbox selects, in the
status row's cost format, `$12.34` or `~$12.34`; no rate chip, no popup, not
clickable): the card's own click behaviour is unchanged. _Why_: the operator
wants the same view of cost in the browser as in the terminal, and to see which
sessions are costly without opening them. _Observed_: toggling the checkbox
changes both chips and survives a reload, the popup shows both figures, and the
cards show the compact chip in the same figure and nothing else about money.
The chips apply [WUI-REQ1](#wui-req1): the real cost is the subscription-equivalent
figure, and the popup labels the API-equivalent one.
The cost popup also names the account in use, its current limits and when they
reset, in the two rows the status row's cost popup has
([SVSB-REQ17](Session-Viewer-Status-Bar.md#svsb-req17), operator
2026-12-02: the runway's purpose was mainly to show which account is in use),
and a click on its `Account` row opens the account popup (WPAR-REQ3).

<a id="wpar-req2"></a>

###### WPAR-REQ2: The context chip, with the context-breakdown popup

The indicator group shows the context as a small pie, its `N% ctx` figure in
the pie's tooltip
([SVSB-REQ3](Session-Viewer-Status-Bar.md#svsb-req3);
[LRC-REQ3](LLM-Request-Capture.md#lrc-req3)). A click opens the
[context breakdown](Session-Viewer-Status-Bar.md#context-breakdown)
([LRC-REQ4](LLM-Request-Capture.md#lrc-req4)): the usage rows at once, then
**the files still in the context with their line ranges first**, from
`GET /api/v1/sessions/{id}/context-breakdown`, with the loading, stale (`r` or a
Refresh button asks again), estimated (`~`) and error states that section
defines. _Observed_: for a Claude Code session that read `src/foo.rs` lines
1-200, the popup lists `src/foo.rs 1-200` first, below the usage rows.

<a id="wpar-req3"></a>

###### WPAR-REQ3: The runway, with the account popup and Switch Account

The spend popup shows the runway (it has no chip since 2026-11-18; Header
model, a default the operator may revise)
([SVSB-REQ7](Session-Viewer-Status-Bar.md#svsb-req7);
[AL-REQ13](Account-Limits-Dashboard.md#al-req13)). A click opens the
[account popup](Session-Viewer-Status-Bar.md#account-popup), whose **Switch
Account** button opens the [account picker](#webui-account-picker) with the
confirm step, and the confirmation states the target and the cost as that
section describes; confirming sends
`POST /api/v1/sessions/{id}/account-switch`
([REST API](REST-Service/API.md#switch-session-account)). A pinned session
shows the button disabled with its reason. _Observed_: choosing another account
and confirming moves the session's next request to it.

How the task details page delivers it (M12c), approved by the operator on
2026-11-20: the session's account is the `account` of the latest
`llm_usage` record (by `completedAtMs`) of the session's event stream, as the
TUI's is of its usage records, and the chip is shown once
`GET /api/v1/account-limits` lists that account and a window of it has a reset
ahead. The page reads the limits when the account becomes known, when the popup
opens, after a switch and every 30 seconds (the interval SVSB § Runway states
for the viewer; the operator approved this as the one exception to the
WebUI's no-polling rule, for the limits only, and the page's other chips do
not poll), keeps the last answer when
a read fails and says so in the popup, and counts the chip down against the
browser's clock between reads. Opening the popup also reads
`GET /api/v1/account-picker?agent=<the account's agent>&sessionId=<id>` for the
alternates, the picker's items and the `pinned` flag, and opening the picker
asks for the context breakdown whose cost the confirmation states. The
confirmation shows the picker's item, the two lines of the TUI's confirmation
and the actions Confirm and Back, with the focus on Confirm; a refusal is worded
as the TUI words it and shown under the button. Where the session's account
comes from is an open question
([the issue](../issues/2026-11-20-the-webui-learns-the-session-account-of-the-runway-chip-from-replayed-usage-records-because-no-route-serves-it.org)).

<a id="webui-account-picker"></a>

###### WPAR-REQ4: The account picker, in Switch Account and at task launch

The WebUI's account picker is the web counterpart of the TUI's
([Credentials-Management.md § Account picker](Credentials-Management.md#account-picker),
ACCP-REQ1): a dialog with the same items in the same order (one **Auto** entry
per strategy, `balanced` (the default) first, then `highest-limit` and
`round-robin`, then every account with its plan, headroom and
reset), read from
[`GET /api/v1/account-picker`](REST-Service/API.md#account-picker-items). It
behaves as the [picker dialog](TUI-PRD.md#picker-dialog) specifies, with the
browser's keys and mouse: the filter box is focused on opening and matches as
TPK-REQ2 says, the arrows, `Enter`, `Esc` and a click work as in TPK-REQ3,
limited accounts and accounts the session's policy does not permit are shown
disabled with the reason (TPK-REQ4; `aria-disabled`, with the reason readable
by a screen reader), and the confirm step is TPK-REQ5.

It is invoked from the account popup's **Switch Account** (WPAR-REQ3, with the
confirm step) and from the task entry card's
[Advanced Options modal](#advanced-options-modal) (**Account**, one row per
agent, no confirm step), where choosing an account pins the launch and choosing
an Auto entry picks a strategy, as ACCP-REQ2 specifies; the launch carries it
in `agents[].settings`
([REST API](REST-Service/API.md#create-task--session-the-account-of-a-launch)).

<a id="webui-parity-data"></a>

###### Where the figures come from, where the choice lives, which pages

Approved by the operator on 2026-11-14. It settles how WPAR-REQ1 and
WPAR-REQ2 are delivered and adds no behaviour to them beyond the compact cost
chip of item 3.

1. **The figures are computed by the server, in Rust, and pushed.** The ledger,
   the price table and the occupancy rules live in `ah-llm-cost`; the WebUI
   holds none of them and parses no usage record. The server folds the session's
   usage records ([LRC-REQ1](LLM-Request-Capture.md#lrc-req1)) into a
   `UsageLedger` and serves the TUI's figures for the same records as a
   [`SessionUsageSummary`](REST-Service/API.md#session-usage-summary): once at
   `GET /api/v1/sessions/{id}/usage-summary`, and as it changes over a
   dedicated Server-Sent Events stream,
   the `detail` level of [`GET /api/v1/sessions/{id}/watch`](REST-Service/API.md#session-watch-streams).
   The chips and the popup's usage rows are drawn from that stream; the page
   does not poll. The stream is separate from the session event stream: its
   frames are never persisted, never enter the session's AHR recording or any
   session record, and are never replayed as session events; the session event
   stream's `llm_usage` frames are not the chips' source. The server decides when a frame is
   sent (coalesced, and while a rate is falling), as the API section states.
2. **The Show real cost choice is a per-user server-side preference.** It is
   the `show_real_cost` field of the existing
   [user preferences](REST-Service/API.md#user-preferences)
   (`GET` and `PUT /api/v1/user/preferences`, the store the WebUI's other
   per-user settings use). The summary carries both figures, so toggling the
   checkbox changes the chips at once and writes the field; the field is read
   when the page loads. Unset, it is `true`, the TUI's default (SVSB-REQ6).
   The TUI's `tui.status-bar.cost` setting is the TUI's own and is not shared
   with it. In multi-tenant mode the store keeps one document per organization
   and authenticated user, so each user of an organization has a Show real cost
   choice of their own.
3. **Two places show cost.** The Instructions Card's indicator group shows the
   chips and the popup
   ([TDP-REQ24](WebUI-Task-Details-Page.md#tdp-req24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons);
   the task details page's info row until 2026-11-18). Each task card and session list row of the dashboard and its
   lists shows the compact cost chip alone, with the card's other badges: the
   figure the Show real cost choice selects from the session's `cost`
   (`realMicroUsd` when `show_real_cost` is `true`, else
   `apiEquivalentMicroUsd`), with the `~` mark when the real figure is shown and
   `realApproximate` is true. The API-equivalent figure is labelled wherever it
   is shown ([WUI-REQ1](#wui-req1)): `$0.61 API`, with the API-rate tooltip
   and "(API-rate equivalent)" in its accessible name, on the card's chip and
   the task page's cost and rate chips alike; and no chip when the item has no `cost` (no usage
   source, or the caller may not read the usage records). A task card shows the
   chip of the session whose status it shows. The card's other lines and an
   inbox item show no money: the chip is the card's one cost figure (operator,
   2026-11-14), in the subscription-equivalent dollars of
   [WUI-REQ1](#wui-req1).

   The card chip's data source and freshness: the figure is
   the `cost` field of each item of
   [`GET /api/v1/sessions`](REST-Service/API.md#list-sessions), built by the same
   Rust ledger as the summary, and the chip is as fresh as the session list the
   dashboard already refreshes (WDASH-REQ1, "Live activity") on HTTP/1.1. Over HTTP/2
   the figure between reloads comes from the `card` level of the card's per-session watch
   stream, [REST-Service/API.md § Session watch streams](REST-Service/API.md#session-watch-streams),
   which a card opens while it is on screen (approved 2026-11-17). The operator rejected a
   list-level stream of its own for this on 2026-11-17.

##### Session Tabs/Pills

Visual indicators for sessions under a task:

- **Completed** (✓): Green checkmark
- **Active** (▸): Blue animated indicator
- **Failed** (✗): Red X
- **Queued** (○): Gray outline

Clicking a session tab switches the activity timeline to that session's history.

##### Feedback Request UI

On the home, Manager conversation and task-details pages (☐ amended,
operator, 2026-11-18/19), the open feedback requests of the shown session are
**questions**: collapsed rows at the very top of the central column, each
labelled "Question" (or "Notice" for an `information` request) with who asks
and the title, at most three rows with paging and an "All N" list beyond that;
clicking a row opens its form as an overlay that does not move the content
below, agent-written HTML is rendered as [Agent-Feedback.md](Agent-Feedback.md)
specifies, every attachment and a `custom_form` open full screen, and no badge,
sidebar entry or status-bar indicator shows them
([TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).

On the dashboard, when an agent requests feedback, a notification badge appears
and a feedback panel slides in. The panel and queue below are the dashboard's.

**Feedback Types:**

| Type           | UI Element             | Response              |
| -------------- | ---------------------- | --------------------- |
| `question`     | Text input             | Free-form text        |
| `options`      | Radio/checkbox buttons | Selected option ID(s) |
| `confirmation` | Yes/No buttons         | Boolean               |
| `information`  | Acknowledge button     | Acknowledgment        |

**Feedback Panel Layout:**

```
┌──────────────────────────────────────────────────────────────────────┐
│ 🔔 Agent Feedback Request                                      [×]   │
├──────────────────────────────────────────────────────────────────────┤
│                                                                      │
│  Which authentication method should we use?                          │
│                                                                      │
│  ┌────────────────────────────────────────────────────────────────┐  │
│  │ [View Detailed Comparison →]                                   │  │
│  │                                                                │  │
│  │ The agent has prepared a detailed comparison of the options    │  │
│  │ with screenshots, architecture diagrams, and benchmark data.   │  │
│  └────────────────────────────────────────────────────────────────┘  │
│                                                                      │
│  ○ JWT Tokens                                                        │
│    Stateless, good for APIs and mobile apps                          │
│                                                                      │
│  ○ Session Cookies                                                   │
│    Traditional approach, simpler server-side                         │
│                                                                      │
│  ┌────────────────────────────────────────────────────────────────┐  │
│  │ Additional comments (optional)                                 │  │
│  │                                                                │  │
│  └────────────────────────────────────────────────────────────────┘  │
│                                                                      │
│  Expires in: 23h 45m                          [Cancel] [Submit]      │
│                                                                      │
└──────────────────────────────────────────────────────────────────────┘
```

**Rich Content View:**

Clicking "View Detailed Comparison" opens the agent's prepared HTML content in:

- **Embedded iframe**: Within the WebUI for simple content
- **New tab/window**: For complex content with live previews

Content is served from: `GET /api/v1/tasks/{id}/feedback/{fid}/`

**Feedback Queue:**

When multiple feedback requests are pending:

```
┌──────────────────────────────────────────────────────────────────────┐
│ 🔔 Pending Feedback (3)                                              │
├──────────────────────────────────────────────────────────────────────┤
│ 1. Authentication method choice              [Expires: 23h] [Open →] │
│ 2. Database schema approval                  [Expires: 47h] [Open →] │
│ 3. UI layout preference                      [Expires: 71h] [Open →] │
└──────────────────────────────────────────────────────────────────────┘
```

##### Feedback Indicators

**Task Feed Badge:**

- **Badge**: Orange bell icon with count
- **Tooltip**: "N feedback requests pending"

**Global Notification:**

- **Badge**: Bell icon with the count of waiting items: in the dashboard's top
  navigation, and at the left end of the status bar on the home, Manager
  conversation and task-details pages, followed by **Next in inbox**
  ([TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox))
- **Dropdown**: Quick access to all pending requests, and **Show all**, the
  inbox page with every item as a card
  ([WINBOX-REQ1](#winbox-req1-show-all-in-the-bells-list-opens-the-inbox-page-every-item-as-a-long-list-of-cards-statusproposed))

##### Feedback Submission Flow

1. User opens feedback request
2. Views rich content (if provided)
3. Selects option(s) or enters response
4. Optionally adds comment
5. Submits response
6. UI shows confirmation
7. Agent receives response via SSE/ACP

#### Workspace Navigation

The WebUI exposes workspace awareness through a lightweight switcher in the navbar,
allowing users to see and change the active workspace context.

**Workspace Switcher** (navbar dropdown):

- Positioned in the navbar between the logo/title area and the navigation links
- Displays the current workspace name as a clickable dropdown trigger
- Click opens a dropdown listing all registered workspaces:
  - Each entry shows workspace initials (two-letter avatar), name, and repository count
  - The default workspace is sorted first, remaining sorted alphabetically
  - A "Create Workspace" option appears at the bottom of the list
  - ☐ Each entry also shows two counters, the workspace's live issues and its
    outstanding requirements (operator, 2026-11-23: "In the workspace selector popup,
    there should be counters showing the number of issues per workspace and the
    number of outstanding/unimplemented AReqs. If I click these counters, I
    should be taken to a page where I can browse them."). Clicking one opens
    `/workspaces/:id/issues` or `/workspaces/:id/areqs`. What is counted, the
    page and the endpoints: [Workspace-Index.md](Workspace-Index.md)
    (WSIX-REQ1 to WSIX-REQ7)
- Selecting a workspace switches the active context (task feed, sessions, etc.)
- Single-workspace deployments show the workspace name without dropdown behavior

**Workspace Detail Panel**:

- Accessible from the Settings page or by clicking a workspace name in the switcher
- Shows workspace name, slug, creation date, default status
- Lists all repositories within the workspace with name, path, and default branch
- Provides workspace settings (rename, set as default)

**Workspace Creation Flow**:

1. User clicks "Create Workspace" from the switcher dropdown
2. Modal appears with workspace name input
3. Validation: name must be 2-50 characters, no leading/trailing whitespace
4. On submit, workspace is created and becomes the active workspace
5. User is redirected to configure repositories for the new workspace

#### Portal Navigation from the Home Screen

> Status: ⚠ implemented (Account-Limits-Dashboard AL47, 2026-11-02); the live
> check on the operator's app is pending. **Remit:** this is app-wide
> navigation, done in the account-limits campaign at the operator's request of
> 2026-11-02 ("the account-limits page AND the rest of the PORTAL pages are NOT
> discoverable from the app HOME screen"). The operator decided on 2026-11-04
> that it stays in the account-limits campaign; the rules below hold whoever
> owns them.

The new-conversation page (`/`, WHOME-REQ1) is the app's home screen, in the browser (a WebUI
served by `ah webui`, a daemon or a hub) and in the desktop app
([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) § Window Management). Its top bar
**must** reach every portal page (`/portal/*`) that the current deployment
offers, without a detour through another page.

**What is listed (the gating rule).** The home screen lists a portal page
exactly when the portal's own side navigation would show it, under the same
deployment mode and capability set:

- hosted-only pages (`hostedOnly`, Self-Hosted-Fleet M14) appear only when
  `capabilities.mode` is `hosted`;
- a page or section gated on a capability (`requires`, `requiresAny`)
  appears only when that capability is true;
- everything else appears in every mode.

So the home screen never shows a link the sidebar hides (a dead link, or an
upgrade stub reached by surprise), and never hides one the sidebar shows. This
section follows the gating decisions of the campaigns that own the pages; it
changes none of them.

| Page           | Path                      | Shown when                           |
| -------------- | ------------------------- | ------------------------------------ |
| Dashboard      | `/portal`                 | hosted                               |
| API Keys       | `/portal/api-keys`        | hosted                               |
| Credentials    | `/portal/credentials`     | always                               |
| Account limits | `/portal/account-limits`  | always                               |
| Usage          | `/portal/usage`           | hosted                               |
| Documentation  | `/portal/docs`            | always                               |
| Support        | `/portal/support`         | hosted                               |
| Billing        | `/portal/billing`         | `billing`                            |
| Team           | `/portal/team`            | `teams`                              |
| Teams          | `/portal/team-management` | `teams`                              |
| Settings       | `/portal/settings`        | `teams`                              |
| Org & People   | `/portal/org-config`      | `teams` and `orgAccess`              |
| Executors      | `/portal/executors`       | `byoExecutors` or `managedExecutors` |
| Subscription   | `/portal/subscription`    | `billing`                            |
| Marketplace    | `/portal/marketplace`     | `billing`                            |

The table is descriptive; the registry below is normative. In local mode
(the open-source daemon and the desktop app over it) the list is Credentials,
Account limits and Documentation.

**One source of truth.** The portal sidebar and the home screen are built
from one registry, the portal sections of
[`nav-registry.ts`](../webui/app/src/lib/nav-registry.ts): name, icon, path,
section and gates are declared once. The home screen's list is _derived_
from it (`getHomePortalNavSections`: the sidebar's filtered sections minus
an exclusion list), never listed by hand, so a page added to the portal
navigation reaches the home screen with no further change. The exclusion list
(`HOME_PORTAL_EXCLUDED_HREFS`) is empty: no portal page is unsuitable for the
home screen. Adding an entry requires a reason recorded here.

A test enforces this
([`portal-nav-completeness.test.ts`](../webui/app/src/lib/__tests__/portal-nav-completeness.test.ts)):
it reads the route files under `webui/app/src/routes/portal/`, maps each to
the path the router serves, and fails when a portal route is neither in the
registry nor in the exclusion list, when a registry entry or exclusion names
no route, or when, with every capability on, the home list differs from the
routes not excluded. A second test checks every combination of mode and
portal capability (96 sets) for equality between the home list and the
sidebar.

**Presentation.** The top bar's "Portal" group (`role="group"`, beside
Analytics and Settings) holds:

- the pinned **Account limits** link (AL46), one click from home, gated like
  every other entry;
- a **Portal pages** menu button. Up to fifteen entries do not fit a top bar
  as links, so they live in a dropdown panel under the button, in the
  sidebar's order and sections: the untitled core section first, then each
  titled section (Organization, Compute, Billing) under its title. The
  button shows a menu icon, the label "Portal" (hidden below the `md`
  breakpoint like its neighbors' labels) and a chevron; its accessible name
  is "Portal pages" at every width. With no portal page to list, the button
  is not rendered.
- The panel is right-aligned under the button, at most 16rem wide and never
  wider than the viewport minus a gutter, and at most 70% of the viewport
  high, scrolling inside itself; on a phone-width screen it stays within the
  screen.

**Keyboard and assistive technology.** The menu follows the WAI-ARIA
[disclosure navigation](https://www.w3.org/WAI/ARIA/apg/patterns/disclosure/examples/disclosure-navigation/)
pattern, so the entries remain links (open in a new tab, announced as links),
with the arrow keys of a
[menu button](https://www.w3.org/WAI/ARIA/apg/patterns/menu-button/):

- the button carries `aria-expanded` and `aria-controls` (the panel's id);
- Enter or Space toggles the panel; ArrowDown or ArrowUp on the button opens
  it and focuses the first or last entry;
- inside the panel ArrowDown and ArrowUp move between entries, wrapping, and
  Home and End go to the first and last; Tab moves through them in order;
- Escape closes the panel and returns focus to the button;
- focus leaving the menu, a pointer press outside it, following an entry, or
  any other change of route (browser Back, a redirect) closes it;
- each section's list is labelled by its title (the core list as "Portal");
  the current page's entry carries `aria-current="page"`; the focused entry
  is highlighted (`focus-visible`), and the button has the top bar's focus
  ring.

**Where it runs.** The menu is part of the WebUI, so it is the same in a
browser on `ah webui`, on a daemon or a hub, and in the desktop app, which
loads that WebUI; the capability set is the one the serving
`/api/v1/platform/capabilities` reports.

#### Global Controls

#### Filter Bar

A compact filter bar sits between draft cards and existing task cards:

- **Layout**: Single horizontal line with integrated controls
- **Controls**: Repository filter, Status filter, Creator filter (for multi-user mode)
- **Display**: `Existing tasks  Repo [all]  Status [all]  Creator [all]`
- **Behavior**: Clicking a filter opens an inline dropdown
- **Keyboard**: Tab navigates between filters, Enter/Space toggles selection
- **Styling**: Subtle separator line, filters highlighted when active

- **Search/Filter bar**: Global search across tasks with filters for status, agent, repository
- **Settings panel**: Theme selection (light/dark), IDE preferences, repository management
- **Enterprise administration**: In Platform Mode (the hosted, multi-tenant commercial plane)
  there is **no** generic customer WebUI "Admin panel" for tenants/fleet/hosts. Responsibilities
  split three ways:
  - **Customer settings (stay in the WebUI):** theme/IDE preferences, repository management, and
    per-user agent/model selection.
  - **Enterprise Admin Console (`/settings/enterprise`):** the customer-facing enterprise
    controls — SSO, SCIM, members & roles, access policies, audit/SIEM, Customer Lockbox,
    residency/privacy, quota policy, SLA/DR — specified in
    [`Enterprise-Admin-Console.md`](../platform/specs/Enterprise-Admin-Console.md).
  - **Operator-only (absent from the customer WebUI entirely):** tenant lifecycle
    (create/suspend/offboard/erase), fleet/capacity, and host/runtime-pool management live in the
    back-office [`Operator-Console-PRD.md`](../platform/specs/Operator-Console-PRD.md) on the
    separate operator origin; a self-hosted deployment's own operators use that operator surface,
    not a customer panel.

  Route-level tests assert that tenant-lifecycle, fleet, and host-management routes/controls are
  absent from the customer WebUI and that their APIs reject customer tokens.

#### Live Terminal: Predictive Local Echo (PLANNED)

> **Status:** ☐ Planned. Implementation: [Webui-Predictive-Local-Echo.milestones.org](../milestones/Webui-Predictive-Local-Echo.milestones.org).
> Design reference: VS Code's terminal typeahead (MIT, microsoft/vscode `src/vs/workbench/contrib/terminalContrib/typeAhead/`).
> Mosh's prediction engine (GPL-3.0) is a design reference only; no code is used.

Over a remote link, the live terminal (above) shows a typed character only after the
round trip to the agent's echo. This section adds predictive local echo: the panel draws
printable keystrokes at once, dim, and then reconciles them with the server's output.

**Decision record.** Operator, 2026-11-06, relayed by the fleet manager `agent-upgrades`:
"I've been using mosh with the agent's TUIs and it's mostly fine. Let's adopt the VS Code
solution. We can make it a toggle in the configuration (on by default)."

##### LECHO-REQ1 — Typed characters appear before the server echoes them

- **Outcome:** on a high-latency link, a viewer sees each printable character they type
  appear in the live terminal without waiting for the agent's echo.
- **Rationale:** the operator has used mosh's prediction with agent TUIs and found it "mostly
  fine"; the adopted design is VS Code's.
- **Observed:** with injected echo latency, the glyph is written at keystroke time, and the
  server's echo later confirms it (milestone M1, `predicts-at-keystroke-time`).

##### LECHO-REQ2 — On by default, configurable, and toggleable per viewer

- **Outcome:** local echo is on by default for every viewer. Each viewer can turn it off in
  the terminal panel; that choice is stored in that browser only and changes nothing for other
  viewers or for the agent. Read-only views never predict, whatever the setting.
- **Decision record:** operator, 2026-11-06, "We can make it a toggle in the configuration (on by default)."
  Operator, 2026-11-17: local echo is ON BY DEFAULT for every viewer, with a per-viewer toggle
  in the terminal panel stored in the browser. A served `terminal-local-echo` setting (an
  admin's fleet-wide off switch) is a later step and is not part of this milestone.
- **Observed:** with no stored choice, a live writable panel predicts; a toggled-off panel
  writes no prediction (milestone M2, `config-default-on`, `viewer-toggle-off`).

##### LECHO-REQ3 — Predictions appear only when the link is slow

- **Outcome:** predictions are shown only while the measured round trip (keystroke to its
  echo) is at or above the threshold. Below it, the viewer sees the server's output alone.
  The feature turns on and off by measured round trip, so no setting has to be tuned by hand.
- **Observed:** with an echo under the threshold, nothing is predicted; over it, predictions
  are shown (milestone M1, `no-prediction-under-threshold`, `enables-over-threshold`).

##### LECHO-REQ4 — The server's output is the record

- **Outcome:** after any server output, the grid the viewer sees equals what it would show
  without predictions. A wrong prediction is removed at the first server output that
  disagrees with it. Predictions are never sent to the agent; only the keystroke is.
- **Observed:** the injected-latency harness ends with the grid equal to the echoed text at
  every latency, and a mispredicted character is rolled back (milestone M1,
  `rolls-back-on-mismatch`, `grid-equals-echo`).

##### LECHO-REQ5 — Predicted text is drawn dim

- **Outcome:** a predicted character is drawn in a faint style (SGR 2), so the viewer can tell
  it from confirmed output.
- **Observed:** a prediction is written as `ESC[2m` + text + `ESC[22m` (milestone M1, `dim-style`).

##### LECHO-REQ6 — It never predicts where the echo cannot be trusted

- **Outcome:**
  - no prediction in a read-only or observer view, a recorded replay, or an ended session;
  - none while the program is on the alternate screen;
  - none after repeated misses, which suspend predictions for a while. Agent TUIs such as
    Claude Code and Codex redraw their own input box, and predictions against that redraw
    are wrong.
- **Observed:** each case has a unit test; the real-agent fixtures are milestone M3.

##### LECHO-REQ7 — The borrowed design is credited

- **Outcome:** the implementation derives from VS Code's MIT-licensed typeahead. Its
  copyright and licence notice stay in the source. No code from mosh (GPL-3.0) is copied.
- **Rationale:** this workspace is AGPL-3.0-only; the design can be reused with attribution,
  and the GPL code cannot be copied into it.
- **Observed:** the notice is present in `webui/shared/src/lib/terminal-local-echo.ts`.

##### Decisions (operator, 2026-11-17)

1. **Default and toggle.** On by default for every viewer, with the per-viewer toggle in the
   panel (LECHO-REQ2). The served `terminal-local-echo` setting is deferred.
2. **Thresholds.** Keep VS Code's values: 30 ms on, 15 ms off, with more than five samples and
   accuracy above 0.3 before predictions turn on. Mosh's 30/20 ms is not adopted.

#### Scheduled Tasks View (PLANNED)

The Scheduled Tasks view is a sibling of the regular task feed,
reachable via the dashboard sidebar (icon: clock) or the
`/scheduled-tasks` route. See
[Scheduled-Tasks.md](Scheduled-Tasks.md) for the underlying data
model. The view has three components:

**1. List page** (`/scheduled-tasks`): a tabular layout listing the
tenant's `ScheduledTask` rows.

| Column             | Description                                                                       |
| ------------------ | --------------------------------------------------------------------------------- |
| Status badge       | `●` Enabled (green) / `⏸` Paused (gray) / `✕` Disabled (red).                    |
| Name               | The scheduled task's name; clickable, navigates to the detail page.               |
| Schedule echo      | Canonical echo of the schedule (`Cron 0 * * * * UTC`, `Interval PT2H UTC`, etc.). |
| Timezone           | IANA timezone string.                                                             |
| Next fire          | Relative + absolute (`in 12m  ·  09:00 UTC`).                                     |
| Last run           | State badge + relative time + duration (`✓ 3m ago · 2m14s`).                      |
| Concurrency policy | `Allow` / `Forbid` / `Replace` pill.                                              |
| Actions            | Pause / Resume / Trigger / Edit / Delete buttons (icons with tooltips).           |

Filter bar above the table: status (`enabled | paused | disabled`),
workspace, creator. Search box for name + natural-language hint.

A "Create Scheduled Task" button opens the task entry card pre-set
with the Scheduling sub-section enabled.

**2. Detail page** (`/scheduled-tasks/{id}`): shows the full
configuration, the next 5 fires preview, and the run history.

- Header: name, status badge, schedule echo, action buttons (Pause /
  Resume / Trigger / Edit / Delete).
- **Configuration card**: schedule spec + timezone + concurrency
  policy + misfire policy + jitter + history retention. Inline
  edit links open the Advanced Options Modal pre-populated.
- **Task Spec card**: the stored `task_spec` rendered like the
  regular task-card preview (prompt, agent, sandbox profile,
  workspace, delivery). If `delegated_agent_id` is set, the card
  links to the Delegated Agent detail page.
- **Next 5 Fires panel**: live-updating via the SSE stream when the
  scheduler advances `next_fire_at`.
- **Recent Runs panel**: paginated list of `scheduled_task_runs`
  rows. Each row has a state badge (Pending / Provisioning /
  Running / Succeeded / Failed / Cancelled / Skipped / Replaced), a
  fire-time / started-at / finished-at triple, and a link to the
  underlying regular-task detail page. In-flight rows expose a
  "Cancel" button.

**3. Run history page** (`/scheduled-tasks/{id}/runs`): a full
filterable history backed by `GET /api/v1/scheduled-tasks/{id}/runs`.
Filters: `state`, `since`, `limit`. Each row links to the
underlying task's detail page (where the regular timeline / file
diff / activity surfaces work unchanged).

**Pause / Resume / Trigger semantics**:

- **Pause**: instantly halts subsequent fires; in-flight runs
  continue. The status badge flips to `⏸ Paused`. A toast confirms.
- **Resume**: clears the paused flag; the scheduler recomputes
  `next_fire_at` from `now()`. Fires missed during the pause window
  are NOT replayed.
- **Trigger**: fires immediately, subject to the configured
  `concurrency_policy`. If `Forbid` would block (a previous run is
  still in flight), the WebUI surfaces a confirm dialog offering
  "Cancel previous and trigger" (which switches to a Replace-style
  one-off) or "Cancel". The trigger button also supports a
  ⌘-modifier opening a small popover for `override_prompt` (a
  one-off prompt that does NOT edit the stored `task_spec`).

**Real-time updates**: the Scheduled Tasks view subscribes to the
existing SSE event stream and updates on
`scheduled_task.next_fire_at_changed`, `scheduled_task_run.created`,
and `scheduled_task_run.state_changed` events.

#### Repository Management

Repository selection integrated into the New Task popup combo-box:

- **Enterprise mode**: Curated list from workspace configuration
- **Local mode**: Auto-populated from previously used repositories with add/remove controls
- **Branch suggestions**: Live autocomplete from git repository
- **Validation**: Repository reachability and branch existence checks

Filters and branch suggestion endpoints (restored technical details):

- **Filters**: status (queued/provisioning/running/paused/completed/failed), agent type, projectId/repo, label key/values, date range; bulk actions (Stop, Cancel; role-gated).
- **Branch suggestions**:
  - Local mode: Use `git for-each-ref` against the local repo, cached in-memory per repo with debounce refresh.
  - Server mode: Query `/api/v1/repos/{id}/branches?query=<prefix>&limit=<n>` backed by the server's in-memory branch cache populated via standard git protocol.

### Sign-in Gate and Unauthenticated Behavior

> **Status:** ☐ Proposed (2026-10-30). Requirements:
> [PLCS-REQ1 and PLCS-REQ2](Platform-Login-and-Credential-Sync.md#requirements-statusproposed).
> Design, gate matrix and tests:
> [WebUI Door Gate and App-Brokered Access](Platform-Login-and-Credential-Sync.md#webui-door-gate-and-app-brokered-access).
> Today a local WebUI renders internal pages without a credential
> ([cause](Platform-Login-and-Credential-Sync.md#current-behavior-investigated-2026-10-30)).

What a user sees:

- **Unauthenticated means the sign-in page and nothing else.** A visit to any
  internal route (the dashboard, `/portal/*`, `/admin/*`, a task, a deep link,
  a bookmark) without a valid session redirects to the sign-in page and keeps
  the original path as a safe return-to. The server sends no internal page, no
  internal route code and no internal data before the redirect, and the sign-in
  page shows no navigation, page title or placeholder of the page that was
  asked for. There is no in-page "Sign in to see ..." message on an internal
  page.
- **The same on every path in.** A typed URL, a deep link, a session that
  expired or was revoked while a page was open (the page is cleared and the
  user lands on sign-in), the back button after signing out, and the
  background connections of the page (data requests, live event streams,
  terminals) all end at sign-in or a `401` with no data.
- **The public surface is only** the sign-in page, the files it needs, and a
  health probe.
- **Local WebUI is entered through the app.** By default the raw address in a
  browser reaches the sign-in page only, which offers to open the Agent Harbor
  app. The app signs itself in with a credential only it can obtain, so no
  one-time link is needed. If the device's secure store cannot be used, access
  is refused with a message that names the store problem and the explicit
  escape hatch.
- **Developer escape hatch.** `ah webui --open --link` (or the
  `webui.access = "link"` setting) keeps today's one-time-link sign-in. It
  warns on every use, and every page shows a persistent banner while it is on.
  There is no setting that turns sign-in off.

> **OSS single-user hub:** the WebUI sign-in offers a password (step 2a) and a
> passkey (WebAuthn, step 2b). The password form is the `/auth/password` route,
> and the passkey route is `/auth/passkey`. Both are served by the single-user
> WebUI in local mode and are reached by their address. `/auth/login` keeps its
> platform-only behaviour (the upgrade panel in local mode). A signed-in browser
> gets the whole single-user WebUI, not only the data endpoints. The API key
> stays a header credential for `ah` and is not a browser sign-in. A passkey
> needs HTTPS or `localhost`; OQ-PWL1 is decided (the RP ID is the assigned home
> name, `webui.assigned-name`). The user configuration key `webui.sign-in`
> selects `password` (default), `passkey`, or `password+passkey` (both factors).
> Methods and rules: [Self-Hosted-Fleet.md §3.9](Self-Hosted-Fleet.md#39-browser-access-to-the-hubs-webui-optional).
>
> The form shows a warning on a plain-HTTP origin that is not `localhost`,
> because the password then crosses the LAN in the clear. A wrong password and
> a throttled one get distinct answers, but neither names any state of the hub.
> A 401 on another page does not redirect to the form in local mode, as before:
> the form is reached by its address. Its copy says how to set a password
> (`ah server set-password`) when the hub has none.

### WSIGN-REQ1: Any page, signed out, leads to sign-in and back `[status:proposed]`

Operator decision, 2026-11-05 (R3), verbatim: "Hitting any page on the hub
when I'm not authenticated should take me to a login screen (including the
home page). Once I log in, I should reach the original page I've requested."
This supersedes "A 401 on another page does not redirect to the form in local
mode" for a server that requires sign-in (a hub with REST authentication, the
hosted platform). Owner: the webui-signin session (taken over from
webui-term on 2026-11-06). Design:

- A page whose first API read answers `401` (or a server that reports sign-in
  required in its capabilities) replaces itself with the sign-in page: the
  password form (`/auth/password`, or the passkey page in `passkey` mode) on
  a single-user hub, `/auth/login` on the hosted platform. It shows no part
  of the page that was asked for.
- _How a single-user page knows._ `GET /api/v1/auth/webui/sign-in` (open, no
  session) also answers `required`: `true` when the server is a single-user
  hub with REST authentication configured, `false` otherwise. The WebUI
  reads it before the first page renders. With `required: true` the login
  redirect is on (`setHostedLoginRedirectEnabled`'s single-user counterpart)
  and its target is the password form, or the passkey page in `passkey` mode.
  With `required: false` (a workstation daemon reached through its one-time
  link) a `401` still does not redirect, as before. The WebUI then asks
  `GET /api/v1/auth/webui/session` (WSIGN-REQ3); a `401` there redirects at
  once, before any page's own reads, so a signed-out visit never draws a
  page and then replaces it.
- A `401` that reaches the error boundary while the redirect is on renders
  the interim "Sign in required" state ("Taking you to the sign-in page..."),
  never "Something went wrong".
- The requested path, query and fragment go along as `next` (today's
  `loginRedirectTarget` drops the fragment; it keeps it). After sign-in
  the browser goes to `next` only when it is a path on this origin (it starts
  with one `/` and not `//` or `/\`, has no scheme and no host); otherwise
  to `/` (`resolvePostLoginTarget`).
- A session that expires while a page is open does the same on its next
  `401`, keeping the page's path as `next`.
- The sign-in page itself, its files and the health probe never redirect.
- Check: `test_hub_signed_out_page_goes_to_sign_in_and_back` (WebUI e2e,
  a real hub): `/`, `/tasks/<id>?at=1` and a deep settings page each land on
  the form and, after sign-in, on the page asked for; a `next` naming
  another origin lands on `/`.

**Addresses that name no page** (amended 2026-11-04 by the agent fixing
agent-harbor#664 at the operator's direction; reported to the operator, not
separately approved). The WebUI is served at the root of the daemon's or hub's
address (`http://<hub>:<port>/`); there is no `/webui/` prefix. A path outside
the reserved prefixes that names no WebUI file is answered with the
application (missing build assets, such as files under `assets/` and the
manifest and icon files, are a `404` instead), so a path that names no page (a
guessed `/webui/`, a stale bookmark) reaches the client router. The router
shows a "Page not found" page with a link to the home page (`/`, "Open Agent
Harbor"), one to the dashboard (`/dashboard`) and, once the
server has reported its capabilities, a link to sign-in: `/auth/login` where
hosted sign-in is on, otherwise the password form `/auth/password`. It is
never an empty page. The page shows no internal data, so it needs no session.
This does not decide the proposed sign-in gate above: a `401` on an internal
page still does not redirect.

### WSIGN-REQ2: The sign-in pages look like Agent Harbor, and offer "Keep me signed in" `[status:proposed]`

Operator decision, 2026-11-06 (ledger R31): the login page is designed to
match the rest of Agent Harbor, and it offers a "Keep me signed in" option.
Operator report, 2026-11-06, verbatim: "The login page is still not designed
to match the style of the rest of agent harbor." This requirement, the flow,
the session and its lifetime are owned by the webui-signin session (moved from
webui-term and agreed with the page owner, webui-taskpage, on 2026-11-06;
webui-taskpage reviews the screenshots). The session and its lifetime are
WSIGN-REQ3 and WSIGN-REQ4 below and
[Self-Hosted-Fleet.md §3.9](Self-Hosted-Fleet.md#39-browser-access-to-the-hubs-webui-optional).
Today the OSS pages (`/auth/password`, `/auth/passkey`) are unstyled forms
(a bare `<main>` with browser-default controls), so a signed-out visitor sees
the one page that looks nothing like the product.

- _Design:_ one shared View, `SignInShell` (in
  `webui/shared/src/components/sign-in/`, so the platform's `LoginPage` can
  import it), used by every sign-in page of the WebUI (`/auth/password`, `/auth/passkey`, and the device page; the hosted
  platform's `/auth/login` page adopts it when its owner chooses, it is a
  different repo). It is a page with no navigation, no page title or
  placeholder of the page asked for (WSIGN-REQ1, PLCS-REQ1), so it carries
  nothing from the app shell except the look:
  - the page background and a centred card on the app's surface tokens
    (`bg-surface-page`, card `bg-surface-card`, `border-bdr`, the same radius and
    shadow as the dashboard cards), dark and light with the app's theme, 24 rem
    wide at most, 16 px gutter on a phone;
  - the Agent Harbor mark and name above the form, the heading ("Sign in") and
    one line of context ("to the Agent Harbor hub"; the hub's assigned name is
    not shown, since the sign-in methods answer does not carry it);
  - the fields on the app's input style (the one the dashboard's draft card
    uses): visible label, 40 px tall, brand-cyan focus ring, `autocomplete`
    and `inputmode` set, the password field with a show/hide toggle that is
    a button with an accessible name;
  - one primary button (brand cyan, full width) that shows a busy state while
    the request is in flight and cannot be pressed twice;
  - messages (a wrong or throttled password, an unreachable hub, the plain-HTTP
    warning, the "this hub signs in with a passkey" notice) in a status region
    with the app's error and warning colours and an icon, never colour alone;
    `role="alert"` as today. The texts stay as `password-sign-in` and
    `passkey-sign-in` produce them: this requirement changes the look, not
    what is said or revealed (neither answer names any state of the hub),
    with the two additions below;
  - _no password set_ (SETPW-REQ3, `401 password_not_set`): a notice, not
    an error, that names the exact command the hub sent (`command`, for
    example `ah server set-password` or
    `AH_HOME=/var/lib/agent-harbor ah server set-password`) in a code block
    with a copy button, and the second way,
    `ah server set-password --server <name>` from a computer whose `ah` reaches
    this hub. The password field stays, so the page works once it is set;
  - _throttled_ (`429` with `Retry-After`): "Too many attempts. Try again in
    N s.", where N counts down once a second from `Retry-After` to zero. The
    button is disabled until it reaches zero, and then the message clears.
    The countdown is the only timer on the page, and it stops at zero. A
    second line says "Your password was not changed.", and a wait of a
    minute or more also names the local time it ends, so a lockout never
    reads as a forgotten password. The `429` body's message states the wait
    the same way (taken from webui-term's handoff draft, 2026-11-06);
  - the alternative method as a secondary link under the form ("Use a passkey
    instead" / "Use a password instead") only when the hub offers it. The
    passkey page offers the password in `password` mode (where that page
    enrols a passkey). The password page offers a passkey only when the
    hub's sign-in methods answer reports a passkey that signs in alone
    alongside the password, which none of today's modes does (in
    `password+passkey` the passkey is the second factor); it follows the
    rule for a mode that would;
  - keyboard: Tab order label, field, toggle, checkbox, button; Enter submits;
    focus starts in the first field; no animation beyond the focus ring and the
    busy state (R26: nothing infinite).
- _Keep me signed in:_ a checkbox under the password (and on the passkey page),
  labelled "Keep me signed in on this device" with the hint "Not for shared
  computers" and **unchecked by default**. Checked, the request carries
  `keepSignedIn: true`; the hub then issues the longer-lived session (the
  lifetimes and how they slide are WSIGN-REQ4: the page states no number).
  When both factors are required the choice is made on the password step and the
  ticket carries it to the passkey step, so it is asked once. The page stores
  nothing about the choice (no `localStorage`, no cookie of its own): the next
  visit starts unchecked. A hub that does not know the field ignores it, and the
  page works unchanged. The checkbox is shown on a plain-HTTP non-localhost
  origin too, next to the existing warning, which stays.
- _Storybook and tests first:_ stories for the password form (default, busy,
  wrong password, throttled with its countdown, no password set with this
  hub's command, unreachable, plain-HTTP warning, passkey-only notice, both
  factors with the passkey prompt, phone width, light and dark);
  component tests for the keyboard contract, the busy state, the checkbox
  default and that `keepSignedIn` is sent only when it is checked; a visual
  regression baseline per theme; the existing sign-in tests
  (`auth-pages.test.tsx`, `login-transport-flow.test.tsx`) keep passing
  unchanged, which is how this proves it changed no behaviour. A Playwright
  test against a real hub signs in with the box checked and asserts the
  request body; whether the session outlives the browser and a restart is
  WSIGN-REQ3's and WSIGN-REQ4's test.
- _Not in scope:_ the hosted platform's `LoginPage` (the platform repo; it can adopt `SignInShell`);
  a "Forgot password" flow (the hub sets passwords with `ah server set-password`,
  and the page's copy says so when the hub has none).

### WSIGN-REQ3: A sign-in survives a hub restart, and can be revoked `[status:proposed]`

Operator decision, 2026-11-06, relayed by the manager session (agent-upgrades):
a WebUI session is lost at every hub restart or pin upgrade, because the
secrets are an in-memory map of SHA-256 digests (`crate::data_auth::UiAuth`)
with a 12-hour life. "Persist the digests (with expiry and revocation) in the
hub DB." What stays: a 256-bit random secret handed to the browser once, only
its digest kept, the cookie `HttpOnly` and `SameSite=Strict`. Owner:
webui-signin. Design:

- _What is persisted._ A **web session**, the cookie session of a browser: one
  minted by a password sign-in, a passkey sign-in or a redeemed one-time link
  (SETPW-REQ4). A login code (two minutes, single use) and the Electron GUI's
  token (bound to its control-socket connection) stay in memory only, as today.
- _Table._ `webui_sessions` in the server's own database (the SQLite
  `daemon.sqlite` of a hub or workstation; the PostgreSQL migration set has
  the same table): `secret_digest` (hex SHA-256 of the secret, primary key),
  `method` (`password`, `passkey` or `login-link`), `keep_signed_in` (0 or 1),
  `created_at`, `last_used_at`, `expires_at` (Unix seconds) and `revoked_at`
  (null until revoked). No secret, no client address and no user agent is
  stored. A server built without a database (the embedded server, unit tests)
  keeps web sessions in memory, as today.
- _Minting._ The row is written before the cookie is sent. If the write
  fails, the sign-in answers `503` with no cookie, and the failure is logged
  (WSIGN-REQ6). Live web sessions are bounded by `MAX_OUTSTANDING_UI_SECRETS`,
  as the in-memory UI secrets are; a sign-in beyond it answers `503`.
- _Checking._ At start the server loads every row that is neither revoked nor
  expired, and answers each request from memory, with no database read per
  request. Rows that expired or were revoked are deleted at start and once an
  hour; the hourly pass spares a row for two minutes past its recorded expiry,
  because memory may have slid it within the last minute.
- _Ordering._ (Amended 2026-11-06 after review.) A mint writes its row and
  adds the session to memory as one step that a "revoke every session"
  cannot fall between, and the live count stays under the bound across
  concurrent mints. A sign-in reads a revocation generation before it checks
  the credential and mints only if no "revoke every session" ran since, so a
  sign-in that proved the old password cannot outlive the change.
- _Sliding._ Each authenticated request moves the session's expiry forward
  (WSIGN-REQ4) in memory. The new `last_used_at` and `expires_at` are written
  at most once a minute per session, so a restart costs a session at most a
  minute of its sliding.
- _Revocation._ `POST /api/v1/auth/webui/sign-out` (cookie, same-origin, as
  every state-changing cookie request) marks the cookie's session revoked,
  writes that before it answers `204`, and clears the cookie (`Max-Age=0`).
  The WebUI's account menu offers "Sign out". Setting the password through the
  admin API (SETPW-REQ2) revokes every web session, since a changed password
  means the old one may be known. Setting it with the local file write
  (`ah server set-password` on the hub) cannot reach the running hub's memory,
  so it ends no session, and the command says so and names `--server` for
  the way that does.
- _Reading one's session._ `GET /api/v1/auth/webui/session` answers `200
{"method", "keepSignedIn", "expiresAt"}` for the cookie's live web session,
  and `401` otherwise. For a "keep me signed in" session it also re-sends the
  cookie with a fresh `Max-Age` (WSIGN-REQ4). The WebUI calls it once per
  page load (WSIGN-REQ1).
- Checks (`crates/ah-rest-server/tests/webui_sessions.rs`, each on a real
  SQLite file shared by two server instances started one after the other):
  `webui_session_survives_a_restart`, `webui_sign_out_revokes_across_a_restart`,
  `webui_session_expired_before_a_restart_is_refused`,
  `webui_session_database_holds_no_secret` (the database file's bytes do not
  contain the secret), and `webui_session_mint_fails_closed` (a database that
  refuses the write yields `503` and no cookie).

### WSIGN-REQ4: "Keep me signed in" chooses a browser-length or a long session `[status:proposed]`

Operator decision, 2026-11-06, verbatim: "I think there should be an option
'Keep me signed in' on the login page." Relayed with it: unchecked, a short
sliding session that ends with the browser; checked, a long one (days),
sliding on use; both lifetimes configurable. Owner: webui-signin. Design:

- _The request._ `POST /api/v1/auth/password/session` and `POST
/api/v1/auth/passkey/sign-in/session` take an optional `keepSignedIn`
  boolean (absent means `false`). In `password+passkey` mode the password step
  records the choice with the ticket it issues, and the passkey step uses that
  recorded choice, so a value sent to the passkey step with a ticket is
  ignored. A redeemed one-time link is a browser-length session.
- _Unchecked (a browser-length session)._ The cookie has neither `Max-Age`
  nor `Expires`, so it ends when the browser does. On the hub the session
  ends after `webui.session-idle-hours` (default 12) without a request, and
  each request starts that period again.
- _Checked (a long session)._ The cookie has `Max-Age` of
  `webui.keep-signed-in-days` (default 30) in seconds. The session ends after
  that many days without a request, and each request starts the period again.
  `GET /api/v1/auth/webui/session` re-sends the cookie with the full
  `Max-Age`, so the browser's copy slides too.
- _Configuration._ Both keys are under `[webui]` in the user configuration of
  the server, read at start (`crates/ah-cli/src/webui_sign_in.rs`). Each is a
  whole number: hours from 1 to 168, days from 1 to 400 (browsers cap a
  cookie's lifetime at 400 days,
  <https://httpwg.org/http-extensions/draft-ietf-httpbis-rfc6265bis.html#name-the-max-age-attribute>).
  A value outside its range, or not a whole number, is replaced by the default
  and logged as an error.
- Checks: `webui_browser_session_cookie_has_no_max_age`,
  `webui_kept_session_cookie_has_max_age` (in `webui_sessions.rs`),
  `webui_session_slides_on_use` (a unit test of `crate::webui_session` with an
  injected clock, since a real session cannot be left idle for hours),
  `webui_keep_signed_in_rides_the_ticket`
  (`webui_passkey_sign_in.rs`), and `webui_session_lifetimes_from_configuration`
  (`webui_sign_in.rs` unit tests).

### WSIGN-REQ5: Behind TLS the cookie is `Secure`, and the client is the real one `[status:proposed]`

Operator decision, 2026-11-06, relayed by the manager session: add `Secure`
when the request came over HTTPS; nginx on 443 is coming
([Self-Hosted-Fleet.md §3.3.1](Self-Hosted-Fleet.md)); trust
`X-Forwarded-Proto` only from a configured proxy. Owner: webui-signin. Design:

- _Configuration._ `webui.trusted-proxies` under `[webui]`: a list of IP
  addresses (default empty). A request whose socket peer is one of them is a
  proxied request. For one, the scheme is the last `X-Forwarded-Proto` entry
  and the client address is the last `X-Forwarded-For` entry: the entries the
  proxy wrote, after any the client sent. For every other request the two
  headers are ignored, the scheme is `http` and the client is the socket's
  peer. An entry that does not parse leaves the scheme `http` and the client
  the peer (and the client entry is logged); an address with a port
  (`192.0.2.5:1234`, `[2001:db8::1]:443`) is read without it. Trusting a
  loopback address trusts every process on the host, including its agents,
  to name the client, so the server logs a warning at start when the list
  holds one; a proxy address no local agent uses is preferred.
- _The cookie._ Every `Set-Cookie` for `ah_ui_session` (sign-in, refresh,
  sign-out) adds `Secure` when the request's scheme is `https`.
- _The client address._ The password throttle and the sign-in log
  (WSIGN-REQ6) key on that client address, so browsers behind one proxy do
  not share a throttle bucket, and a client cannot choose its bucket.
  _Approved 2026-12-27 by ZK (tui answer):_ it is also the "source address" by
  which the pairings that wait on a hub are limited
  ([Voice-Apps.md](Voice-Apps.md#pairing-and-signed-requests)).
- The proxy configuration this expects is nginx's
  `proxy_set_header X-Forwarded-Proto $scheme;` and
  `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;`
  (<https://nginx.org/en/docs/http/ngx_http_proxy_module.html#var_proxy_add_x_forwarded_for>).
- Checks (`webui_sessions.rs`): `webui_cookie_is_secure_only_through_a_trusted_proxy`
  (a forged `X-Forwarded-Proto: https` from an untrusted peer gets no
  `Secure`) and `webui_throttle_keys_on_the_forwarded_client`.

### WSIGN-REQ6: Every sign-in outcome is logged and counted `[status:proposed]`

Operator report, 2026-11-06, relayed by the manager session: the hub logs
nothing about sign-in. The operator's correction the same day shows why it
matters: a `too_many_attempts` they saw came from two probes from
`127.0.0.1` within a second, not from a lockout of theirs, and nothing was
logged that could tell the cases apart. Log every outcome at info level, with its time, address
and outcome and never the password, and add a counter. Owner: webui-signin.
Design:

- _One line per outcome_, at `info` on the `ah_audit` target, event
  `webui_sign_in`, with `method` (`password`, `passkey`, `login-link` or
  `sign-out`), `outcome` and `client` (WSIGN-REQ5's address, or `unknown`).
  The time is the log line's own. The outcomes are `signed_in`,
  `passkey_pending`, `wrong_password`, `password_not_set`, `throttled` (with
  `retry_after_s`), `wrong_passkey`, `cross_site`, `not_offered`,
  `invalid_link`, `signed_out`, `not_signed_in` (a sign-out with no live
  session) and `error`. A line never holds a password, a secret, a ticket, a
  challenge or a digest. The throttled, cross-site and not-offered outcomes,
  which return early today, are logged too. A request the tenant middleware
  refuses before it reaches a sign-in route (a sign-out with a dead cookie on
  a hub) is logged by the middleware's own `auth_failure` line instead.
- _Counter._ The server counts each `(method, outcome)` since it started.
  `GET /api/v1/auth/webui/sign-in/stats` answers `{"since": <Unix seconds>,
"counts": {"password.signed_in": 3, …}}` to the owner (a header credential,
  or a web session's cookie), and `401` to anyone else.
- Checks: `every_sign_in_outcome_is_logged_once` (captures the `ah_audit`
  events of each outcome and asserts the fields and the absence of the
  password) and `sign_in_stats_count_each_outcome` (`webui_sessions.rs`).

### WSID-REQ1: A session shows its handle, the name agents quote `[status:implemented in part]`

Operator decision, 2026-11-06 (ledger R32): the WebUI shows a session's handle,
the same string agents quote in terminal output. The handle itself (grammar,
uniqueness, resolution) belongs to [Session-Handles.md](Session-Handles.md)
(SH-REQ1 to 7); this requirement is only how the WebUI shows it.
Amended 2026-11-07 from the proposed `host:name` string to the shape the hub
now sends (SH-REQ6): the first draft assumed `handle` was a string and the
scope always a host.

- _Source:_ the page never builds a handle. The server sends
  `handle: { scope, qualifier, name, display }` on the REST `Session` and on
  inbox items, and `superseded: true` when the session no longer holds it. The
  page shows `handle.display` (`<qualifier>:<name>`, for example
  `nixos-ci-bare-001:webui-pageperf`) exactly as sent, character for character:
  no trimming, no case change. A child session's `name` is already its
  parent's name plus `.<suffix>`; the page does not compose it. A session
  without a handle (an older server, a session written before handles) shows no
  handle and no placeholder, and never its raw id as a "handle". A superseded
  handle is shown struck through with a title that says the session no longer
  holds it.
- _Amended 2026-11-30 (operator, relayed by agent-upgrades):_ the session
  names on every surface match the fleet's tmux window names. A session
  holding a handle is titled by it. The narrow sidebar row shows only the
  handle's `name`, which is the window name (for example
  `session-handles@agent-upgrades`). It never truncates that name and wraps it
  instead. The host and the session's old title are in the row's tooltip. The
  dashboard's session cards, the task page header and the inbox item title
  show the full `display`. A session with no handle keeps today's title: the
  description, else the derived title. A superseded handle is not the
  session's name, so it titles nothing. It is shown struck through as before.
  This replaces the 2026-11-19 rules below that kept the description as the
  title and put the handle only in a tooltip or the meta line.
- _Full or short:_ SH-REQ6 has the full form shown when the viewer can see
  sessions of more than one scope, and a short form otherwise. The page shows
  the full `display` on the wide surfaces above and the name part in the
  sidebar, by the operator's rule of 2026-11-30.
- _Task details page:_ the breadcrumb's title is the focused session's full
  handle, with the prompt's title in its tooltip (2026-11-30). The handle is
  also a monospace chip in the status bar, with a copy button (`aria-label`
  "Copy handle <handle>") and the full handle as its text, never truncated in
  the middle. The chip follows the focused session.
- _Session list and cards:_ a sidebar session row shows only its pie, its
  title and its sub-session count (the operator, 2026-11-19). Its title is the
  handle's name, wrapped and never truncated, with the full handle and the old
  title in its tooltip (2026-11-30). A dashboard session card is titled by the
  full handle, with the prompt or description in the title's tooltip. Its meta
  line shows the handle only when it is superseded.
- _Inbox:_ an inbox item is titled by its session's full handle, with the
  server's `label` in its tooltip (2026-11-30).
- _Sidebar rows and the server:_ a row shows its handle when its record carries
  one. `GET /tasks/{id}/sessions` does not carry `handle` yet, so on a task
  route only the focused session's row shows it; on a standalone session route,
  whose graph is built from `GET /sessions`, every row does.
- _Renames while the sidebar is open (2026-12-03):_ the sidebar reads the
  sessions once and then follows the lifecycle feed (OBS-M16). The server
  publishes a rename as a `session_status_changed` frame with the status
  unchanged and the new `handle` (`specs/REST-Service/API.md` § Session
  Lifecycle Feed; `PATCH /api/v1/sessions/{id}` and the hub following a
  daemon's rename, SH-REQ8), and the row takes the frame's handle, in place
  and without reading the session again. A frame without a handle keeps the
  row's (agent-upgrades and ux-home, 2026-12-03). Test:
  `sh_areq8_renames_a_row_from_the_frame_without_a_read` in
  `workspace-sidebar.test.tsx`.
- _Search (not built):_ the sidebar search matching a handle (a substring of the
  display, or a `handle:` filter of the history query) needs the history query
  to know the field; it is open.
- _Test:_ `wsid_areq1_*` and `sh_areq6_*` in
  `webui/shared/src/lib/session-handle.test.ts` (display as sent, child,
  superseded, none, name part, title choice), `sh_areq6_*` in
  `webui/shared/src/viewmodel/inbox-vm.test.ts` (inbox title),
  `SessionCard.test.tsx` (card title),
  `SessionHandleChip.test.tsx` (chip and copy), `TaskListItem.test.tsx` (row),
  `task-details-session-resolution-vm.test.ts` (standalone graph) and
  `stand-ins/__tests__/task-details.test.tsx` (the page: header title, chip and
  the sidebar row's name, none without a handle). Storybook: the
  `NamedSession` and `SupersededHandle` stories of `Pages/TaskDetails`. End
  to end against a real hub: open a session whose `GET /sessions/{id}`
  carries `handle` and read the header and the chip.
- _Depends on:_ SH-REQ6 (landed on `agents` in 179b4ed2d).

### Health Page (Electron only) `(proposed)`

☐ Proposed, pending the operator. The Electron app gets a Health page that mirrors
`ah health` and offers a fix button per issue. It is deliberately **not** a
WebUI route: it must render when the daemon that serves the WebUI is stopped or
is another build, and a daemon-served page would be stopped at the door gate
([PLCS-REQ1](Platform-Login-and-Credential-Sync.md#plcs-req1-an-unauthenticated-webui-session-sees-no-internal-page))
when it is not signed in. The WebUI has no Health route and links to none.
Design, data source and states:
[Agent-Harbor-GUI.md § Health Page](Agent-Harbor-GUI.md#health-page-proposed).

### Account Menu

☐ To be built (amended 2026-11-26). There is no upper-right account menu
([top-bar.md → TOP-36](Design-System/WebUI/top-bar.md)): the entries below
are to be built into the top bar's hamburger menu. The earlier `AccountMenu`
and `ChannelOnboardingWizard` components, which no route mounted, were
removed; until the entries exist the WebUI shows the executors in the
`Navbar`'s executor summary and has no UI for the Manager's chat presence or
channel onboarding. The entries' structure adapts based on whether the app
runs in local mode or platform mode.

#### Local Mode (Single User)

A hamburger/settings icon (≡) opens a dropdown menu with:

- **Executors Section**:
  - Grouped by OS (macOS, Linux, Windows) with count per OS
  - Example: `macOS (3)`, `Linux (5)`, `Windows (1)`
  - Clicking an OS expands a sub-menu listing individual executors
  - Each executor entry shows its name/hostname and a "Copy ID" action
  - Executor IDs can be pasted in the chat to tell the manager agent which executors to use for a task

- **Manager Agent Section**:
  - Status indicator (● online / ○ offline) for the manager agent itself
  - Sub-menu showing **per-user private-chat presence** on each chat
    network (Telegram first; Slack and Discord follow the same pattern;
    see [External-Conversation-Routing.md](External-Conversation-Routing.md) for the
    cross-network model):
    - Each row: network name + state badge:
      - **Online** (green) — the current user has an active
        `chat_user_bindings` row for this network. Clicking opens
        the existing chat with the bot — `https://t.me/<BotUsername>`
        for Telegram, the analogous URL for other networks.
      - **Pending connect** (amber) — a deep-link token has been
        minted in this session but not yet consumed. Clicking re-opens
        the deep link.
      - **Not connected** (grey) — no binding. Clicking calls
        `ah manager join`'s REST equivalent (mint a start-token,
        receive the deep link, open the link in a new tab).
      - **Errored** (red) — last bot worker iteration reported a
        token/network error. Click opens a tooltip with the error and
        a "Reconnect" button that revokes the binding and re-mints.
    - Each row has a kebab menu with: "Copy bot handle", "Disconnect
      <network>", and (for admins) "Manage bot…" (links to the channel
      CRUD form).
  - "Onboard to new channel" option at the bottom — launches the
    channel onboarding wizard (uses `POST /api/v1/manager/channels`
    with channel-type-specific config; see
    [REST-Service/API.md](REST-Service/API.md) Manager Agent section
    for request/response shapes and per-type config requirements).
    This is the _operator-level_ surface for registering a new branded
    bot for the tenant; it is distinct from the _per-user_ "Connect"
    button described above.

- **Settings** link
- **About Agent Harbor** link

##### Per-user binding semantics

The presence state shown in this menu is **per-user**, not per-tenant.
Two members of the same tenant see different states: each connects
their own AH identity to the platform bot via their own deep link.

For users who belong to **multiple tenants**, each tenant has its own
row in the binding list. The menu shows one entry per
`(channel_type, tenant_id)` the user has access to. Clicking "Connect"
on a tenant whose binding is missing mints a token scoped to that
tenant.

##### Group chat onboarding (workspace settings page)

Connecting a _group_ room is per-workspace, not per-user. The flow
lives on the workspace settings page (not the account menu), because:

- A room binds to one `(tenant, workspace)`
  ([External-Conversation-Routing.md](External-Conversation-Routing.md#chat_room_bindings--group-chat-pinned-to-a-workspace)),
  so the workspace context must be explicit.
- A workspace admin (not every user) is the appropriate authorizer.

On a workspace's settings page, a "Chat rooms" section shows:

- A table of currently-bound rooms (`channel_type`, room title /
  platform_chat_id, bound-by user, bound-at timestamp, "Revoke" action).
- A "Connect a chat room" button per supported network. Clicking it:
  1. Mints a single-use room-bind token via
     `POST /api/v1/manager/rooms/invite` for this workspace.
  2. Shows a modal with the token + per-network instructions:
     "Add `@AgentHarborBot` to your Telegram group, then send
     `/connect <token>` in the group within the next hour."
  3. Optionally polls for the binding to appear and dismisses the modal
     on success (or surfaces a toast notification).

Group binding can also be initiated _from within the room_ (Flow B in
[External-Conversation-Routing.md](External-Conversation-Routing.md)): a privately-bound
user runs `/connect` with no token, the bot replies with a list of
_that user's_ workspaces, and the user picks one. No WebUI step is
needed for Flow B — the user's existing private binding proves their
workspace access. The "Chat rooms" table in WebUI reflects bindings
created by either flow identically.

##### Group attention model (clarification)

Bots stay in groups with Telegram-style "privacy mode" **off**, so they
receive every message and the workspace's chat history accumulates full
context. The agent only **acts** (invokes the LLM, replies, opens a
task) when explicitly addressed: bot username mention, reply to one of
the bot's previous messages, or a slash command. Background traffic is
buffered without burning model tokens — see the
[External-Conversation-Routing.md](External-Conversation-Routing.md) "Group attention
model" section.

#### Platform Mode (Multi-User, Multi-Team)

A user avatar/name button opens a dropdown menu with:

- **User Info**: Name, email, avatar
- **Team Sections** (one per team the user belongs to):
  - Team name as section header with role badge (Admin / Operator / Viewer)
  - **Executors** sub-section (same as local mode, scoped to team):
    - Grouped by OS with counts
    - Click OS to see individual executors with Copy ID
  - **Manager Agent** sub-section (same as local mode, scoped to team):
    - Status indicator + chat-network presence list per the four-state
      model documented above. Bindings are scoped to _this team_; if
      the user is in three teams, they see the chat-network presence
      separately under each team section (one private chat per
      tenant — see "Per-user binding semantics" above).
    - "Onboard to new channel" option (same API as local mode:
      `POST /api/v1/manager/channels`) — registers a new branded bot
      for this team.
- **Account Settings** link
- **Sign Out** link

#### Executor Identifiers

Executor IDs are short, human-readable identifiers (e.g., `mac-build-01`,
`linux-gpu-runner-2`) that users can reference in chat messages to direct
the manager agent to use specific executors:

> "Run the tests on `linux-gpu-runner-2` and build the release on `mac-build-01`"

The Copy ID action copies the identifier to the clipboard with a brief
"Copied!" tooltip confirmation.

#### API Endpoints

**Standard REST API** (available in local mode — see [REST-Service/API.md](REST-Service/API.md)):

| Method | Path                                    | Description                                                                         |
| ------ | --------------------------------------- | ----------------------------------------------------------------------------------- |
| GET    | `/api/v1/executors/summary`             | Executor counts by OS                                                               |
| GET    | `/api/v1/executors`                     | List individual executors with IDs                                                  |
| GET    | `/api/v1/manager/status`                | Manager agent online status                                                         |
| POST   | `/api/v1/manager/channels`              | Register a new channel (bot)                                                        |
| GET    | `/api/v1/manager/channels`              | List registered channels                                                            |
| GET    | `/api/v1/manager/channels/:id`          | Get channel details                                                                 |
| PATCH  | `/api/v1/manager/channels/:id`          | Update channel config                                                               |
| DELETE | `/api/v1/manager/channels/:id`          | Unregister a channel                                                                |
| POST   | `/api/v1/manager/channels/:id/test`     | Send test message                                                                   |
| POST   | `/api/v1/chat/start-tokens`             | Mint per-user private-chat deep-link token (body: `{network, tenant_id}`)           |
| GET    | `/api/v1/chat/bindings`                 | List current user's private-chat bindings (optional `?network=` filter)             |
| GET    | `/api/v1/chat/bindings/:id`             | Get one private-chat binding                                                        |
| DELETE | `/api/v1/chat/bindings/:id`             | Revoke a private-chat binding                                                       |
| POST   | `/api/v1/chat/room-tokens`              | Mint a group-room bind token (body: `{network, tenant_id, workspace_id}`)           |
| GET    | `/api/v1/chat/rooms`                    | List group-chat bindings (optional `?network=&workspace_id=` filters)               |
| GET    | `/api/v1/chat/rooms/:id`                | Get one group-chat binding                                                          |
| DELETE | `/api/v1/chat/rooms/:id`                | Revoke a group-chat binding                                                         |
| POST   | `/api/v1/chat/:network/webhook/:secret` | Network → AH inbound delivery (network in path because it's the network's contract) |

The `/chat/*` routes are designed once and shared by every chat
network. Network selection happens via the **request body** for
AH-side operations (start-tokens, bindings, rooms) so the schema is
uniform across Telegram/Slack/Discord; the webhook receiver is the
only route where the network appears in the **path**, because the URL
is the contract handed to that network's servers. See the "REST
surface" section of [External-Conversation-Routing.md](External-Conversation-Routing.md)
for the rationale and the Telegram-Chat M2 → generic migration table.

**Platform API** (multi-user/team features — see [Platform-Commercial.md](Platform-Commercial.md)):

| Method | Path                 | Description                       |
| ------ | -------------------- | --------------------------------- |
| GET    | `/api/v1/user/teams` | Teams the current user belongs to |
| GET    | `/api/v1/user/me`    | Current user info (name, email)   |

### Visual Design & Theming

#### Modern Web Aesthetics

The WebUI follows a clean, modern design with light/dark theming only:

- **Light Theme**: Subtle shadows and modern card design
- **Dark Theme**: Catppuccin Mocha-inspired colors
- **Rounded borders**: Modern card design with generous padding and breathing room
- **Subtle shadows**: Layered depth without overwhelming the interface
- **Responsive design**: Adapts gracefully from desktop to mobile

#### Component Styling

- **Cards**: Clean rounded borders, subtle shadows, proper padding
- **Buttons**: Modern button styles with hover/focus states
- **Popups**: Lightweight combo-box popups with backdrop and smooth animations, with the visible boundary of WUI-REQ2
- **Status indicators**: Color-coded badges and icons matching task states
- **Form controls**: Clean inputs with validation states and helper text

<a id="wui-req2-popups-stand-out-from-the-page"></a>

#### WUI-REQ2: Popups stand out from the page

☐ Proposed (operator, 2026-11-19): "The popup menus everywhere needs a bit more
distinctive borders or they should use a different background. Right now, it's
difficult to see their boundaries." Every popup, popover, dropdown, menu and
completion list of the WebUI (the top bar's popups, the spend and context
popups, the filter and search completion, the priority menu) uses one shared
elevated surface: a background token distinct from the page background, a
border token with more contrast than the section borders, and a soft shadow,
defined once in the shared tokens and classes and used by all of them, in the
light and the dark theme. _Observed by:_ a unit test that every popup
component carries the shared class; light and dark screenshots of each popup
story.

#### Visual design iteration campaign (planned)

The operator (2026-11-19): "After the current set of requested changes is fully
delivered, I think it would be the right time to start the visual design
iteration campaign. Right now, I think the various popups and the contents of
the right sidebar are not very well designed, but the scope of the campaign
should really cover everything. As explained in the guides, the design briefs
and the specs must be detailed enough to precisely define what our expectations
for the available functionality and the quality of the design are." (Earlier,
2026-11-18: "it may be worth doing some visual design iteration campaigns
because we've lost a bit of the attractiveness of the design.") A visual design
iteration campaign covering the whole WebUI is planned, after the operator's
2026-11-19 batch lands. Its goal is to improve the current design by fixing
its imperfections, not to redesign it (operator, 2026-11-19: "The goal of the
campaign would be to improve the current design by fixing imperfections in
it"; there is no Figma reference). It runs the screenshot-and-review loop of
[ah-lib/guides/Visual-Design-Iteration.md](../ah-lib/guides/Visual-Design-Iteration.md),
reviewing related stories together in review groups for consistency, against
design briefs (see [WebUI-Design-Brief.md](Design-System/WebUI-Design-Brief.md))
and specs detailed enough to define the expected functionality and design
quality. It is tracked from the ux-home session, not as a milestones plan. The
campaign itself is not specified here.

Direction for the campaign's briefs (operator, 2026-11-19):

- **Audience and style.** "The design brief should really aim for a modern
  mainstream design aimed for professional developers with a slight bias
  towards power users we are trying to appeal to."
- **Competitor benchmark.** "Potentially the visual design iteration can also
  benchmark our designs against those of competitors which you can probably
  find screenshots for online." Reviews may compare the WebUI with public
  screenshots of comparable products.
- **One background is a preference, not a hard rule.** The single background
  with subtle borders
  ([TDP-REQ23](WebUI-Task-Details-Page.md#tdp-req23-the-central-column-is-a-cardless-activity-feed-on-one-background))
  stays the direction: "I like the new design
  better than the previous one, as it makes the whole screen much calmer and
  the content pops out of the surrounding scaffolding, but perhaps it's going
  a bit too far and some elements now are a bit hard to distinguish and some
  affordances are hard to recognize." The campaign may separate regions or
  controls by tone where that makes an element or an affordance recognizable.
- **Reading measure.** Prose (requirements cards, spec text) is set to an
  established reading measure, about 66 characters per line within 45–75,
  not narrower (operator: the requirements cards' "ideal size for reading
  … is wider than their current max width. These should be established
  human factors"). Prose cards are laid out by two settings, not capped at
  the measure (operator, 2026-11-19: capping "can leave a bit of empty space
  in the sidebar when the sidebar is wider than the max-width of the card.
  Previously, the cards were being split at this point. Perhaps, we need two
  settings values governing the behavior - size over which splitting is
  desired and min width for the card. Once a card is above the desired
  width, it keeps growing until the container can take another column at
  the min width."). Below the split width (about 66 characters of the
  cards' text, default) one card fills the sidebar. Above it, cards grow
  until another column of at least the minimum width (about 40 characters,
  default) fits, and then they split. No empty space is left beside or
  inside the cards.
- **Consistent icon actions.** Icon buttons that sit together share one rest,
  hover and focus style (the share icon was a different colour at rest from
  the open-in-IDE and open-in-Agent-Harbor icons).

#### Task Card Design

- **Compact layout**: Information-dense but not cramped
- **Progressive disclosure**: Expandable sections for additional details
- **Live indicators**: Animated elements for active tasks
- **Action buttons**: Contextual actions based on task state

#### Keyboard Shortcuts Footer

Single-line footer (like Lazygit) showing keyboard shortcuts as hints. On the home, Manager conversation and task-details pages it is the status bar of [TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox) (☐ amended, operator, 2026-11-18/19):

- Left (global): the inbox's bell with its count, `⌥] Next in inbox`, `⌘N New conversation` (renamed from "New Task") and `⌘? All shortcuts` (Ctrl and Alt on Windows and Linux). Alt+[ goes back to the previous inbox item and has no hint.
- Right-aligned (contextual): the context-sensitive hints listed below.
- Every hint is also a button that does what its key does; a hint whose action does not apply is disabled, not hidden. As the page narrows the contextual hints go first, then New conversation, then All shortcuts; the bell and Next in inbox stay.

On the dashboard, as before:

- Left side: Context-sensitive keyboard shortcut hints that change dynamically based on application state (on the three pages above, these are the right-aligned contextual hints):
  - **Task feed focused**: "↑↓ Navigate • Enter Select Task"
  - **New task text area focused**: "Enter Launch Agent(s) • Shift+Enter New Line • Tab Next Field"
  - **Task details route (in addition to context-specific hints)**: "Ctrl+M Message manager" — opens the Manager popup anchored to the Manager avatar's chevron in the breadcrumb. Suppressed while focus is inside an `<input>`, `<textarea>`, or contentEditable region so it never hijacks ordinary typing. Rendered with the same kbd styling as every other shortcut.
  - **Modal/dialog open**: "Esc Cancel • Tab Next • Shift+Tab Previous"
- ☐ Amended (operator, 2026-11-18/19): on the home, Manager conversation and task-details pages the footer is the status bar of [TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox), first in three groups (left the **New Conversation** button, renamed from "New Task", middle the context-sensitive shortcuts, right the inbox group `⌥[ ‹ Prev 🔔 Next › ⌥]`), and since the later 2026-11-19 amendment as described at the top of this section.
- Right side: Clickable "New Task" button styled prominently with integrated keyboard shortcut display (Ctrl+N on Windows/Linux, Cmd+N on macOS)
  - Button has hover cursor (pointer) to indicate it's clickable
  - Keyboard shortcut Ctrl+N / Cmd+N works globally to create new drafts
  - "New Task" appears ONLY once (in the button), not duplicated in the left-side shortcuts
- Footer shortcuts must be modeled as part of application state. The logic that changes this state must be testable in vitest unit tests
- Shortcuts can change even within a single page based on focus state, modal dialogs, or component interactions
- "Agent(s)" in "Launch Agent(s)" adjusts to singular/plural based on number of selected agents

**Footer Token Display**: The keyboard shortcuts footer also shows aggregate token usage:

- **Format**: `↓ {count} total out` (right-aligned in footer)
- **Visibility**: Only shown when total output tokens > 0
- **Color**: Uses muted color to avoid distraction

### Incoming Calls

A call reaches the user in the WebUI as a ring on every open page, opens a call
that continues while the user moves around the app, and ends with a verdict the
user confirms. The calls themselves (the prepared call, the urgent call, the
brief, the read-back, the verdict and the inbox voice mode) are specified in
[Voice-Channel.md](Voice-Channel.md); this section specifies the WebUI's
surfaces for them. The Agent Harbor app shows the same surfaces and adds the
desktop's own
([Agent-Harbor-GUI.md → Incoming Calls](Agent-Harbor-GUI.md#incoming-calls)).
The REST routes are in
[REST-Service/API.md → Voice Input, TTS, and Calls](REST-Service/API.md#voice-input-tts-and-calls).

The surfaces were prototyped on the labs page `/labs/call-demo` (VUC-D1), where
the operator took real calls; the product components replace that page's
components. _Approved 2026-11-27 by ZK (call-demo question 10,
decision 1; the text: call-surfaces question 1)._

### WCALL-REQ1: A call rings as a toast on every page `[status:proposed]`

While a call request or an urgent call rings, every page of every open WebUI
tab of the user shows it as a **ring toast**, top-right below the top bar
([POP-27](Design-System/WebUI/modals-and-popups.md#26-toasts)), above the other
toasts in the stack and never over the top bar, with a 16 px status icon. It
does not auto-dismiss; it ends only when the call is answered, declined,
deferred or turned into text, anywhere, or when its ring times out.

- **An urgent call** shows "Urgent call", its reason in plain words and its
  **Why now** sentence first, then the situation. Its buttons are **Answer**,
  **Decline**, **Later** (a menu: in 15 minutes, in 1 hour, tomorrow morning)
  and **Text me instead**.
- **A call request** shows "Call request", who asks, and the situation in plain
  words with its first question. Its buttons are **Accept**, **Later** (the
  same menu) and **Decline**.
- Both say "Nothing is captured until you answer." Nothing is captured while
  the toast rings.
- **Sound.** One tab per browser plays a ring tone (WCALL-REQ2). Settings →
  Calls → **Ring sound** turns it off. Browsers expose no do-not-disturb state;
  quiet hours are applied before the ring
  ([Voice-Channel.md → How the call reaches the user](Voice-Channel.md#how-the-call-reaches-the-user)).
  Where the browser blocks sound until the page has been used
  ([MDN, Autoplay guide](https://developer.mozilla.org/docs/Web/Media/Guides/Autoplay)),
  the toast says "Sound is off in this tab" and rings silently.
- **The tab title** alternates with "Call: <title>" each second while it rings,
  and is restored when the ring ends. With motion off, or with reduced motion
  under System, the title is not alternated: it reads "Call: <title>" for the
  whole ring.
- **Motion.** The toast's entrance and the call panel's opening follow
  `ui.motion` and `ui.motionSpeed`
  ([Design-System.md → Motion](Design-System/Design-System.md#motion)). Where the platform has an app badge (an
  installed web app, the Agent Harbor app), the ringing call is counted in it
  ([MDN, Badging API](https://developer.mozilla.org/docs/Web/API/Badging_API)).
- **Keyboard.** `⌥⇧A` answers or accepts and `⌥⇧D` declines (Alt on Linux and
  Windows); both work from a focused text field, and the toast shows them.
  They act only while a ring is shown; otherwise the keys reach the page. They
  are matched by the key's `code` (`KeyA`, `KeyD`), so the characters Option+Shift
  types on macOS reach a text field whenever no ring is shown. Both are listed,
  "while a call rings", in Settings → Keyboard Shortcuts
  ([SET-53](Design-System/WebUI/settings.md)) and in the `⌘?` list. When
  no text field has the focus, the focus moves to Answer (Accept); when one
  has, the focus stays there, so the ring never takes keystrokes.
- **Screen readers.** The toast is an `alertdialog`, labelled by its title and
  described by its reason or situation, and is announced once through an
  assertive live region
  ([WAI-ARIA, alertdialog](https://www.w3.org/TR/wai-aria-1.2/#alertdialog)).
- **Timeout.** After `ring_timeout_s` the toast reads "Missed call. It is in
  your inbox" for 5 s and closes; what follows is Voice-Channel.md's (the
  failover chain, then the end of the chain).
- **While in a call**, a call request does not ring: it waits in the inbox. An
  urgent call rings without sound, offering **Hang up and answer**, **Later**,
  **Decline** and **Text me instead**.

### WCALL-REQ2: One ring per user: the first answer stops it everywhere `[status:proposed]`

The hub holds the ring. Every tab, of every browser and the Agent Harbor app,
on every device of the user, subscribes to the hub's ring stream and shows the
rings it lists. The first answer, decline, "Later" or "Text me instead" on any
of them ends the ring on all the others within 1 s
([Notification-Routing.md → Retraction semantics](Notification-Routing.md#retraction-semantics)).
A second answer loses the race and reads "Answered on <surface>", where the
surface is the name of the device and browser that answered (Settings → Calls
→ **This device's name**; by default the browser and the OS, "Firefox on
Linux"). It opens no microphone. A tab that reconnects to the stream gets the
rings that are still ringing, and never shows a ring that has ended.

Within one browser, the tabs agree over a `BroadcastChannel`
([MDN](https://developer.mozilla.org/docs/Web/API/Broadcast_Channel_API)) that
exactly one of them, the one focused last, plays the ring tone and shows the
system notification (WCALL-REQ3). ✓ When that tab closes or stops answering
the others, another takes over within 15 seconds. The product never shows how many tabs are
open: the labs page's "open in N tabs" notice is not carried over.
_Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 4)._

### WCALL-REQ3: The microphone is asked on Answer; notifications from the settings `[status:proposed]`

- **The microphone** is asked for (`getUserMedia`) on the first Answer or
  Accept, from that click or key, and never when a page loads.
  ✓ It is asked for as the call uses it (with echo cancellation), and the call
  captures from that same microphone, so the browser opens it once per call.
  _Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 4)._
  - If it is refused or there is none, the call is not answered. The toast
    reads "The microphone is blocked", keeps **Later** and **Text me
    instead**, and links to how to allow it in this browser.
  - On a page that is not a secure context (plain HTTP to a host other than
    localhost), the browser offers no microphone
    ([MDN, Secure contexts](https://developer.mozilla.org/docs/Web/Security/Secure_Contexts)).
    Answer is disabled there and reads "Calls need HTTPS on this address".
- **System notifications** are asked for only from Settings → Calls → **Notify
  me of calls when this tab is in the background**, by that button, as the
  browsers require. Once granted, a ring while every tab of the browser is
  hidden also raises one system notification. Clicking it focuses the tab with
  the ring.
- **Answer from a notification** (the app's, or an installed web app's push)
  opens `/calls/{id}?answer=1` (WCALL-REQ7). That page counts as the Answer:
  - the notification click is the user's action, so it asks for the microphone
    at once;
  - it answers the ring only once the microphone is granted, so a denied
    microphone or a ring already answered elsewhere leaves the ring as it was,
    and the page says which.

  ☐ _Proposed (2026-12-24, pending approval):_ the page is opened to answer by
  a mark the app itself sets, never by the URL. A URL is something anyone can
  send as a link, and a link must not answer a call for the user: opening
  `/calls/{id}`, with or without `?answer=1`, shows the page, which rings and
  waits for **Answer**.
  - From the app's notification, the mark is the history entry's state, which
    only the app's own script can set
    ([HTML, `history.pushState`](https://html.spec.whatwg.org/multipage/nav-history-apis.html#dom-history-pushstate)).
  - From an installed web app's push (VCP-M5), the app's service worker opens
    or focuses the page and gives it the mark by a message, which only that
    worker can send
    ([MDN, `Client.postMessage`](https://developer.mozilla.org/docs/Web/API/Client/postMessage)).
  - The page clears the mark once it has acted on it, so a reload or Back
    does not answer again.
  - When another device answers while this answer is on its way, the page
    says so, as for a ring answered elsewhere before the page opened.

  Decline, Later and Text me instead act from the notification itself, with no
  window.

### WCALL-REQ4: The call panel, and the call bar that follows the user `[status:proposed]`

Answering opens the **call panel**. It takes the right sidebar's place on
pages that show one (the sidebar's contents stay loaded, and return when the
panel closes or collapses into the call bar), and is an overlay at the right on
pages that don't, including a page whose right sidebar the user hid: opening
the panel does not change the user's sidebar choice. Below the narrow
breakpoint it is `/calls/{id}`'s full-size layout (WCALL-REQ7). It shows:

- the call state, in Voice-Channel.md's states (connecting, listening, you're
  speaking, thinking, speaking, interrupted, reconnecting, ended, error), and
  **Hang up**;
- the microphone state, always visible, and the activation mode
  ([Voice-Activation.md → Activation modes](Voice-Activation.md#activation-modes):
  push-to-talk, hold-to-talk, open microphone), chosen by the user and
  remembered;
- the brief, plain words first, with its identifiers under **Facts**;
- the spoken transcript, kept apart from the assistant's activity: each thing it
  was asked, then its finding, "nothing found" or "failed", with times. The page
  may show the assistant; the call's speech never names it;
- the read-back of each decision and the decisions confirmed so far
  ([Voice-Read-Back.md](Voice-Read-Back.md));
- while the call is prepared, "Preparing the call…", then "Ready";
- per-turn latency, only with Settings → Calls → **Show call timings**.

The call belongs to the app shell, not to the page. Moving to another page of
the app keeps it: the panel collapses into the **call bar**, a row of the app
shell's bottom band (above the status bar; above the session's running-items
line where a page shows one,
[TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox))
with the call's title, its state, the microphone state, the time
since the answer, **Hang up** and a control that reopens the panel. On a touch
device, while a call is live, the call bar stays above the on-screen keyboard
in a compact form, as the rest of the band hides: the call state, the
microphone state as a mute toggle ("Mic on" or "Muted"), the control that
reopens the panel, and **Hang up** last, apart from the toggle so a missed tap
cannot end the call. It sits on the keyboard's top edge and the page scrolls
the field being typed into clear of it
([WUI-PHONE-REQ1](#wui-phone-req1-the-shell-on-a-phone)). The status bar
stays one row. Toasts placed bottom-right (POP-27) sit above the band's top
row. A reload or a closed tab ends the call (`client_closed`); its
record and its verdict are still written.

_WCALL-REQ4's placement on a page with a hidden right sidebar or none: approved 2026-12-02 by ZK
(call-surfaces q6)._
_WCALL-REQ4's compact call bar above the on-screen keyboard, its microphone state a mute
toggle: approved 2026-12-03 by ZK (call-surfaces q7)._

### WCALL-REQ5: After the call, the verdict is reviewed `[status:proposed]`

When a call ends, the panel shows "Writing the verdict…", then the verdict
([Voice-Channel.md → The Prepared Call](Voice-Channel.md#the-prepared-call), "How
it ends"): the question in plain words, the decision, the reasons, the
conditions and follow-ups with who acts, what is still open, and the
assistant's confidence with the turns it cites. A low confidence is shown first.

- **Confirm** hands the decision to the Manager, which relays it to the
  conversation or session that raised the call.
- **Edit** opens the verdict's text; **Confirm** then relays the edited text.
- **Discard** keeps the record and relays nothing.
- A decision the user has delegated shows as "Recorded as decided", without
  Confirm. ☐ With **Undo** for 10 s, before the Manager relays it
  ([Voice-Channel.md → Moving between items](Voice-Channel.md#moving-between-items)).
  _Approved 2026-12-12 by ZK (call-demo's read-back questions)._

A verdict not yet confirmed or discarded is also an inbox item, "A verdict to
confirm", and is listed under its call in the call history (WCALL-REQ7).
Confirming it twice relays it once.

### WCALL-REQ6: "Inbox by voice" turns the inbox voice mode on and off `[status:proposed]`

**Inbox by voice** is a toggle in the header of the bell's dropdown and in the
status bar beside the bell
([TDP-REQ21](WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)).
It is disabled when nothing waits, but only for turning the mode on: while the mode is on it stays
enabled, so it can always end the mode, even after the last item is answered. While on, both
toggles show as pressed (`aria-pressed="true"`), in the on style of the status bar's other
toggles, labelled or titled "Inbox by voice: on", and the bell dropdown's toggle mirrors the
status bar's (_Approved 2026-12-17 by ZK (inbox voice brief event and toggle)._). Turning it on is the answer: the microphone
is asked for then (WCALL-REQ3), and the call opens at "Item 1 of N" with the
item's title
([Voice-Channel.md → The Inbox Voice Mode](Voice-Channel.md#the-inbox-voice-mode)).
The toggle, an end phrase or **Hang up** in the call bar ends the mode at once,
mid-item included. Afterwards, the panel lists each item's verdict to confirm,
all at once or one by one (WCALL-REQ5).

### WCALL-REQ7: The call history, and a page per call `[status:proposed]`

`/calls`, reached from the hamburger menu, lists the user's calls, newest
first: urgent calls apart from call requests, each with its time, its reason or
situation, its outcome (answered, declined, later, text, unanswered), its
duration, its decisions and its verdict's state. An urgent call shows its "was
this urgent?" mark, and asks for it once after the call
([Voice-Channel.md → Records](Voice-Channel.md#records)). A call opens to its
page.

**`/calls/{id}`** is one call's page, where `{id}` is its ring's id (the call
request's or the urgent call's). It follows the call:

- **while it rings:** `IncomingCall`, full size;
- **once answered:** `CallPanel`, full size, which is the call panel's layout on
  a narrow screen;
- **afterwards:** its transcript, its brief and its verdict review.

A push notification, a channel's "Open the call" link and the app's
notification all open this page. Opened on another device than the one in the
call, it shows the call's state and offers no audio.

### WCALL-REQ8: Calls settings `[status:proposed]`

Settings → **Calls**, a tab of its own
([SET-50](Design-System/WebUI/settings.md)), holds: Ring sound; Notify me of calls when this tab is in
the background (WCALL-REQ3); This device's name and its surface (WCALL-REQ2;
[Voice-Channel.md → Surface capabilities](Voice-Channel.md#surface-capabilities));
Large-screen mode (WCALL-REQ9); the inbox voice mode's navigation, its three settings under
one heading: who moves between items, when verdicts are reviewed, and when they are read back
([Voice-Channel.md → Moving between items](Voice-Channel.md#moving-between-items),
`[voice.inbox_mode]`); the activation mode; the TTS engine and voice
([Voice-Channel.md → WebUI And Desktop Voice Surfaces](Voice-Channel.md#webui-and-desktop-voice-surfaces));
Show call timings; and the call settings of `[voice.call]` the user may change
(`accept_call_requests`, `urgent_calls`).

### WCALL-REQ9: A large-screen mode, readable across the room `[status:proposed]`

**Large-screen mode** lays the call out for a screen seen from across a room: a TV, or a monitor.
It is turned on in Settings → Calls → **Large-screen mode** on that device, or by opening a call
page with `?display=large`. A surface in it declares `screen = "large"`
([Voice-Channel.md → Surface capabilities](Voice-Channel.md#surface-capabilities)).

- **The call alone.** Large-screen mode shows the call alone: no top bar, no sidebars and no
  bottom band (the status bar, the running-items line and the call bar; TDP-REQ21). Back from
  the call leaves the mode, unless the device opened the page with `?display=large`.
- **Rings and toasts.** A ring or a toast in large-screen mode is a banner across the top of the
  safe area, in large-screen type. It never covers the decision or the verdict buttons, and it
  never moves the focus: the remote reaches it with Up. POP-27's placement stays as it is in
  every other mode.

- **Type and contrast:**
  - body text at least 32 px and the decision at least 56 px, on a 1920 × 1080 CSS px viewport,
    scaled with the viewport;
  - contrast at least 7:1 ([WCAG 2.2, 1.4.6](https://www.w3.org/TR/WCAG22/#contrast-enhanced)):
    text is drawn only in `--text-primary` on `--surface-*`, and status only with an icon and a
    word. A theme whose primary text is below 7:1 on its surface is replaced, in this mode, by
    its base theme (Neon Cyan or Figma Clean, both above 17:1), since the WebUI has no
    high-contrast themes. The theme test checks 7:1 for each theme's large-screen pair, and
    that each theme under it, and only such a theme, is listed as substituted (none is today);
  - no text over images, and no meaning carried by colour alone.
- **Layout:**
  - one column of at most 40 characters per line;
  - nothing within 5 % of the screen's edges, which a TV may crop;
  - at most three buttons in a row.
- **The call:** the state, the microphone state of the audio surface, the item ("Item 2 of 5:
  <title>"), and the last two spoken turns in large type. The assistant's activity and the
  timings are not shown.
  - ☐ Below them, while the call lasts: **Mute** and **Hang up**, in that order. The focus
    starts on **Mute**, so an OK pressed by mistake on a remote never ends the call. **Mute**
    turns into **Unmute** while the microphone is muted.
  - ☐ On a companion display they act on the call as the audio surface's own do: **Hang up**
    ends the call, and **Mute** mutes the audio surface's microphone, through the hub
    ([REST API → voice calls](REST-Service/API.md)). The microphone state shown is the audio
    surface's, as the hub reports it.
  - _Approved 2026-12-17 by ZK (large-screen Mute and Hang up): the operator chose Hang up and
    Mute, with the focus on Mute._
- **The verdict card** shows, in this order: the decision, largest; the conditions and
  follow-ups, with who acts; the open items; a low confidence, as a line above the decision.
  Below them: **Confirm**, **Change** and **Discard**.
  - **Change** opens the verdict's text with the on-screen keyboard and also accepts a spoken
    correction.
  - A confirm or a discard shows "Done", with **Undo**, for 10 s.
  - "Done" and its Undo, the card's change after a spoken answer, and the ring banner follow
    `ui.motion` and `ui.motionSpeed` ([Design System → Motion](Design-System/Design-System.md#motion)). With motion
    off, the 10 s countdown is shown as text, not as a shrinking bar.
- **The read-back.** The verdict is also read back on the call's audio
  ([Voice-Read-Back.md → What Is Read Back](Voice-Read-Back.md#what-is-read-back)). The first
  answer, spoken or pressed, wins, and the card follows it.
- **As a companion display**
  ([Voice-Channel.md → Surface capabilities](Voice-Channel.md#surface-capabilities)), the page
  shows the call held on another of the user's surfaces, with no audio of its own.
  - **Show on…** in the call panel lists the user's online surfaces that have a screen, and
    sends the call to the one chosen. ✓ The list leaves out the surface carrying the call's audio,
    shows each surface by its label, and says "No other screen is open" when it is empty. It is
    read when **Show on…** opens. Online is as the hub reports it
    ([Voice-Channel.md → Surface capabilities](Voice-Channel.md#surface-capabilities)).
    _Approved 2026-12-12 by ZK (online surfaces)._
    ☐ It also leaves out this browser's own other tabs: they share their surface ids over the
    channel on which they choose the tab that plays the ring tone. Of the rest it lists each label
    once and sends the call to the surface of that label seen most recently. Ringing, answering,
    "Answered on…" and reload are unchanged: each tab is still a surface of its own.
    _Approved 2026-12-27 by the principles council (q-20261223T150431-bee553)._
  - That surface opens `/calls/{id}?display=large` (WCALL-REQ7). ✓ The hub tells it
    on the ring stream, which each page subscribes to as its surface; a page that is not
    open on that surface then misses it, and **Show on…** can be chosen again.
    _Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 5)._
- **Older TV browsers.** Large-screen mode is part of the ordinary WebUI and runs in any current
  browser (a computer or a streaming box on the TV, or a cast tab). For a TV whose built-in
  browser engine is too old for the WebUI's bundle, a **display-only page** shows the call and
  the verdict card with D-pad input only. It is the same call and verdict components, built for
  the oldest supported engine: a legacy build target of the WebUI's bundle, with its transforms
  and polyfills, whose engine is a build setting, not a fixed device. It drops what that engine
  cannot run: audio, live updates beyond polling, and motion. It is not a separately written
  page.
  - ☐ **Its URL is the call's own.** `/calls/{id}?display=large` loads both bundles: the main
    one as a module script and the display-only page as a `nomodule` script
    ([HTML → the `nomodule` attribute](https://html.spec.whatwg.org/multipage/scripting.html#attr-script-nomodule)).
    A browser that runs module scripts ignores the second, and one too old to run them ignores
    the first, so no browser detection is needed. The hub serves both from the same embedded
    WebUI build.
  - ☐ **A TV gets to a call by polling.** The TV keeps open a fixed URL,
    `/display/{surfaceId}`, which declares the surface with `screen = "large"`, says "Waiting
    for a call", and asks the hub every 2 s for a call shown on it
    (`GET /api/v1/voice/surfaces/{surfaceId}/display`). When there is one it opens
    `/calls/{id}?display=large`, and when that call is over it goes back to waiting. So
    **Show on…** reaches a TV the same way it reaches a current browser.
  - ☐ **On the call, it polls too:** the call's events every 2 s, and its verdicts once it has
    ended. Confirm, Change and Discard work as on the companion display.
  - ☐ **The first legacy target is Chromium 47**, the engine of webOS 3–4 and Tizen 3 TVs. It
    is a setting of the WebUI build, so a later target changes the setting, not the page.
    Chromium 47 has no `Proxy`, which cannot be polyfilled
    ([MDN → Proxy, browser compatibility](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Proxy#browser_compatibility)),
    so the components the page shares do not use Solid stores.
  - ☐ **Keys:** the arrows, OK, and the platform's Back key (webOS `keyCode` 461; Tizen 10009,
    [Samsung → Remote control](https://developer.samsung.com/smarttv/develop/guides/user-interaction/remote-control.html)),
    as WCALL-REQ10 sets out.
  - _Approved 2026-12-17 by ZK (old-TV display page): the operator chose the same URL,
    polling, and the webOS 3–4 / Tizen 3 era (Chromium 47) as the first target._

### WCALL-REQ10: Every call surface works by keyboard and D-pad; the pointer is optional `[status:proposed]`

Everything on the call surfaces works from a keyboard or a TV remote's D-pad alone: the ring, the
call panel and bar, the verdict review and card, the inbox voice mode and the calls settings, in
large-screen mode and in every other mode. Pointer and touch work too, but no action depends on
them, on hover, on a drag or on a double click.

- **Focus.**
  - It moves in reading order: Tab and Shift+Tab, and the arrow keys between the controls of a
    group and across groups, to the nearest control in that direction.
  - Spatial arrow-key movement applies when the focused control does not use the arrows
    itself. In a text field, a slider, a select, or a composite widget (a radio group, a
    listbox, a grid), the arrows keep their role, and Back, or Tab, leaves the control. In
    large-screen mode and on the display-only page it is always on; on other pages it is
    limited to the call panel, the call bar and the verdict review.
  - The focus is always visible: the Design System's focus ring (`--border-active`, at least
    3:1; [Design System → Focus States](Design-System/Design-System.md#focus-states)), whose width is a token: 3 px normally, 6 px
    in large-screen mode ([WCAG 2.2, 2.4.7](https://www.w3.org/TR/WCAG22/#focus-visible),
    [2.4.13](https://www.w3.org/TR/WCAG22/#focus-appearance)). A wider ring for the whole
    WebUI, if wanted, changes the token, not the call surfaces.
  - Focus is never trapped. In large-screen mode and on the display-only page, the page always
    has a focused control.
- **Keys:**
  - OK or Enter activates the focused control.
  - **Back** goes back one level: it closes an open editor, then the panel. The Back key is
    Escape, a remote's Back key, or the browser's back. For example, webOS reports a remote's
    Back as `keyCode` 461 and its arrows and OK as 37–40 and 13
    ([LG, Magic Remote](https://webostv.developer.lge.com/develop/guides/magic-remote)).
  - Back never hangs up and never confirms.
  - The inbox voice mode's next and back are the on-screen **Next** and **Back to item**
    buttons, which the D-pad reaches, and Page Down/Up on a keyboard
    ([Voice-Channel.md → Moving between items](Voice-Channel.md#moving-between-items)).
  - A remote's channel keys are not used: TV platforms do not reliably give them to web apps
    (for example webOS; LG, Magic Remote).
- **Where focus starts.**
  - On a verdict card it starts on **Confirm**, so OK confirms, with Undo for 10 s.
  - ☐ On a large-screen call it starts on **Mute**, never on **Hang up** (WCALL-REQ9).
    _Approved 2026-12-17 by ZK (large-screen Mute and Hang up)._
  - On a ring it starts on Answer (Accept), unless a text field has the focus (WCALL-REQ1). A
    key press that began before the focus moved, or within 500 ms of the move, does not
    activate Answer.
- **The pointer.** A remote's pointer moves the focus to what it points at, and a click is OK on
  it. Nothing appears only on hover. Where a platform hides the pointer on the first arrow key
  and shows it again on a gesture (for example webOS's 5-way mode and `cursorStateChange`), the
  page keeps a focused control in either mode.

_WCALL-REQ9, WCALL-REQ10 and WCALL-REQ8's additions: approved 2026-11-30 by ZK
(call-surfaces q4); ux-home@agent-upgrades agreed 2026-11-30, with changes. ux-home's changes:
approved 2026-11-30 by ZK (call-surfaces q5)._

### WCALL-REQ11: Voice endpoints are paired and managed in Settings `[status:proposed]`

☐ _Approved 2026-12-27 by ZK (tui answer):_ Settings → **Voice endpoints**, a tab of its own next
to Calls, is the trusted-device screen of
[Voice-Apps.md → Pairing and signed requests](Voice-Apps.md#pairing-and-signed-requests), step 4.
It is shown only where the hub serves the endpoint routes (a self-hosted hub, never a hosted one).
It has a button and two lists:

- **Add a device** shows the hub link a device needs before it pairs
  ([Voice-Apps.md → Pairing and signed requests](Voice-Apps.md#pairing-and-signed-requests), "The
  hub's certificate"; `GET /api/v1/voice/endpoints/hub-link`), as text to copy: one link per address
  the hub's certificate names, and the person picks the one the device can reach. With one address
  there is no choice. With none, it says that the hub needs https first.

- **Waiting to pair.** Each pairing the hub has waiting
  (`GET /api/v1/voice/endpoints/pairings`), with its device name, what its surface has (screen,
  microphone, speaker) and the minutes left before it expires. The list is read again every 5 s
  while the tab is open, so a device that has just asked appears without a reload. Each row has a
  field for the **6-digit code** the device shows or reads out, a **room** field that suggests the
  rooms already used, **Pair**, and **Cancel** (`DELETE …/pairings/{pairingId}`). The screen never
  shows a code: the hub does not return one, and the person reads it from the device.
  - A matching code pairs the device (`POST …/pairings/{pairingId}/confirm`); it leaves the first
    list and appears in the second.
  - A wrong code says so and that three wrong codes cancel the pairing; the third says the pairing
    was cancelled and that the device must ask again.
  - A pairing that expired or was cancelled meanwhile says that the device must ask again, and
    leaves the list.
- **Paired endpoints.** The registry (`GET /api/v1/voice/endpoints`): device name, room, surface,
  when it was paired and when it was last seen. The room can be changed in place
  (`PATCH …/endpoints/{endpointId}`). **Unpair** (`DELETE …/endpoints/{endpointId}`) asks first,
  since the device stops working at once and must be paired again to come back.

Every control works by keyboard (WCALL-REQ10). An empty first list says to give the device the link
from **Add a device**, then to start pairing on it.

### Real-Time Behavior

#### SSE Event Stream

- Use SSE to subscribe to `/api/v1/sessions/{id}/events` for status/log updates.
- Reconnect with exponential backoff; buffer events during network blips.
- Server sends **one event at a time** to allow smooth UI updates

#### Task Card Live Activity Display

Active task cards display the **most recent 3 activity rows** in a fixed-height section:

**Row Display Rules:**

- **Fixed height rows**: Each row has a fixed height to prevent UI "dancing" as content updates
- **Scrolling effect**: New events cause rows to scroll upward visually (newest at bottom)
- **Always 3 rows visible**: Shows the 3 most recent activity items at all times

**Event Types:**

1. **Thinking Event** (`thought` property):
   - Format: `"Thoughts: {thought text}"`
   - Behavior: Scrolls existing rows up, appears as new bottom row
   - Example: `{sessionId: "...", thought: "Analyzing the codebase structure", ts: "..."}`

2. **Tool Use Start** (`tool_name` property):
   - Format: `"Tool usage: {tool_name}"`
   - Behavior: Scrolls existing rows up, appears as new bottom row
   - Example: `{sessionId: "...", tool_name: "search_codebase", tool_args: {...}, ts: "..."}`

3. **Tool Last Line** (`tool_name` + `last_line` properties):
   - Format: `"  {last_line}"` (indented, showing command output)
   - **Special behavior**: Updates the existing tool row IN PLACE without scrolling
   - Does NOT create a new row - modifies the current tool execution row
   - Example: `{sessionId: "...", tool_name: "search_codebase", last_line: "Found 42 matches in 12 files", ts: "..."}`

4. **Tool Complete** (`tool_name` + `tool_output` + `tool_status` properties):
   - Format: `"Tool usage: {tool_name}: {tool_output}"` (single line with status indicator)
   - Behavior: Sent immediately after last `last_line` event
   - The last_line row is removed and replaced by this completion row
   - May scroll up if followed by a new event
   - Example: `{sessionId: "...", tool_name: "search_codebase", tool_output: "Found 3 matches", tool_status: "success", ts: "..."}`

5. **File Edit Event** (`file_path` property):
   - Format: `"File edits: {file_path} (+{lines_added} -{lines_removed})"`
   - Behavior: Scrolls existing rows up, appears as new bottom row
   - Example: `{sessionId: "...", file_path: "src/main.rs", lines_added: 5, lines_removed: 2, ts: "..."}`

6. **File Read Event** (`file_path` + optional `start_line`/`end_line` properties):
   - Format: `"Read: {file_path}"` or `"Read: {file_path} (lines {start}-{end})"`
   - Behavior: Scrolls existing rows up, appears as new bottom row
   - Example: `{sessionId: "...", file_path: "src/main.rs", start_line: 50, end_line: 100, ts: "..."}`

7. **Status Update** (`status` property):
   - Updates card header status (not shown in activity rows)
   - Example: `{sessionId: "...", status: "running", ts: "..."}`

8. **User Input Event** (`content` + `input_type` properties):
   - Format: `"YOU: {content}"` or `"{user_name}: {content}"`
   - Behavior: Scrolls existing rows up, appears as new bottom row with primary accent
   - Example: `{sessionId: "...", content: "Please add error handling", input_type: "text", user_name: "Alice", ts: "..."}`

9. **Plan Update Event** (`entries` + `is_update` properties):
   - Format: `"Plan: {n} items"` or compact list of entries
   - Behavior: Scrolls existing rows up, shows plan status with entry count
   - Example: `{sessionId: "...", entries: [{content: "Implement login", status: "in_progress"}, ...], is_update: true, ts: "..."}`

10. **Turn Complete Event** (`stop_reason` + `input_tokens` + `output_tokens` properties):
    - Emitted when the LLM finishes responding to a prompt
    - `stop_reason`: Why the LLM stopped generating (e.g., "end_turn", "tool_use", "max_tokens")
    - `input_tokens`, `output_tokens`: Token counts from the LLM API response for this turn
    - Format: `"Turn complete: {stop_reason} ({input_tokens}/{output_tokens} tokens)"`
    - Behavior: Updates turn metrics tracking, optionally shows as status indicator
    - Example: `{sessionId: "...", stop_reason: "end_turn", input_tokens: 1200, output_tokens: 450, ts: "..."}`

11. **Tool Result with Pipeline Details** (`exit_code` + `output_metrics` + `pipeline_stages` properties):
    - Enhanced tool result event with detailed execution metrics
    - `exit_code`: Primary exit code (0 for success, non-zero for failure)
    - `output_metrics`: `{bytes, lines, tokens, stderr_bytes}` - detailed output size tracking
    - `pipeline_stages`: Array of `{command, exit_code, output_bytes, skipped}` for multi-stage pipelines
    - Example: `{sessionId: "...", tool_name: "Bash", exit_code: 0, output_metrics: {bytes: 1024, lines: 50, tokens: 200, stderr_bytes: 0}, pipeline_stages: [{command: "cat file.txt", exit_code: 0, output_bytes: 500, skipped: false}, {command: "grep pattern", exit_code: 0, output_bytes: 1024, skipped: false}], ts: "..."}`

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

- Maximum 3 rows displayed at all times
- Fixed row height (no dynamic height based on content)
- Smooth scroll-up animation when new events arrive (except last_line)
- Text truncation with ellipsis if content exceeds row width
- Visual distinction between different event types (icons, indentation)

#### Mock Server Simulation

- Development mock server generates realistic SSE streams for active sessions (minimum 2 active sessions with continuous event streams)
- Events sent one at a time with appropriate delays to simulate real agent activity
- Mix of thinking, tool execution (with last_line updates), and file edit events

### IDE Launch Integration

- Call `POST /api/v1/sessions/{id}/open/ide` and display returned commands.
- Provide copy-to-clipboard and "Try locally" hints.

TODO: This has to be re-thought. How does it work in [Local-Mode](Local-Mode.md)? How does it work with a [Remote Server](Remote-Mode.md)? VS Code and Cursor have remote mode, accessible over the web, but we need to create a secure tunnel for this.

### Empty States and Errors

- Helpful guidance for no sessions, no hosts, or missing permissions.
- Problem+JSON errors rendered with field-level highlights.

### Accessibility and i18n

- WCAG AA color contrast; keyboard navigation; ARIA landmarks.
- Strings externalized for localization and layouts right-to-left ready, as
  [Localization.md](Localization.md) specifies (L10N-REQ1; runtime in
  [§ WebUI](Localization.md#webui), right to left in
  [§ Right-to-left layouts](Localization.md#right-to-left-layouts)).
- **Keyboard navigation**: Full keyboard control of timeline and dialogs
- **Screen reader support**: ARIA labels for activity cards and controls
- **Focus management**: Logical focus order through components
- **High contrast**: Activity card types distinguishable without color alone
- **Reduced motion**: Option to disable timeline animations

### Telemetry and Audit

- Client events (navigation/actions) batched and sent to server metrics endpoint.
- Audit trail ties UI actions to user identity and session ids.

### User Experience Enhancements

#### Toast Notifications for Errors

- **Global Error Handling**: Non-critical API errors (e.g., failed session operations) display as temporary toast notifications instead of console logs or modal dialogs
- **Non-Intrusive Design**: Toasts appear in top-right corner, auto-dismiss after 5 seconds, don't interrupt user workflow
- **Contextual Messages**: Error messages are user-friendly and actionable (e.g., "Failed to stop session, please try again")
- **Accessibility**: Toasts are announced to screen readers via ARIA live regions
- **Consistent Styling**: Error toasts use red background, success toasts use green, info toasts use blue

#### Optimistic UI for Draft Auto-Save

- **Visual Save Indicators**: Draft textareas show real-time save status in the lower right corner
- **Status States**: "Unsaved" (gray), "Saving..." (orange), "Saved" (green), "Error" (red)
- **Request Tracking**: Each save attempt is assigned a unique request ID to track validity
- **Request Invalidation**: When user types while a save request is pending, that request becomes "invalidated"
- **Status Algorithm**:
  - **Unsaved**: User has typed but no save request is in flight OR current in-flight request is invalidated
  - **Saving...**: There is a valid (non-invalidated) save request currently in flight
  - **Saved**: No pending changes AND most recent save request completed successfully
  - **Error**: Most recent save request failed and no new typing has occurred
- **Save Timing**: Save requests are sent only after 500ms of continuous inactivity
- **Concurrent Typing Protection**: Ongoing typing invalidates previous save requests, preventing text truncation
- **Server Response Handling**: Save confirmations for invalidated requests are ignored if newer changes exist
- **Server Refresh Ordering**: A draft published by a refresh (`GET /api/v1/drafts`, `GET /api/v1/drafts/{id}`) replaces the local prompt only while there are no unsaved or in-flight edits, and only when its `updatedAt` is not older than that of the newest server draft the client has already accepted, from a save response (`PUT` returns the updated draft) or an earlier refresh. A refresh answered before a save completed therefore never overwrites the saved prompt, however late it arrives
- **Integrated Positioning**: Indicators overlay the textarea corner without affecting layout

### Performance Targets

- TTI < 2s on 3G Fast; live log latency < 300ms; lists virtualized beyond 200 rows.

### API Integration

#### New Endpoints Required

| Endpoint                                    | Method | Purpose                                                                                                 |
| ------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------- |
| `/api/v1/tasks/{id}/sessions`               | GET    | List sessions for a task                                                                                |
| `/api/v1/tasks/{id}/feedback`               | GET    | List pending feedback                                                                                   |
| `/api/v1/tasks/{id}/feedback`               | POST   | Create feedback request                                                                                 |
| `/api/v1/tasks/{id}/feedback/{fid}`         | GET    | Get feedback details                                                                                    |
| `/api/v1/tasks/{id}/feedback/{fid}/respond` | POST   | Submit response                                                                                         |
| `/api/v1/tasks/{id}/feedback/{fid}/`        | GET    | Serve feedback HTML content                                                                             |
| `/api/v1/repos/{id}/branches`               | GET    | Branch autocomplete                                                                                     |
| `/api/v1/tasks/{id}/review-record`          | GET    | ☐ Review sidebar: spec changes, tests, implementation details, code ([Review sidebar](#review-sidebar)) |
| `/api/v1/sessions/{id}/status`              | GET    | ☐ Structured session status ([CLI/session.md](CLI/session.md#ah-session-status))                        |
| `/api/v1/managers`                          | GET    | ☐ Live manager sessions for the [managers strip](#managers-strip)                                       |
| `/api/v1/voice/rings`                       | GET    | ☐ The ringing call requests and urgent calls ([Incoming Calls](#incoming-calls))                        |
| `/api/v1/voice/rings/events`                | GET    | ☐ SSE: a ring starts or ends (WCALL-REQ2)                                                               |
| `/api/v1/voice/calls/{id}/events`           | GET    | ☐ SSE: the call's state, transcript, assistant activity, read-backs, decisions and verdicts             |
| `/api/v1/voice/calls/{id}/media`            | GET    | ☐ WebSocket: the call's audio (WCALL-REQ4)                                                              |
| `/api/v1/voice/calls/{id}/verdicts/{n}`     | POST   | ☐ Confirm or discard a verdict (WCALL-REQ5)                                                             |
| `/api/v1/voice/inbox-mode`                  | POST   | ☐ Start the inbox voice mode; `DELETE` ends it (WCALL-REQ6)                                             |
| `/api/v1/voice/call-records`                | GET    | ☐ The call history and each call's page, `/calls/{id}` (WCALL-REQ7)                                     |

#### SSE Events

| Event                | Payload          | Trigger               |
| -------------------- | ---------------- | --------------------- |
| `session_created`    | Session details  | New session spawned   |
| `session_completed`  | Final status     | Session finished      |
| `feedback_requested` | Feedback details | Agent requests input  |
| `feedback_responded` | Response summary | User submits response |
| `llm_request`        | LLM call details | LLM API call captured |

#### LLM Request Viewer

When request capturing is enabled (`--capture-all-llm-requests`), the Task
Details activity feed shows LLM API requests made by the agent. Requests are
classified as:

- **Session-tied**: Part of the conversation flow (contains tool results,
  matches the main system prompt, high message count). These are the requests
  that directly produce session file entries.
- **Auxiliary**: One-off requests the agent makes for internal purposes
  (summarization, context compression, title generation, deciding how to
  process a message). These do NOT produce session file entries.

**Display rules**:

- Session-tied requests render as normal activity cards with model, token
  counts, response summary, and tool-call indicators.
- Auxiliary requests render as a **single compact inline row** (not a full
  card) showing only the model name and token count. This minimizes visual
  noise in the activity feed.
- Clicking an auxiliary request opens a **detail modal** showing the full
  request: model, message count, token breakdown (input/output), whether
  tool calls were present, and the complete response summary.
- The user can toggle auxiliary request visibility with a filter control.

**SSE event**: `llm_request` with fields `model`, `messageCount`,
`responseSummary`, `hasToolCalls`, `inputTokens`, `outputTokens`,
`isSessionTied`, `timestamp`.

#### Sub-Agent Activity Navigation

The Task Details activity feed supports drilling into sub-agent activity:

- By default, the timeline shows the **top-level agent's** activity. Events
  from sub-agents appear as summary cards (SubAgentActivityCard) showing
  the sub-agent ID and a brief description.
- Each SubAgentActivityCard has a **"View sub-agent activity"** button.
  Clicking it switches the timeline to show that sub-agent's events.
- A **breadcrumb bar** at the top of the timeline shows the navigation
  path: `Top-level Agent > Sub-Agent-1 > Sub-Agent-1a`. Clicking any
  breadcrumb navigates back to that level.
- Sub-agents can run **in parallel**. The parent timeline shows all active
  sub-agent cards in chronological order. Each can be drilled into
  independently.
- The SSE event model supports this via the recursive `SubAgent` event
  wrapper: sub-agent events are nested inside a `SubAgent` envelope that
  carries `subAgentId` and `parentSessionId`.

### Tech Notes (non-binding)

- SPA built with SolidJS + SolidStart + TypeScript + Tailwind CSS, SSE for events, OpenAPI client for REST.
- **TOM Select Integration**: Use [TOM Select](https://tom-select.js.org/) JavaScript library for repository, branch, and model selector widgets with fuzzy search
- **Proxy-Based Architecture**: The SSR server acts as the single entry point for all requests (HTML, CSS, JS, and API calls). The SSR server proxies all `/api/v1/*` requests to the API server (server). This architecture enables the SSR server to implement user access policies and security controls before forwarding requests to the underlying API.
- **API Server Integration**: The API server (same code path as `ah server`) runs either as a subprocess or sidecar process, communicating with the SSR server via HTTP or stdin/stdout for subprocess mode. The `ah webui` command starts both the SSR server and the server in-process.

#### Progressive Enhancement and Server-Side Rendering

**CRITICAL REQUIREMENT: The WebUI MUST function completely without JavaScript enabled.**

- **Server-Side Rendering (SSR)**: The SSR server fetches ALL data from the API server during initial page generation and renders a fully-populated HTML page. This includes:
  - Complete session list (all task cards with full details)
  - All draft tasks
  - Agent lists, runtime options, and all configuration data
  - **Zero reliance on client-side hydration for content** - the HTML must be complete and functional before any JavaScript executes

- **Progressive Enhancement Philosophy**:
  - **Base experience (no JavaScript)**: Users can view all sessions, drafts, and task details. All content is visible in the initial HTML.
  - **Enhanced experience (JavaScript enabled)**: SolidJS hydration adds interactivity:
    - SPA-like navigation with instant page transitions (fetch JSON, update DOM)
    - Live SSE streaming for active session updates
    - TOM Select fuzzy-search widgets for repository/branch/model selection
    - Keyboard shortcuts and arrow key navigation
    - Optimistic UI updates for pause/stop/resume actions
    - Auto-save for draft tasks
  - **JavaScript is for UX enhancement, NOT for content rendering**

- **Implementation Requirements**:
  - Components receive initial data as props from SSR route loaders (using `createAsync` in route definitions)
  - Components render synchronously from props during SSR - no async data fetching in component lifecycle
  - Client-side `createResource` is used ONLY for post-hydration interactions (filtering, refreshing, polling)
  - SSR server uses the same proxy mechanism for data fetching as the client uses for API calls
  - Test suite MUST verify that SSR HTML contains all expected content before any JavaScript executes

- State normalized by session id; optimistic UI for pause/stop/resume.
- **Development Data**: Mock server returns 5 sessions (3 completed, 2 active) with continuous SSE event streams for active sessions

### Credentials & Sessions Page (`/portal/credentials`)

> **Full specification**: [Credential-Automation.md](Credential-Automation.md).
> Implemented by the `CredentialsManager` component (Credential-Automation M13).

The unified surface for managing agent authentication. It consumes ONLY the
metadata-only M12 local-credentials REST views (`CredentialHealthView` /
`CredentialFactorView` / `CredentialBrowserSessionView`) through the rest-client:
a token, cookie value, seed, or one-time code is **never** fetched or rendered
(the never-render-secret invariant, enforced structurally in the viewmodel's
`toCredentialRenderModel` projection — see [credentials-vm.ts](../webui/shared/src/viewmodel/credentials-vm.ts)).

**Tabs:**

- **Status** (default) — a **per-executor status matrix**, one section per agent
  (`groupCredentialsByAgent`). Each credential card carries a header (agent,
  account, credential-kind tag) with the credential-level actions
  **Verify / Refresh now / Rotate / Share / Delete**, an optional **planner
  recommendation** banner (derived from the worst lineage's refresh urgency —
  re-login / rotate / reset), an optional **reset recommendation** with a
  **Use reset** action (provider-gated usage-meter clear), and a per-executor
  table with **Executor / Urgency / Health / Expiry / Last refresh** columns plus
  a per-lineage **Refresh** action. Urgency and expiry are rendered as semantic
  severities (`ok` / `info` / `warn` / `critical`), never raw colors from the API.
- **2FA Factors** — per-credential enrolled factors (kind + autonomy level only)
  with an enroll form (**TOTP / passkey / email** × autonomy level). A seed or
  one-time code is never displayed or accepted; the daemon holds the factor
  material.
- **Browser Sessions** — absorbs the former Browser Profile Manager (below). Per
  credential it shows the captured session's **migratability / origins / cookie
  count** (counts only, never cookie names or values) and offers
  **Capture / Migrate / Re-login** (Migrate is disabled for a device-bound
  session).

**API Endpoints** (M12; owner-scoped to the authenticated `(tenant, user)`
principal, metadata-only on every path):

- `GET /api/v1/credentials` — per-executor health/urgency/expiry for every
  owned credential
- `GET /api/v1/credentials/:id` — one credential's health/metadata
- `POST /api/v1/credentials/:id/verify` — probe live health
- `POST /api/v1/credentials/:id/refresh[?executor=…]` — re-run the login flow
  (optionally for one executor's lineage) and return updated telemetry/urgency
- `DELETE /api/v1/credentials/:id` — remove a credential
- `GET/POST /api/v1/credentials/:id/2fa`, `DELETE …/2fa/:factorId` — 2FA factors
- `GET/POST /api/v1/credentials/:id/browser-session` — captured browser session
- `POST /api/v1/credentials/:id/reset` — clear a provider-side usage meter
  (refused with `400` when the provider has no reset)

**Add-account enrollment step** (M13/M17; design in
[Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md) § 1.5.2).
When a sign-in completes and its request recorded a hard-credential enrollment (passkey,
authenticator code, email channel, long-lived token), the page shows an enrollment panel
(`data-testid=enrollment-step`): one row per requested credential with its state
(`Waiting` / `Set up` / `Failed - run the command again`, `data-status` =
`pending` / `established` / `failed`) and the exact command `ah credentials enroll --request <id>`
with a copy button. The ceremonies are run by that command on the computer holding the account's
browser profile and vault, in a window the developer watches; the page never starts them. It polls
`GET /api/v1/login-requests/:id/enrollment` (metadata only: factor kinds and states) every two
seconds while pending and shows no seed, code, key, token, credential id or mailbox address. The
command is shown only if it has exactly the `ah credentials enroll --request <id>` shape
([enrollment-vm.ts](../webui/shared/src/viewmodel/enrollment-vm.ts)).

### Account Limits Page (`/portal/account-limits`)

> **Full specification**: [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)
> § WebUI dashboard. Implemented by the `AccountLimitsDashboard` component over
> the framework-free view model
> [account-limits-vm.ts](../webui/shared/src/viewmodel/account-limits-vm.ts)
> (Account-Limits-Dashboard AL5, AL11b, AL28). Nav label: **Account limits**.

A dense table with one row per account of the credential registry, and behind
each row a detail with every usage-limit window the account's provider enforces
and the account's credential expiry. It is not a tab of the Credentials page,
and it is unrelated to `/portal/usage` (Agent Harbor's own billing usage).

- **Order and filters (AL28).** A **Sort** control orders the accounts. The
  default is **5h underutilization**: the accounts whose rolling 5-hour limit
  is used most slowly compared with linear pacing first, then the accounts with
  no 5-hour reading, then the depleted ones
  ([Account-Limits-Dashboard.md § Pacing and the underutilization score](Account-Limits-Dashboard.md#pacing-and-the-underutilization-score)).
  The other orders are nearest reset, alphabetical, account age (oldest first),
  soonest available (the four-group availability order: available now and
  fresh, lowest peak usage first; available now but stale; available at a
  known time, earliest first; unknown) and by provider, the only order that
  groups the accounts, one table per limit provider. The "Account", "5h limit"
  and "Resets in" column headers select their orders too. The choice is kept
  in the browser (`localStorage`). Filters by provider and by state
  (available, limited, signed out, stale).
- **Dense table (AL28).** One compact row per account
  ([Account-Limits-Dashboard.md § WebUI dashboard](Account-Limits-Dashboard.md#webui-dashboard),
  "Dense table"): the account with its provider icon (a monogram badge named
  by the provider, AL44), agent and plan; a 5-hour and a weekly bar, each with
  an ideal-burn marker at the elapsed share of the window (green under it,
  amber over it, red and full when depleted) and, from AL44, no printed
  percentage (the share is in the meter's accessible value and the row
  detail) but the window's ETA to its limit under it ("limit in ~1h40m", "ok
  until reset"); the compact times to the resets; the **Resets** column (the
  bankable resets, named "Bankable" before AL44; a greyed dash for a provider
  without them, a plain dash for a count not observed yet); and the
  freshness, age and source of the newest reading, "Refreshing…" while a
  refresh runs, or why "Refresh all" did not refresh the account. Times are
  relative, with a friendly local time on hover ("Thu 15:00"). The least important columns collapse
  first on narrow screens. The account's name opens its **row detail**, one at
  a time (`aria-expanded`, Enter or Space), which holds everything below.
- **One adaptive layout (AL44 addendum, operator principle of 2026-11-02).**
  The dense table is the page's only layout, in every data state: the hub's
  view, the local fallback copy, a device without a hub, a daemon that sends
  no `view`, fresh, stale or rolled-over readings, an account with no
  reading yet, an empty list, every account filtered out, loading, an
  unreadable list, an older server that omits the newer fields, a single
  account and a narrow screen. Only the view line or banner, the cells and
  a placeholder row in the table's body (under the same column headers)
  change; there is no card list, separate empty page or loading page
  ([Account-Limits-Dashboard.md § One adaptive layout](Account-Limits-Dashboard.md#one-adaptive-layout-operator-principle-2026-11-02),
  which holds the state matrix). The `ah tui` limits page and the
  `ah account-limits` table follow the same rule.
- **Meters.** One per window (5-hour, weekly, scoped windows such as
  `Weekly · opus`, …): label, percent bar (`role="meter"`), used/limit when the
  provider gives counts, and a reset countdown that ticks every second against
  the server's clock, re-based on every list and SSE event. The bar is colored by
  status (ok, warning, limited, unknown) and the percentage is always written
  beside it. A **held** window reads "limited until 14:05 (in 22m)". A
  **rolled-over** window (its reset passed since it was last read) shows its
  reset only: the dense table's cell reads "reset at 14:05" (named "5h limit
  reset at 14:05; not read since"), with no bar, marker, share or ETA, and the
  row detail "reset 14:05 — not observed since" with no share and no meter
  (Account-Limits-Dashboard.md § Staleness and presumed resets, AL51); the page
  applies that transition itself when a reset passes while it is open. The
  account's availability and the orders still read the window as freshly reset. A **credits** window shows its balance
  (`50.00 credits`, `12.50 USD`, `unlimited`), never a percentage.
- **Availability badge.** "Available now", "Available now (stale)",
  "Available in 22m", or "Unknown (signed out / no observations yet / …)".
- **Provenance.** The newest observation's source (proxy, provider API,
  browser, agent output, legacy import), its age, a fresh/stale badge and the
  observing device. Collector problems show as notes ("Backoff until 14:20
  (provider throttled)", "Collector needs update (drift)").
- **Credential.** The newest device's signed-in state, credential kind, plan
  tier, last verification, and expiry rows (access token, refresh token — "not
  stated" for a rotating token without one — issued token, browser session),
  each with the Credentials page's `expirySeverity`. Enrolled factors (kind and
  label only). Other devices collapse behind "N more devices". Until AL6
  derives credential facts, most accounts show "Credential expiry not recorded
  yet".
- **States.** "No limit source" for a provider that exposes no limits (a state,
  not an error); "No limit observed yet" for an account nothing has observed.
- **Refresh (AL11b).** Each row detail with a limit source has a **Refresh** button
  (`POST /api/v1/account-limits/{account_id}/refresh`) and the toolbar a
  **Refresh all** (`POST /api/v1/account-limits/refresh`); both send
  `X-AH-Requested-With: webui`, which the daemon requires before it accepts the
  session cookie on these POSTs. The button reads "Refreshing…" from the
  request to `refresh_finished` (also for a refresh the CLI or another window
  started), then a line under it says how it went in plain words ("Refreshed
  from the provider API (5 windows)", "No refresh source yet for this
  account"). A `409` gives the reason and, for a backoff or the per-host cap,
  the time it ends ("Backing off until 14:32"), and the button waits until
  then. The line is a polite live region and the button is `aria-disabled`, so
  it keeps keyboard focus.
- **Live updates.** The page reads `GET /api/v1/account-limits`, then
  subscribes to `GET /api/v1/account-limits/events` and applies
  `window_updated` / `credentials_updated` in place (an event for an account the
  list does not hold re-reads the list). While the stream is unavailable it
  re-reads the list every 60 s. A header indicator reads "Live" or "Updating
  every 60 s". From AL26 every refresh (the daemon's staleness-triggered
  ones included) marks its card "Refreshing… (started 4s ago)" from
  `refresh_started` to `refresh_finished`, and `refresh_recorded` updates the
  card's line naming the path that served the last refresh and, when it fell
  back, what the paths before it answered ("Last refresh 2m ago via browser,
  after provider API: error (status_5xx)"). The page never asks for a refresh
  on its own (Account-Limits-Dashboard.md § "The fallback chain of an active
  refresh", "The WebUI refreshes live").
- ☐ **Refresh on view (AL53, planned).** Once the table is drawn, the page asks
  its daemon to refresh the rows with no reading, a rolled-over window or a
  stale one (`POST /api/v1/account-limits/refresh:view`, trigger `view`, under
  the unattended bounds), and each row turns "queued", "Refreshing…" and then
  to its reading on its own; nothing waits for it, and the hub's own WebUI
  sends nothing after its `503`. This replaces "never asks for a refresh on
  its own" for page opens only
  ([Account-Limits-Dashboard.md § Refresh on view](Account-Limits-Dashboard.md#refresh-on-view-al53-planned)).
- ☐ **Numeric usage (AL54, planned).** The 5-hour and weekly cells print the
  share (`42%`) in the severity colour of the shared thresholds (green below
  75 %, amber from 75 %, red from 90 % and when limited), with light-theme
  text tokens that meet 4.5:1, followed by the pace word (`42% under`). No
  bar is drawn, in the table or the row detail, and there is no toggle (Open Question 28 is open); the pace stays in the word, the ETA and the hover
  text. It supersedes AL44's bars and its "no printed percentage"
  ([Account-Limits-Dashboard.md § Numeric usage coloured by severity](Account-Limits-Dashboard.md#numeric-usage-coloured-by-severity-al54-planned)).
- ☐ **Dead accounts (AL55, planned).** Retired accounts and logins expired or
  signed out for 7 days leave the main table for a collapsed "Dead accounts
  (N)" group, with a "Dead" state filter and a "Show dead accounts" toggle.
  On the hub's fleet view a retired copy cannot be told apart yet, and
  entries that no device holds stay listed; holders and a "Forget" button
  are AL55-hub, blocked until the operator assigns its owner
  ([Account-Limits-Dashboard.md § Dead accounts](Account-Limits-Dashboard.md#dead-accounts-al55-planned)).
- ☐ **Fleet view from the hub (AL41).** The page's reads return the hub's
  fleet view through the daemon's relay, and a header line or warning
  banner says where the data comes from, including when it is the local
  fallback copy ([Account-Limits-Dashboard.md § Hub as the source of truth](Account-Limits-Dashboard.md#hub-as-the-source-of-truth)).
- **Sign-in notice.** The endpoint is an SDS5 data endpoint: a WebUI that has
  not signed in (`401 data-auth-required`) shows "Sign in to see your account
  limits" naming `ah webui --open`, never an empty list. ☐ Proposed change
  ([Sign-in Gate](#sign-in-gate-and-unauthenticated-behavior)): an
  unauthenticated session never reaches this page. The server redirects it to
  sign-in, and a session that ends while the page is open clears the page and
  goes to sign-in, so this in-page notice is removed. The Electron app's GUI
  window sends its `AhUiToken` to `/api/v1/account-limits*`
  (`electron-app/src/main/daemon-ui-token.ts`).
- **Never a secret.** The rows render only the view model's whitelist
  projection (`toAccountCardModel`), so a token, cookie or seed field on a
  response cannot reach the DOM.

### Browser Profile Manager

> **Superseded / expanded by** the unified **Credentials & Sessions** page in
> [Credential-Automation.md](Credential-Automation.md) §"Credentials & Sessions page",
> which absorbs this manager as its "Browser Sessions & Profiles" tab and adds credential
> expiry/health/urgency, automated refresh, and 2FA-factor management. The layout below
> remains the baseline for the profiles tab.

Provides a management interface for browser automation profiles used by AI agent web integrations (ChatGPT, Claude, Gemini, Grok). Each profile stores a persistent browser session with authentication state, enabling automated interactions with web-based AI services.

**Layout:**

- **Header**: Title "Browser Profiles" with description and "Add Profile" button
- **Profile Table**: Grouped by agent type with section headers
  - Columns: Agent icon + name, Profile name, Status badge, Username, Last used, Actions
  - Actions per row: "Check Status" button, "Launch Login" button (opens browser for re-auth), "Delete" with confirmation
- **Status Badges**: green "Authenticated", yellow "Expired", red "Unauthenticated", gray "Unknown"
- **Add Profile Form**: Agent selector dropdown, profile name input, custom login URL (optional for non-standard endpoints)
- **Empty State**: "No browser profiles configured. Add a profile to enable AI agent integrations."

**API Endpoints:**

- `GET /api/v1/browser-profiles` — list all profiles
- `POST /api/v1/browser-profiles` — create a new profile
- `DELETE /api/v1/browser-profiles/:id` — delete a profile
- `POST /api/v1/browser-profiles/:id/status` — check authentication status
- `POST /api/v1/browser-profiles/:id/login` — launch login flow in browser

### AgentHarborFS Snapshot Browser

Provides a visual timeline and branch viewer for AgentHarborFS filesystem snapshots within a session. Enables users to inspect the snapshot history, understand branching points, create new branches from any snapshot, and **delete snapshots to reclaim disk space**. This is the surface opened by the **N changes recorded · S** chip on the [Task Details Header](#task-details-header).

**Layout:**

- **Provider Status Bar** (top): Provider icon + name, availability indicator dot, storage usage progress bar (used/total with percentage), total snapshot count, and the **total reclaimable** disk space for the session.
- **Snapshot Timeline** (vertical, main area): Chronological list of snapshots connected by vertical lines
  - Each snapshot node: selection checkbox, label, relative timestamp ("2m ago"), size, **reclaimable bytes** (what is actually freed if deleted — less than nominal size when the provider shares CoW blocks), branch point indicator icon
  - Current/active snapshot highlighted with brand accent border
  - "Create Branch" action button visible on branch-point snapshots
- **Reclaim Disk Space**: Multi-select via row checkboxes; a footer shows the selected count and the bytes that will be freed, with a **Delete Selected** action.
  - **Pinned snapshots**: the current/active snapshot and branch points with live descendants are non-deletable (rendered dimmed, checkbox disabled) to protect time-travel and branch flows.
  - Deletion requires confirmation and is irreversible; after a delete the storage bar, total count, and the Task Details **N changes recorded** chip update live.
  - The per-snapshot disk-usage and reclaimable computation follows [Session-Analytics.md](Session-Analytics.md) §Snapshot Disk Accounting & Reclamation. The same data and operation back the TUI [Snapshot Management Modal](Agent-Activity-TUI-PRD.md#snapshot-management-modal).
- **Branches Panel** (collapsible side panel): Lists all branches with head snapshot reference, snapshot count, and creation date
- **Empty State**: "No snapshots available for this session."

**API Endpoints:**

- `GET /api/v1/sessions/:id/snapshots` — get snapshot browser data (snapshots, branches, provider status, per-snapshot size + reclaimable bytes)
- `POST /api/v1/snapshots/:id/branch` — create a new branch from a snapshot
- `DELETE /api/v1/snapshots/:id` — delete a snapshot and reclaim its disk space (rejected for pinned snapshots)
- `GET /api/v1/sessions/:id/branches` — list branches for a session

### Arena & Leaderboard System

> **Full specification**: [ArenaMode.md](ArenaMode.md)

A competitive evaluation framework that lets users compare LLM outputs head-to-head and track model performance over time. The system has four pillars: a Chat/Research Arena for ad-hoc queries, unified arena integration in the model picker for coding tasks, an ELO rating engine, and leaderboard views.

#### Chat/Research Arena Page (`/arena/chat`)

Presents a single-question input that fans out to two anonymized models, streaming responses side-by-side for blind comparison.

**Layout:**

- **Header**: Page title "Arena", category tabs — Chat / Research / Deep Thinking
- **Input Area**: Question textarea (multi-line), thinking level selector (Instant / Think / XThink / Deep Think as four pill buttons), arena mode dropdown (High Effort / Balanced / Low Cost / Random), "Battle!" submit button
- **Response Area** (two side-by-side panes):
  - Left pane: "Model A" header, streaming response with loading skeleton, thinking indicator
  - Right pane: "Model B" header, streaming response with loading skeleton, thinking indicator
- **Vote Row** (appears after both responses complete): Four buttons — "A is better" / "B is better" / "Tie" / "Both bad"
- **Reveal Panel** (appears after voting): Shows actual model names, providers, and ELO change (e.g., "+12" / "-12") with trend arrows
- **Battle History** (below, collapsible): Chronological list of past arena battles with prompt preview, result, and models

**Thinking Levels:**

- Instant — standard speed, no extended reasoning
- Think — moderate chain-of-thought (e.g., Claude with thinking, o1-mini)
- XThink — extended reasoning budget (e.g., Claude with extended thinking, o1)
- Deep Think — maximum reasoning depth (e.g., ChatGPT Pro o3, Gemini DeepThink, Grok Heavy)

**API Endpoints:**

- `POST /api/v1/arena/battles` — start a new arena battle (returns battle ID + SSE stream URLs)
- `POST /api/v1/arena/battles/:id/vote` — submit vote, returns model reveals and ELO changes
- `GET /api/v1/arena/battles` — list battle history with optional category filter

#### Arena Mode in Model Picker (Unified Approach)

Instead of a separate toggle button, arena options appear directly in the model picker dropdown as a top section.

**Arena Modes Section** (at top of model picker dropdown, separated by a divider):

- **Arena High Effort** — pairs two top-tier models (highest ELO in the relevant category)
- **Arena Balanced** — pairs models with similar ELO ratings (closest match)
- **Arena Low Cost** — pairs budget-friendly models (lowest cost per token)
- **Arena Random** — truly random pairing from all available models

**Behavior:**

- When an arena mode is selected, the model selector badge shows "Arena: Balanced" (or whichever mode) instead of specific model names
- The actual model pairing is determined server-side at task launch time
- Models are revealed only AFTER the user picks a winner
- This applies to both the coding task draft card and the chat/research arena
- Deselecting the arena mode returns to normal multi-model selection

#### ELO Rating System

Standard ELO calculation tracks model performance across categories.

- **Initial rating**: 1500 for all models
- **K-factor**: 32 (standard chess ELO)
- **Categories**: coding, chat, research, deep-thinking (independent ratings per category)
- **Per-language breakdown**: For coding category, separate ratings per language (Rust, TypeScript, Python, Go, Java, C/C++, Ruby)
- **Result scoring**: Winner gets score 1, loser gets 0, tie gives 0.5 each, "both bad" gives 0.5 each
- **Storage**: localStorage for personal ratings; server-side aggregation for platform-wide leaderboards
- **History**: Rating snapshots over time for trend visualization

#### Leaderboard Pages

##### Coding Leaderboard (`/leaderboard/coding`)

- **Table columns**: Rank (medal for top 3), Model, Provider, ELO, Battles, Win Rate, Trend (7-day ELO change)
- **Filters**: Programming language (All / Rust / TypeScript / Python / Go / Java / C/C++ / Ruby), task type (All / Bug Fix / Feature / Refactor / Test Writing), time range (All Time / Last 30 Days / Last 7 Days)
- **Sorting**: By ELO descending (default), clickable column headers

##### Chat Leaderboard (`/leaderboard/chat`)

- Same table structure as coding
- **Filters**: Question complexity (All / Simple Q&A / Analysis / Creative), time range

##### Deep Thinking Leaderboard (`/leaderboard/deep-thinking`)

- Separate from chat — deep thinking models have fundamentally different use cases
- **Models**: ChatGPT Pro (o3), Grok Heavy, Gemini DeepThink, Claude with extended thinking
- Same table and filter structure

##### Research Leaderboard (`/leaderboard/research`)

- Models evaluated on research depth, citation quality, and completeness
- Same table and filter structure
- **Filters**: Research type (All / Literature Review / Technical Analysis / Competitive Analysis), time range

**Common Leaderboard Features:**

- Footer showing total battle count and last updated timestamp
- Trend column: green up-arrow for positive, red down-arrow for negative, dash for zero
- Provider column: colored badge per provider (Anthropic, OpenAI, Google, xAI, DeepSeek, Alibaba)
- Responsive layout: table scrolls horizontally on narrow viewports

### Implementation Plan

Planning and status tracking for this WebUI implementation live in [WebUI E2E plan](../milestones/WebUI-E2E-Testing.plan.org). That document defines milestones, success criteria, and a precise, automated test plan per specs/AGENTS.md.

### Local Mode (--local)

- Purpose: Provide a zero-setup, single-developer experience. The WebUI binds to `127.0.0.1` only and automatically starts a local server.
- Invocation: `ah webui [--port <port>]`. In this mode:
  - Network binding: SSR server listens on localhost only (e.g., `http://127.0.0.1:3002`).
  - Server: Started in-process (same code path as `ah server`) and bound to a separate port (e.g., `http://127.0.0.1:3001`). The SSR server proxies all `/api/v1/*` requests to this server.
  - Auth and tenancy: No RBAC/tenants; implicit single user. Admin panels are hidden (Agents/Runtimes/Hosts/Settings for multi-tenant ops).
  - Config discovery: When `--remote-server` is provided, the SSR server proxies to that external server instead of starting a local one.
  - Intention: By default, `ah webui` provides a fully self-contained experience. The `--remote-server` option enables connecting to a shared server for team workflows.
  - IDE integration: Unchanged; IDE launch helpers assume local filesystem access to the workspace mount.
  - Persistence: Uses browser local storage for UI preferences. No external DB required.
  - Security: No TLS in local mode; not intended for remote access.
- Service reachability:
  - If the local REST service is unreachable, show a blocking banner with retry and guidance (e.g., “Start the service, then retry”).
  - Optionally offer a copyable command to start the local service.
- Feature differences vs full mode:
  - Hidden panels: Agents, Runtimes, Hosts, multi-tenant Settings.
  - Task feed, Create Task, and basic Settings remain.
  - Delivery flows (PR/branch/patch) are available; features gated by what the local service advertises via `/api/v1/*` capability endpoints.

## Planned Changes: Workflow Graphs and Trigger Bindings

☐ Render shipped rigid/smart and agent-authored custom graphs from their stored
definitions. Show typed ports, opaque scripts, loops and nested workflows, run overlays,
waits/blockers, session/artifact links, and exact historical revisions. Keep
workflow control separate from the session-parentage DAG. Inspect agent drafts,
validate/publish, edit supported nodes with ETags, and manage trigger bindings
through the same configuration APIs as CLI. See
[Graph Workflows](Graph-Workflows.md#webui) and
[Trigger Bindings](Trigger-Bindings.md#cli-rest-and-webui).

## Planned Changes: Workspace Sources and Shared Automation Setup

☐ Embed one [Execution Profiles](Execution-Profiles.md) editor across webhook,
schedule, persistent-agent, messaging/email/issue, and manual-workflow forms.
Expose workspace configuration origins, project/repo closure, sandbox, connections,
capabilities, and limits; distinguish pure previews from live tests/activation.
Git-backed workspace edits produce reviewed drafts; hosted DB-only setup remains
available. See [Workspace Repositories](Workspace-Repositories.md).
