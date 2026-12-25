<!-- cspell:words AREQ AREQs ux-home judgeable sessioncard sessiongraph taskdetails taskprogressviewer workspacesidebar autohide -->

# Left sidebar (the tree sidebar) — design brief

**Prefix:** `LSB` · **Surface:** (b) of the campaign plan · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria),
[Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md). The widened card grid's
card styling is owned by [dashboard.md](dashboard.md) (DASH); this brief
owns the list, the header block, the reflow and the `sidebars` group.

**Implements:**
[WHOME-AREQ2](../../WebUI-PRD.md#whome-areq2-the-left-sidebar-is-a-tree-conversations-then-active-branches)
(the tree, its order, one sidebar),
[WHOME-AREQ3](../../WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it)
(reflow, toggles, maximize),
[WHOME-AREQ8](../../WebUI-PRD.md#whome-areq8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count)
(the row),
[WHOME-AREQ9](../../WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)
(the filter box),
[RS-AREQ19](../../Task-Details-Review-Sidebar.md#rs-areq19-the-tab-bar-fits-one-row-and-the-filter-box-sits-below-it)
(filter boxes aligned),
[TDP-AREQ12](../../WebUI-Task-Details-Page.md#tdp-areq12-the-sessions-sidebar-never-silently-empties),
[TDP-AREQ13](../../WebUI-Task-Details-Page.md#tdp-areq13-the-highlighted-session-is-the-focused-session),
[TDP-AREQ19](../../WebUI-Task-Details-Page.md#tdp-areq19-the-pie-opens-an-anchored-progress-popup-headed-by-the-branch-name)
(the pie's popup),
[TDP-AREQ23](../../WebUI-Task-Details-Page.md#tdp-areq23-the-central-column-is-a-cardless-activity-feed-on-one-background)
(one background, quiet scrollbars), the Left Column and the Session Graph of
[WebUI-PRD.md → Task Details Page](../../WebUI-PRD.md#task-details-page), and
the history filter language of
[Encrypted-Chat-History-Database.md → shortcuts](../../Encrypted-Chat-History-Database.md#filter-language-shortcuts).

**Code today:** `webui/app/src/components/sidebar/WorkspaceSidebar.tsx`
(and `workspace-sidebar-vm.ts`, `CARD_MIN_WIDTH = 600`), the shared
`HistorySearch.tsx`, `ProgressDot.tsx`, `TaskProgressViewer.tsx`,
`SessionGraph.tsx` and `TaskDetailsShell.tsx` (toggles, resize, maximize)
in `webui/shared/src/components/task-details/`, and the dashboard's
`SessionCardView.tsx` (the cards).

## 1. Purpose and top workflows

The left sidebar is the tree of live work, the same View and ViewModel on the
home page, the Manager conversation page and the task-details page — and,
since 2026-11-24, on every other page of the shell (LSB-58).

- **LSB-58 Open by default on every page.** The operator, 2026-11-24:

  > As a general rule, I think most pages should keep the left sidebar open.
  > Where appropriate they can also have a right sidebar as a content area for
  > loading stuff clicked in the central column. THis would keep the design
  > consistent. The sidebar buttons should remain drawn in the top bar, so the
  > top bar contents don't move around when the user moves between screens.
  > When a particular page doesn't have a right sidebar, we can gray its button
  > out.

  The tree is the left column of every page in the shell — home, task,
  conversation, workspace index, settings, arena, leaderboard, marketplace,
  dashboard, org chart, analytics, traffic, plan, portal, admin — open unless
  the user closed it, and the same View, filter box, toggle, resize handle
  and maximize everywhere
  ([WUI-SH-10](../WebUI-Design-Brief.md#one-layout-on-every-page-wui-sh-10-wui-sh-11)).
  On a page with no current branch or conversation no row is selected. The
  open or closed choice is the user's setting `ui.sidebar.left`, the same on
  every page (closing it on Settings keeps it closed on the task page). A
  window too narrow for both sidebars beside the centre (< 808 px) starts with
  it hidden, and below 584 px its toggle opens it as a full-screen overlay
  with its own close button (WUI-SH-12; the operator, 2026-11-24: "When the
  screen becomes narrow enough, the sidebars should autohide as they do now,
  but then the their buttons should start switching to their full screen
  version (so they hide the content below them when toggled)"). The width
  hides it without changing `ui.sidebar.left`: widening the window shows it
  again if the user had it open (WUI-SH-12). Exceptions,
  pages with no shell where the tree makes no sense: `/auth/*` (signed out: no
  workspace to show), onboarding (no workspace yet) and the not-found page. The
  operator likes its current row spacing and size ("I like the spacing and size
  of the rows in the task details page", 2026-11-18): the campaign fixes its
  imperfections and does not redesign it. It should read like the explorer of
  a modern pro tool (Linear's sidebar, VS Code's tree, GitHub's repo list): a
  calm list where state is legible at a glance.

Top workflows:

1. **Start a New Conversation** (one click on + New at the top).
2. **Glance at the fleet** (the strip: sessions working and waiting on me,
   the burn rate against its target, the executors' CPU) and open its dialog.
3. **Return to a Manager conversation** (active first; settled ones dimmed).
4. **Scan the Active Branches**: which one is running, waiting on me or
   failed, and how far along it is (the pie), in a calm, stable order.
5. **Open a session**, including a nested sub-session, and see it
   highlighted where it sits in the tree.
6. **Expand or collapse a sub-tree** with the count at the row's end.
7. **Find a past session or chat** in History with the filter box (the
   filter language, `?` for help).
8. **Widen** it into a card grid or **maximize** it for an overview.

## 2. Elements and states

### 2.1 Header block

- **LSB-1** The header block holds, top to bottom, the **top row** and the
  filter box, separated from the scroll area by one subtle 1 px rule.
  Nothing else (no "Agent Harbor [maximize]" row, no full-screen button;
  WHOME-AREQ3). The top row is `[sessions] [tok/s] [cpu] [+ New]`: the fleet
  pulse strip's three tiles and + New, evenly spaced (the operator,
  2026-11-24;
  [FBAL-AREQ11](../../Fleet-Balance/Fleet-Balance.md#fbal-areq11-the-fleet-summary-is-specified-once-and-governs-the-tray-popup-and-the-webui)),
  34 px tall: the sidebars' shared header band (`--spacing-sidebar-header`,
  42 px, the right sidebar's tab bar) less its 8 px top inset (LSB-45,
  LSB-52), the strip filling the width left of the button.
- **LSB-1a** **The fleet pulse strip** is a row of three tiles, each its
  own button that opens the fleet dialog with its own indicator in focus at
  the top, larger and with axes (the operator, 2026-11-25); a click between
  the tiles opens the dialog with none in focus. Its tiles and their states are
  [Fleet-Summary.md → The top row](../../Fleet-Balance/Fleet-Summary.md#the-top-row):
  **sessions** (the working count and the operator response latency over
  the working and waiting lines; the waiting count is the inbox bell's, not
  repeated here), **tok/s** (the burn rate against a thin target line) and,
  from a row width of 250 px, **cpu** (since 2026-11-25: the average CPU
  load and the executors' status, a green count or a red offline count,
  over the last hour's average, highest and lowest load against the ideal). The tiles are 4 px apart, the same
  distance as the last tile's gap to + New (one token, `pulse`; the
  operator, 2026-11-24: "I still don't see the margin between them as big
  as I requested"). The shown tiles are **equal in width** (the operator,
  2026-11-24: "the sessions/tokens/cpu indicators should be equal in
  width"), and nothing in them truncates at any sidebar width from the
  220 px minimum up (its width rules:
  [Fleet-Summary.md → The top row](../../Fleet-Balance/Fleet-Summary.md#the-top-row),
  "Widths: equal thirds, nothing truncates"). Each tile is a rounded (8 px,
  like + New) `--surface-inset` box with no border, 3 px of padding at its
  sides, so the tiles read as information beside the bordered + New; a
  tile's hover is `--surface-hover`; text in text tokens, overload in the
  error text colour.
- **LSB-2** **+ New** starts a New Conversation: the `+` glyph in the brand
  colour and the word **New** (12 px / 500), 34 px tall, 10 px horizontal
  padding, 8 px radius, at the
  row's right; its accessible name and tooltip are "New Conversation". At
  rest it is recognizable as a button: its label ≥ 4.5:1 and its boundary
  ≥ 3:1 against the sidebar (`--border-interactive`). Without fleet
  services it fills the row alone. Why "+ New":
  [Fleet-Summary.md → The top row](../../Fleet-Balance/Fleet-Summary.md#the-top-row).
- **LSB-3** **New Conversation selected** (the new-conversation page is
  open, `aria-current="page"`): a brand-tinted fill and full-strength brand
  label, distinct from its hover state.
- **LSB-4** The filter box is the shared `HistorySearch`: the same height,
  radius, background (`--surface-input`), type and advanced toggle as the
  right sidebar's (RSB-6..RSB-11 apply verbatim), placeholder "Filter
  branches… Type ? for help" untruncated at every width ≥ 220 px.
- **LSB-5** **`?` menu and value completion (popup open):** the history keys
  (`kind`, `provider`, `account`, `profile`, `origin`, `model`, `after`,
  `before`, `has`) in the one popup style (RSB-10); recognized filters
  render as token chips; the **Advanced search** panel opens in flow below
  the box and edits the same query.

### 2.2 Groups and headings

- **LSB-6** Group order: the conversations, **Active Branches**, then
  **History** (collapsed by default) at the bottom (WHOME-AREQ2). No group
  of "other sessions", no feedback-request rows, no milestones-progress
  section (WHOME-AREQ2).
- **LSB-7** Group headings use the one block-heading style shared with the
  right sidebar (11–12 px, semibold, uppercase, tracking, `--text-secondary`
  at ≥ 4.5:1). Today they are 10 px bold `--text-muted` (2.59:1 dark),
  unlike the right sidebar's 12 px semibold secondary. Fails.
- **LSB-8** Heading text is title case as the operator named it: "Active
  Branches" (today "Active branches"); the conversations group is named
  consistently with WHOME-AREQ2 (see the audit note on "Conversations" vs
  "Manager conversations").
- **LSB-9** **History disclosure:** a button with a chevron glyph ≥ 10 px
  (today a 9 px `▶`), the label "History" and its count, ≥ 24 px tall hit
  area; the chevron rotates 90° in ≤ 150 ms when open.

### 2.3 Rows (WHOME-AREQ8)

- **LSB-10** A tree row shows exactly three items, left to right: the pie,
  the title, and at the row's end the sub-session count when more than one
  active session is under the row (a filled pill, no ring: the interactive
  grey filled while collapsed, the hover tint while expanded). No numeric
  progress, no progress bar, no badge, tag or unread marker. History rows add only their relative
  date at the end (operator, 2026-11-21).
- **LSB-11** **Row box:** 32 px tall for a one-line row (12 px text,
  16 px line height, 8 px vertical padding), 8 px radius, 12 px left
  padding plus 14 px per nesting level; every group uses this one row
  height (the task-details spacing the operator approved). The whole row
  is the click target for the title.
- **LSB-12** **Title:** 12 px, `--text-secondary` at rest and
  `--text-primary` when selected; session titles monospace; branch rows
  semibold monospace branch names (`ux-home`, repository-qualified when
  ambiguous); conversation titles proportional; single line, ellipsis,
  full title in the tooltip (a session's handle on the tooltip's second
  line, WSID-AREQ1).
- **LSB-13** **The pie** (one component everywhere, WHOME-AREQ8): a 10 px
  ring drawn as a coloured outline with an empty centre; its colour is the
  state's status token (running `--status-active` blue, starting violet,
  waiting `--status-waiting` amber, paused slate, stuck orange, failed red,
  idle and done neutral grey, done a filled disc; `status-tone.ts`) and the progress is an arc of a subtly different
  shade of the same hue: the deliverables checked over all the row's
  deliverables, the milestones when no deliverable is known (WHOME-AREQ8;
  operator, 2026-11-24: "We can count the deliverables for the circles.");
  its tooltip and accessible name give both ratios, "9 of 19 deliverables ·
  0 of 3 milestones". The ring stays crisp at 1× and 2× DPR (stroke
  ≥ 1.5 px). Its states are distinguishable for colour-blind viewers by the
  tooltip and accessible name, and running is additionally marked by its
  slow animation (2.8 s cycle).
- **LSB-14** The pie is a button with a ≥ 24 × 24 px hit area (padding
  around the 10 px ring, not a bigger ring; today ≈ 18 px), a hover tint
  and a focus-visible ring; it opens the progress popup (2.6). Rows with
  no progress data show the state ring without an arc; a branch with
  neither plan nor progress shows a hollow neutral ring, never an empty
  gap that breaks the title column.
- **LSB-15** **The count:** a pill at the row's end, the number in 10–11 px
  mono at ≥ 4.5:1 on its pill, visual height ≈ 16 px, hit area ≥ 24 × 24 px
  (today exactly 16 × 16, fails). Expanded and collapsed are visually
  distinct (e.g. filled pill when collapsed, outline when expanded, or a
  small chevron), not only `aria-expanded`. Hidden when ≤ 1 session.
- **LSB-16** Titles of one group share one left edge regardless of whether
  a row has a pie, a dot or a hollow ring (fixed 16 px leading slot).
- **LSB-17** **Nesting:** each level indents 14 px; at the deepest level
  shown by the stories (4 levels) the title still shows ≥ 12 characters at
  288 px width. A faint vertical guide per level is allowed (≤ 1.3:1,
  decorative) but not required.
- **LSB-18** **Observed sub-agents** are italic; **workdir** rows (sessions
  of a working directory with no known branch) are muted; **settled**
  conversations are de-emphasized through colour, not 50 % opacity (today
  `opacity-50` makes their titles 2.85:1 dark, 2.3:1 light; they remain
  links and must stay ≥ 4.5:1).
- **LSB-19** **Hover:** a `--surface-hover` fill (perceptible: ≥ 1.1:1 is
  today's value and is too faint in light; aim for a visible step in both
  themes) without moving anything; a hovered or focused row never
  re-orders (WHOME-AREQ2 stability).
- **LSB-20** **Selected** (`aria-current="page"`, the route's session,
  TDP-AREQ13): identifiable at a glance by a brand-tinted fill edged all
  round by a 1 px brand outline (≥ 3:1 against the sidebar) plus
  heading-coloured title, never a bar on the row's left edge
  (Design-System.md, "Borders", rule 7).
- **LSB-21** **Holds the selection** (a collapsed row whose hidden sub-tree
  holds the selected session): a lighter version of the selected cue (a
  fainter brand tint, no outline, no bar), visibly different from both selected and rest
  (`components-workspacesidebar--collapsed-sub-tree`).
- **LSB-22** **History rows:** pie (done tone) or a chat marker (filled
  brand dot for chats), the title (mono), and the relative date at the end
  (`3d`, `2w`, mono 10–11 px at ≥ 4.5:1, right-aligned in a fixed column so
  dates align vertically). A chat row's provider tag is ≥ 10 px (today
  9 px) and its account line is a second 11 px line indented under the
  title; tags and account are buttons that add a filter (≥ 24 px hit
  height, hover in brand).
- **LSB-23** **Show all N active branches** (more than 12): a text button
  under the last branch row, aligned with the titles' left edge, ≥ 24 px
  hit height, brand colour at ≥ 4.5:1; "Show fewer" when expanded
  (`pages-home--many-branches`).

### 2.4 Whole-sidebar states

- **LSB-24** **Loading:** skeleton rows at the 32 px row rhythm (a ring
  placeholder plus a title bar of varied width), under the real group
  headings, so nothing shifts when data arrives; the pulse stops under
  reduced motion.
- **LSB-25** **Empty:** "No conversations yet.", "No active branches.",
  "No finished sessions." / "No session matches the search." at ≥ 12 px and
  ≥ 4.5:1, aligned with the titles' left edge (today 11 px muted at 2.6:1).
  The empty workspace (`components-workspacesidebar--empty`) still shows the
  header block, the three headings and New Conversation as the obvious
  next step.
- **LSB-26** **Error / stale** (TDP-AREQ12): for a failure that says nothing
  about access the last good list stays; a 403 or an unanswered step-up
  instead removes the refused workspace's sessions and shows the refusal card
  in their place; a one-line notice with **Retry** (≥ 24 px) sits at the top
  of the scroll area; the error banner uses error-tone tokens (not `red-300` on
  `red-500/10`, which fails in light). The sign-in-required and step-up
  notices are cards in the same family as the stale notice (same radius,
  padding, type).
- **LSB-27** **Notice** (an action's result, dismissible): the dismiss
  control is a ≥ 24 × 24 px icon button with an accessible name (today a
  bare `×` in `px-1`).
- **LSB-28** **No fixture banner.** The tree shows no "Fixture data …" line:
  production can no longer show fixture data, so the banner and its `mocked`
  service are removed (operator decision, 2026-11-25; HOME-27).

### 2.5 Width, reflow, maximize (WHOME-AREQ3)

- **LSB-29** **Default width** 288 px; minimum 220 px; the resize handle is
  the shared one of RSB-45 (4 px line, ≥ 8 px hit area, focusable, arrows
  ±24 px).
- **LSB-30** **Reflow breakpoints:** below the card breakpoint the list of
  2.2–2.3; from the breakpoint, a grid of cards with 2 columns, then 3 from
  ~900 px and 4 from ~1200 px, 12 px gaps and 12 px side padding. The spec
  says the breakpoint is 480 px; the code uses 600 px (`CARD_MIN_WIDTH`).
  Whichever is kept, a sidebar width just below and just above it must
  both look intentional: no half-width rows stretched to 590 px, no
  cramped cards at the breakpoint.
- **LSB-31** **Cards:** session cards are the dashboard's `SessionCard`
  (DASH owns their look); conversation, branch and history blocks use the
  same card frame, radius, padding and title style, so the grid reads as one
  family (today they are rows boxed in a frame). Nested sessions under a
  card are rows below it, indented.
- **LSB-32** **Maximized** (double click on the left toggle, or
  Shift+Enter): the sidebar takes the page width beside the right toggle in
  ≤ 150 ms ease-out (instant under reduced motion); the URL does not change;
  Escape or a click on the toggle restores the normal width; a double click
  hides it; toggling the right sidebar restores this one to normal. The
  toggle's maximized state is visible in a screenshot.
- **LSB-33** **Nested session selected while maximized or wide:** the
  selected card (or nested row) carries the selected cue of LSB-20 in its
  card form (brand ring/border at ≥ 3:1).
- **LSB-34** **Collapsed** (`pages-taskdetails--left-collapsed`): no
  remnant strip; the toggle reads as off.

### 2.6 Progress popup and Session Graph

- **LSB-35** Clicking a row's pie opens the progress popup (Task Progress
  Viewer) **anchored below the pie** like the top bar's, never full screen
  and without a backdrop (TDP-AREQ19). Today the sidebar opens it
  unanchored; a modal or full-screen popup from a sidebar pie fails.
- **LSB-36** The popup's top row holds the branch name (mono, selectable)
  with a copy button and the **[Milestones | Sessions]** switch; the title is
  not repeated; Escape or an outside click closes it and returns focus to
  the pie. It uses the one popup style of the `popups` group.
- **LSB-37** **Sessions view / Session Graph:** the spine and fork lines,
  per-session dots and role labels are legible: no text below 10 px (today
  7–8 px role labels, iteration chips and fork labels fail), tokens instead
  of `gray-500/700`, `cyan-400`, `yellow-400`; the current session is
  marked by more than the 3 px cyan bar (also bold title or a "viewing"
  word, WebUI-PRD Session Graph); rows ≥ 24 px tall when clickable.

## 3. Layout and density

- **LSB-38** Vertical budgets: header block (button + filter + paddings)
  equals the right sidebar's tab bar + filter row (see LSB-45); group
  heading block 28–32 px including its top gap; a row 32 px, a History chat
  row with account line ≤ 48 px; the gap between rows 2 px. At the 1000 px
  height and 288 px width, the default story shows ≥ 14 rows without
  scrolling.
- **LSB-39** Horizontal: list padding 8 px; row inner padding 12 px; the
  pie slot 16 px; 8 px between pie, title and count; the count's right edge
  12 px from the sidebar edge, aligned across rows; History dates aligned
  in a right column.
- **LSB-40** Per size (page stories, sidebar at default width):
  - **900:** 288 px or narrowed toward 220 px by the shell to keep the
    centre's 360 px; titles truncate, counts and dates never clip.
  - **1280 / 1600 / 1920:** 288 px list, unchanged density (the sidebar
    does not grow with the window until the operator drags it).
  - **Wide** (`pages-taskdetails--left-wide`, `pages-home--left-sidebar-maximized`):
    cards, 3–4 columns at 1600–1920.
- **LSB-41** No horizontal scroll in the sidebar at any width; long branch
  names truncate with ellipsis, full name in the tooltip.

## 4. Typography

- **LSB-42** Roles and sizes:

  | Role                          | Size / weight             | Colour              |
  | ----------------------------- | ------------------------- | ------------------- |
  | New Conversation label        | 12 px / 500               | brand ≥ 4.5:1       |
  | Group heading                 | 11–12 px / 600, uppercase | secondary           |
  | Row title (session, branch)   | 12 px mono, 400 / 600     | secondary / primary |
  | Row title (conversation)      | 12 px / 400               | secondary / primary |
  | Count, relative date          | 10–11 px mono             | ≥ 4.5:1             |
  | History account line, snippet | 11 px                     | muted ≥ 4.5:1       |
  | Notices, empty states         | 12 px                     | per tone ≥ 4.5:1    |

  Nothing below 10 px.

- **LSB-43** One style per role across the three pages (the parity of
  WHOME-AREQ2: the same DOM and the same look on home, conversation and
  task pages).

## 5. Colour and contrast

- **LSB-44** Only semantic tokens; migrate `red-300`, `red-500/10`,
  `emerald-300`, `emerald-500/10`, `amber-300/80`, `brand/15`, `brand/60`,
  the card frame's `white/[0.05]` and `white/[0.08]` (invisible on the
  light theme's white), and the Session Graph's `gray-*`, `cyan-400`,
  `yellow-400`. Text AA ≥ 4.5:1 (the dark `--text-muted` #475c85 fails at
  2.59:1 and must be lifted for every informative use here: headings,
  empty states, dates, counts); control boundaries ≥ 3:1 (New Conversation,
  filter box, selected row cue, focus ring). Pie ring colours are ≥ 3:1
  against the sidebar in both themes (light `--status-warning` #ca8a04 is
  2.94:1 on white: darken it for rings).

## 6. Interaction states

- **LSB-45** Targets: the top row (+ New and the strip's tiles) is 34 px,
  the sidebars' shared header band (`--spacing-sidebar-header`, 42 px, the
  right sidebar's tab bar) less its 8 px top inset, so both sidebars' filter
  boxes align (the operator, 2026-11-24; LSB-52); rows 32 px;
  pie, count, tags, dismiss and Retry ≥ 24 × 24 px hit areas, ≥ 4 px apart
  from neighbouring targets.
- **LSB-46** Focus: the row's title button shows a 2 px `--border-active`
  ring around the whole row (today a 1 px `brand/50` ring, too faint);
  the pie and the count show their own rings; mouse focus shows none.
- **LSB-47** Keyboard: Tab enters the tree at the selected row (roving
  tabindex), Up/Down move, Right/Left expand/collapse a sub-tree, Enter
  opens, Shift+Enter on the toggle maximizes; the filter box's keys as
  RSB-72.
- **LSB-48** Motion: chevron and count state ≤ 150 ms; maximize ≤ 150 ms;
  the running pie's 2.8 s cycle; all stop with
  motion off (Design-System.md § Motion). No motion when the order recomputes (at most once a minute) —
  rows jump without animation or cross-fade ≤ 150 ms, and never under the
  pointer.

## 7. Themes

- **LSB-49** Dark: one calm background (`--surface-section`) shared with the
  top bar, centre and right sidebar; the header rule and group spacing are
  the only separators; no glow.
- **LSB-50** Light: white sidebar; hover and selection visible (stepped
  fill + bar); cards with `--border-default` and `--surface-card`, never
  `white/x` utilities; pie rings and brand text at the contrast of LSB-44.
- **LSB-51** Every capture in section 9 passes in both themes.

## 8. Anti-patterns that fail the review

- Rows with more than pie, title, count (a badge, a progress bar, numbers);
  History rows without their date column aligned.
- A selected row only distinguishable by a 2.4:1 border; a hover identical
  to selected.
- Group headings in a different style from the right sidebar's block
  headings; 9–10 px muted headings.
- A pie or count that is a 16 px target; a pie bigger than 10 px to fix
  the target instead of padding.
- Settled conversations at 50 % opacity below 4.5:1.
- A filter box that differs from the right sidebar's (height, fill,
  placeholder style) or sits at a different y.
- The card grid where conversations and branches look like boxed rows next
  to rich session cards.
- A row order that moves under the pointer, or reorders visibly every few
  seconds.
- The pie popup opening as a modal or full screen.
- White-on-white cards in light; sub-10 px text in the Session Graph.
- A layout jump when data loads; an empty sidebar on a failed refresh.

## 9. Review groups and captures

Groups: `sidebars` (owned here, with [right-sidebar.md](right-sidebar.md)),
`states-left-sidebar`, `popups` (the pie popup, the `?` menu), `components`
(the pie across contexts, inputs, buttons), `themes`, `shell`. Sizes
`900`/`1280`/`1600`/`1920` (height 1000), themes `dark`/`light`. Component
stories that render a fixed width (`width-*`) are captured at `1600`
(`1920` for `width-1280`).

### The `sidebars` group requirements

- **LSB-52** **Header heights:** both sidebars open with a header band
  exactly `--spacing-sidebar-header` tall (42 px, app.css, one token): the
  left one is the top row (the fleet pulse strip and + New, the band less its
  8 px top inset: 34 px), the right one its tab bar (RSB-1); each filter box
  then starts 8 px (`inset-panel`) below its band. So the left header block
  (the top row + filter) and the right sidebar's tab bar + filter row end on
  the same y;
  neither header block has a rule under it: each ends at its filter box's
  bottom edge (one boundary per separation, Design-System.md "Borders"), and
  the two filter boxes' bottom edges are on one y. Both sidebars inset their
  top row, filter box, tab bar and lists by the one `inset-panel` token
  (8 px).
- **LSB-53** **Filter boxes aligned:** the two filter boxes' top edges are
  equal (within 0.5 px at every width where both sidebars sit beside the
  centre; the play function of the `Pages/TaskDetails` story `ReviewAreqs`
  checks 1600, 1280, 1000 and 900 px) and their heights,
  radii, fills, borders, placeholder colours and advanced toggles are
  identical (RS-AREQ19, WHOME-AREQ9).
- **LSB-54** **Row rhythm:** left rows are 32 px; the right sidebar's list
  rows ("In this scope", test entries, file-list rows) sit on a 4 px grid
  (28/32/44 px) so a reviewer sees one rhythm across the page; block and
  group headings share one style and the same top gap.
- **LSB-55** **Insets and separators:** both sidebars inset content 8 px,
  use the same 1 px separator token between header and list, the same
  quiet scrollbar (rail = background, thumb hidden until hover), and the
  same resize handle style toward the centre.
- **LSB-56** **Toggles:** the left and right top-bar toggles are mirror
  images with identical size, on/off/maximized states and tooltips.
- **LSB-57** **Maximized states:** a maximized left sidebar (card grid) and
  a maximized right sidebar (multi-column cards, diffs two abreast) use the
  same gutters (12 px), card radius and heading style.

### Captures

| Story id                                                  | Sizes     | Themes | Group                         |
| --------------------------------------------------------- | --------- | ------ | ----------------------------- |
| `components-workspacesidebar--default`                    | 1600      | both   | states-left-sidebar           |
| `components-workspacesidebar--nested-session-selected`    | 1600      | both   | states-left-sidebar           |
| `components-workspacesidebar--inbox-order`                | 1600      | dark   | states-left-sidebar           |
| `components-workspacesidebar--collapsed-sub-tree`         | 1600      | both   | states-left-sidebar           |
| `components-workspacesidebar--history`                    | 1600      | both   | states-left-sidebar           |
| `components-workspacesidebar--empty`                      | 1600      | both   | states-left-sidebar           |
| `components-workspacesidebar--width-320`                  | 1600      | both   | states-left-sidebar           |
| `components-workspacesidebar--width-640`                  | 1600      | both   | states-left-sidebar, sidebars |
| `components-workspacesidebar--width-960`                  | 1600      | dark   | states-left-sidebar           |
| `components-workspacesidebar--width-1280`                 | 1920      | both   | states-left-sidebar           |
| `components-workspacesidebar--in-page`                    | 1280      | both   | shell                         |
| `components-workspacesidebar--full-screen`                | 1600      | both   | sidebars                      |
| `pages-home--new-conversation`                            | all four  | both   | sidebars, shell               |
| `pages-home--with-changes-sidebar`                        | 1280,1920 | both   | sidebars                      |
| `pages-home--many-branches`                               | 1280      | both   | states-left-sidebar           |
| `pages-home--left-sidebar-maximized`                      | 1600,1920 | both   | sidebars                      |
| `pages-home--loading`                                     | 1280      | both   | states-left-sidebar           |
| `pages-home--empty`                                       | 1280      | both   | states-left-sidebar           |
| `pages-home--server-error`                                | 1280      | both   | states-left-sidebar           |
| `pages-home--mock-banner`                                 | 1280      | dark   | states-left-sidebar           |
| `pages-taskdetails--default`                              | all four  | both   | sidebars, shell               |
| `pages-taskdetails--review-areqs`                         | 1280,1920 | both   | sidebars                      |
| `pages-taskdetails--left-wide`                            | 1600,1920 | both   | sidebars                      |
| `pages-taskdetails--left-collapsed`                       | 1280      | dark   | shell                         |
| `pages-taskdetails--pie-popup`                            | 1280      | both   | popups                        |
| `task-details-sessiongraph--two-iterations`               | 1600      | both   | components                    |
| `task-details-sessiongraph--parallel-implementations`     | 1600      | both   | components                    |
| `task-details-sessiongraph--research-recovery`            | 1600      | dark   | components                    |
| `task-details-sessiongraph--interactive`                  | 1600      | dark   | components                    |
| `pages-taskdetails--pie-popup`                            | 1600      | both   | popups                        |
| `components-sessioncard--active-with-three-activity-rows` | 1600      | both   | components (with DASH)        |
| `components-sessioncard--long-prompt-truncated`           | 1600      | dark   | components (with DASH)        |

`Home/Tree` and `Pages/TaskDetails default-left-maximized` do not exist;
`pages-taskdetails--left-wide` is the task page's maximized-left story and
`pages-home--many-branches` stands in for "many initiatives".

### Missing stories (needed for this brief)

- (Done: `components-workspacesidebar--pie-popup-open` (LSB-35); 2026-11-26:
  `components-workspacesidebar--filter-key-menu-open` (`?` typed in the
  History filter, LSB-5), `--width-560` and `--width-600` (either side of
  the card breakpoint, LSB-30). The History advanced panel open is
  `pages-taskdetails--history-search-options-open`.)
- `components-workspacesidebar--history-chat-rows` — History open with chat
  entries (provider tag, account line, snippet) beside session rows
  (LSB-22): the stand-in history has no chat entries yet.
- `components-workspacesidebar--stale` and `--sign-in-required` — the
  notices of LSB-26: the stand-in tree has no stale or signed-out mode yet.
- `components-workspacesidebar--keyboard-focus` — play function tabbing
  onto a row, the pie and the count (LSB-46).
- `components-workspacesidebar--full-screen-nested-selected` — LSB-33: the
  full-screen story is the home page, which selects a conversation, not a
  nested session.

### Target and stop criteria

- **Target rating ≥ 8/10** for `states-left-sidebar` and `sidebars`.
- **Hard gates** (must pass in both themes): LSB-2, LSB-7, LSB-15, LSB-20,
  LSB-35, LSB-44, LSB-53.
- **Exit** at ≥ 8 with only minor or subjective notes, every judgeable LSB
  requirement passing in both themes, all states intentional, the row
  height and spacing unchanged from the approved 32 px rhythm.
- **Escalate** after 4 rounds, or when a fix would change an operator
  decision (row contents, group order, the breakpoint value, the toggle
  gestures).
- Fix at the shared level (`Row`, `ProgressDot`, `HistorySearch`, the
  heading style shared with the right sidebar, the card frame) and
  re-capture the whole group.
