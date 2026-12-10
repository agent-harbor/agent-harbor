<!-- cspell:words cardless executorsummary featurecatalog greyscale herocard milestoneprogressbar milestonesviewer milestonetracker orgchartview recognisable sessioncard taskcard taskdetails taskfeed taskfeedheader taskphaseindicator taskprogressviewer workspacesidebar -->

# Dashboard and the maximized sidebar's card grid — design brief

**Prefix:** `DASH`. **Inherits:** [WebUI-Design-Brief.md](../WebUI-Design-Brief.md)
(style target, shell, human-factors rules, evaluation criteria, how to
report), [Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md) and
[Theme-Light-Figma.md](../Theme-Light-Figma.md). Format:
[README.md](README.md). The left sidebar's list mode, its rows, toggles and
widths are [left-sidebar.md](left-sidebar.md) (`LSB`); this brief owns the
**cards** — the dashboard's task and session cards and the same cards when the
left sidebar is widened past its card breakpoint or maximized.

Surfaces covered:

- `Pages/Dashboard` (`/dashboard`, reached from the hamburger menu;
  [WebUI-PRD.md → WHOME-AREQ1](../../WebUI-PRD.md#whome-areq1-the-app-opens-on-the-new-conversation-page-the-dashboard-is-a-page-of-its-own)):
  the draft card, the filter bar, the task cards
  (`TaskFeedTasksSection` → `TaskCard`) and the session cards
  (`TaskFeedSessionsSection` → `SessionCardView`), "Show more", the footer.
- The left sidebar's card grid
  ([WebUI-PRD.md → WHOME-AREQ3](../../WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it)):
  `LiveSessionCard` for sessions and `CardFrame` (the session card's frame
  around sidebar rows) for conversations, branches and History entries.
- The card's parts and phase panels: `TaskCard` tiers (hero / expanded /
  compact) with their phase badge, the research-threads, feature-catalog and
  milestone-timeline panels, `MilestoneTracker`, `ProgressDot` and
  `TaskProgressViewer` (opened from a card's progress),
  `FeatureCatalog`, `HeroCard` (the feed's active-action wrapper; its feed
  context is [activity-feed.md](activity-feed.md), its timer and stop styling
  are judged here with the cards).
- Dashboard-family views: `TaskFeedHeader` (the filter bar),
  `ExecutorSummary` (fleet badge and its dropdown), `Pages/Org Chart`
  (`/org-chart`, in the app frame), the Promotion Monitor plugin panel, inbox items and TUI band
  stories (panels on the Analytics/dashboard panel grid,
  [Plugin-Framework.md → PF-AREQ1](../../Plugin-Framework.md#pf-areq1-a-panel-can-ask-for-the-whole-row)).

## 1. Purpose and top workflows

The dashboard is the operator's **overview of every running and recent piece
of work** when the left sidebar's tree is not enough: more cards on screen,
richer per-task status, stronger filters
([Dashboard Layout](../../WebUI-PRD.md#dashboard-layout),
[WDASH-AREQ1](../../WebUI-PRD.md#wdash-areq1-the-dashboard-lists-every-session-the-server-knows-statusdelivered)).
The maximized sidebar gives the same cards in place, without a navigation.
Users: a professional developer supervising 3–50 concurrent agent sessions.

1. **Scan state in under 5 s:** which sessions run, wait for me, failed or
   finished — from colour **and** glyph **and** label, at 1600 px without
   scrolling for ≥ 9 cards.
2. **Act on the one that needs me:** a blocked card stands out (amber border
   and "Needs input"), a click on the title opens its task-details page,
   Enter does the same from the keyboard.
3. **Read progress at a glance:** phase badge, milestone progress bar,
   current milestone, executive summary, three live activity rows.
4. **Narrow the set:** repository, status and order (Newest / Inbox order)
   filters; "Show more" pages the list.
5. **Launch a task** from the draft card at the top (detail in
   [instruction-card.md](instruction-card.md); judged here only for its place
   in the grid).
6. **Glance at fleet health** (ExecutorSummary), the org chart and the plugin
   panels (Promotion Monitor) as secondary dashboard views.

## 2. Elements and states

### 2.1 Page frame

- **DASH-1** The dashboard renders in the app frame with the shared top bar
  and the single-row status/footer bar; the top bar's height, background,
  border and icon buttons are identical to the home page's
  (`shell` group; [TDP-AREQ18](../../WebUI-Task-Details-Page.md#tdp-areq18-the-top-bar-is-one-decluttered-row-shared-by-every-page)).
  Any deviation must be named in the review as a defect of the dashboard, not
  of the shell.
- **DASH-2** Order inside the scroll area, top to bottom: fleet launch notices
  (only when present), draft card(s) (full width, never gridded), the filter
  bar 16 px under the draft card (a section gap: its frame and the filter
  selects' edges were 4 px apart), the task cards grid, then the session
  cards grid, then the paging line
  ([Filter Bar](../../WebUI-PRD.md#filter-bar),
  [Sessions beside tasks](../../WebUI-PRD.md#sessions-beside-tasks)).
- **DASH-3** Page padding 16 px at 900/1280, 24 px at ≥ 1600; the content
  column is not capped (the grid gains columns), but a single hero card's
  prose lines stay ≤ 75 ch (§4).

### 2.2 Filter bar (`TaskFeedHeader`, `FilterSelect`)

- **DASH-4** One row: repository, status, order. Each control shows its
  current value as text ("All repos", "All", "Newest"), an indicator (repo
  mark, status dot) and a chevron that reads as a dropdown. At rest each has a
  visible boundary ≥ 3:1 against the page (WCAG 1.4.11).
- **DASH-5** A filter whose value is not the default is visibly **active**
  (brand-tinted fill or border plus the value text), distinguishable in a
  greyscale screenshot ([Filter Bar](../../WebUI-PRD.md#filter-bar):
  "filters highlighted when active").
- **DASH-6** The repository mark is a ≥ 16×16 px tile with a ≥ 10 px glyph
  (today 7 px — fails); the status dot ≥ 6 px and paired with the status text.
- **DASH-7** The opened list (today a native `<select>`) uses the shared popup
  surface of
  [WUI-AREQ2](../../WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page) if
  it is custom; a native list is acceptable only if the control at rest meets
  DASH-4/5. Either way the capture must show it open (§9).
- **DASH-8** When the filters hide every card: a one-line "No sessions match
  these filters" with a **Clear filters** button, never the "No tasks / Get
  started" empty state.

### 2.3 Task card (`TaskCard`), tiers and phases

Implements [Adaptive Card Sizing](../../WebUI-PRD.md#adaptive-card-sizing),
[Phase-Specific Content](../../WebUI-PRD.md#phase-specific-content),
[Task Feed Cards](../../WebUI-PRD.md#task-feed-cards),
[Task States](../../WebUI-PRD.md#task-states).

- **DASH-9** Tier by active-task count: 1 → **hero** (full row, title 18 px
  bold, meta 12 px, phase panels, 8 activity lines), 2–3 → **expanded**
  (15 px semibold, 11 px meta, phase panels, 5 lines), ≥ 4 → **compact**
  (13 px semibold, ≥ 11 px meta, inline phase badge, 3 lines). The tier is
  recognisable from a screenshot by title size and panel presence.
- **DASH-10** Card anatomy, in this order: status glyph + title (≤ 2 lines,
  `line-clamp`), status pill + agent + "what to notice", one metadata line
  (repo · branch · time · change summary `N files +A −D` · badges), progress
  bar + current milestone, executive summary (≤ 120 chars, truncated in
  compact with full text in `title`), **exactly 3** fixed-height activity rows
  for active cards (hero/expanded per DASH-9), actions right-aligned at the
  foot ([Task Card Live Activity Display](../../WebUI-PRD.md#task-card-live-activity-display)).
- **DASH-11** A field with no data is absent (no "—", no empty pill, no
  invented milestone). An active card's activity block always keeps the
  height of its three rows and never shows "Waiting for agent activity":
  before the session's first event the rows are blank placeholders; its
  height is constant as rows scroll.
- **DASH-12** **Phase badge** (Research / Planning / Implementation /
  Review): a pill with label text; its colour family must **not** reuse the
  input-state colours (amber = blocked, cyan = feedback). Today the Feature
  Catalog panel title and planning use amber — fails.
- **DASH-13** **Progress bar:** blue fill (`--status-active` is orange and
  cyan is feedback; the PRD fixes blue). The track may be subtle, but the
  fill must be ≥ 3:1 against the track. Height 6 px compact, 8 px hero,
  with the `completed/total` count in its `title`. Clicking opens the
  Task Progress Viewer **anchored below the bar** as the top bar's pie does
  ([TDP-AREQ19](../../WebUI-Task-Details-Page.md#tdp-areq19-the-pie-opens-an-anchored-progress-popup-headed-by-the-branch-name)),
  not a centred modal (today a modal variant exists — fails).
- **DASH-14** **Research threads panel:** each thread one line, status dot
  (active pulses, completed static), query truncated with tooltip, "+N more"
  line; clicking a thread opens its session.
- **DASH-15** **Feature catalog panel:** a stacked status bar
  (proposed / approved / in progress / completed) with a legend or counts in
  text, and the top features with their priority (`P1`…); status colours per
  [Feature-Catalog-WebUI.md → WebUI Integration](../../Feature-Catalog-WebUI.md#webui-integration)
  (grey proposed, blue approved, cyan in progress, green completed).
- **DASH-16** **Milestone timeline panel:** every milestone with a status dot;
  completed struck through and muted, in progress pulsing and highlighted,
  pending dimmed, failed red with a ✕ glyph.
- **DASH-17** **Input states:** _blocked_ — amber border (≥ 3:1 against the
  page), amber "Needs input" chip with the question preview, sorted first;
  _feedback_ — subtle cyan chip; _normal_ — standard border. Blocked must be
  identifiable in greyscale (chip text + glyph).
- **DASH-18** **Completed / merged:** a compact two-line card (glyph · title ·
  actions / repo · branch · agent · time · change summary), dimmed surface,
  title still ≥ 4.5:1. **Failed:** compact with the failed status pill and
  the failure reason in text, no left-edge accent (Design-System.md, "Borders", rule 7).
- **DASH-19** **Actions** (Share, Stop, Cancel; Stop only while running):
  ≥ 24 px tall, ≥ 12 px label, one shared icon-button/ghost-button style;
  Stop's destructive hover is red; focus ring visible.

### 2.4 Session card (`SessionCardView`, also `LiveSessionCard`)

- **DASH-20** Same frame, anatomy and tiers as the compact task card
  (the code says so: "the look is the TaskCard's"); both rendered side by side
  in `components` captures must be indistinguishable in frame, padding, type
  sizes and pill style.
- **DASH-21** Title is the prompt; else the `--description`; else the fleet
  server; else "Agent on host" ([WDASH-AREQ1](../../WebUI-PRD.md#wdash-areq1-the-dashboard-lists-every-session-the-server-knows-statusdelivered)).
  Long prompts clamp to 2 lines; long paths in activity rows truncate in the
  middle or end with an ellipsis, never overflow the card.
- **DASH-22** States each have a story and are distinguishable by glyph and
  pill text, not colour alone: provisioning, queued, running, paused,
  stopping, completed, failed, cancelled, awaiting input, bound to an account,
  waiting out a rate limit. **Running and completed share emerald today** —
  the glyph (pulsing dot vs ✓) must carry the difference and must be ≥ 8 px.
- **DASH-23** Badges on the metadata line (origin/host, priority, warmth,
  account, waiting count, merged, cost chip): each ≤ 1 line, ≥ 11 px, with a
  `title`; at most one row of badges — overflow becomes "+N".
- **DASH-24** **Selected (keyboard):** border + the focus ring (3 px
  `--focus-ring-width`, 6 px in large-screen mode) in `--border-active` and
  nothing else — no hard-coded cyan glow
  (`rgba(0,255,247,…)`) in either theme; mouse click does not show it
  ([Task Feed Cards](../../WebUI-PRD.md#task-feed-cards): "blue border ONLY
  when selected via keyboard").
- **DASH-25** "Loaded the newest N of M sessions" + **Show more** is centred
  under the grid; the button is a recognisable secondary button
  (≥ 28 px tall, 12–14 px label, visible border).

### 2.5 Dashboard states

- **DASH-26** **Populated** (Default story): draft + filter bar + grid.
- **DASH-27** **Empty:** an illustration-free empty state with heading (14 px
  semibold, `--text-primary` — today `text-gray-900`, invisible in dark,
  fails), one sentence, and the primary action (focus the draft / New
  conversation). Vertically placed in the upper third, not mid-screen.
- **DASH-28** **Loading:** skeleton cards in the grid shape (3 × card height,
  shimmer off under reduced motion), the header and filter bar already
  rendered; no layout jump > 8 px when data arrives.
- **DASH-29** **Error:** a one-line inline error above the grid with Retry;
  the last good list stays (same rule as
  [TDP-AREQ12](../../WebUI-Task-Details-Page.md#tdp-areq12-the-sessions-sidebar-never-silently-empties)).
- **DASH-30** **Many items:** 50 cards render without overlap; the paging line
  is reachable; scroll rail per TDP-AREQ23 (hidden until hover).
- **DASH-31** **Undelivered inventory and Managers strip** — specified
  ([FM-AREQ44](../../Manager-Agent.md#fm-areq44-the-undelivered-inventory),
  [Managers Strip](../../WebUI-PRD.md#managers-strip)) but not built; when
  built they sit above the task grid as one row each and follow DASH-20's
  frame. Not judged until they exist.

### 2.6 The maximized sidebar's card grid

- **DASH-32** Below the card breakpoint the sidebar is rows (LSB). At and above
  it (code: 600 px container width; spec default: 480 px — see §audit) every
  top-level block becomes a card: two columns at ~640 px, three at ~960, four
  at ~1280, `gap` 12 px, padding 12 px.
- **DASH-33** **One card family:** session cards are `LiveSessionCard`
  (DASH-20). Conversation, branch and History cards today are rows inside the
  card frame with `p-1` — they must have the same outer padding (12–16 px),
  title size (13 px semibold) and header structure (pie · title · count of
  [WHOME-AREQ8](../../WebUI-PRD.md#whome-areq8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count))
  as a session card, so a mixed grid reads as one family.
- **DASH-34** Group headings (Manager conversations, Active Branches,
  History) span the full grid width above their cards, in the LSB heading
  style; cards never interleave across groups.
- **DASH-35** Cards in one grid row align their top edges (`items-start` is
  allowed) and no card is narrower than 280 px; no horizontal scroll at any
  width.
- **DASH-36** Maximizing animates the width in ≤ 150 ms and the reflow
  produces no intermediate frame with overlapping cards; the URL is unchanged
  (WHOME-AREQ3). With motion off (Design-System.md § Motion) the change is instant.
- **DASH-37** The selected (route's) session card shows the selected style of
  DASH-24 in the grid as well; the nested-selected case highlights the
  ancestor card and expands it to show the row.

### 2.7 Secondary dashboard views

- **DASH-38** **ExecutorSummary** (top-bar fleet badge): `available/total`
  in mono ≥ 12 px plus per-OS mini badges; status colour paired with the
  number. Its dropdown uses the popup surface, rows ≥ 28 px, empty state "No
  executors" in `--text-muted` (fixed to ≥ 4.5:1). "No executors" means the
  summary was read and counts none: a summary that cannot be read shows
  "Executors unavailable" on the badge and in the dropdown, never the empty
  state. Today it uses `gray-300/
400/500` and `gray-800` hover — replace with tokens (light theme fails
  otherwise).
- **DASH-39** **OrgChartPageView**: in the app frame (title "Org & Heartbeat" in
  the top bar as the `h1`), content heading 24 px bold `h2`, summary `<dl>` on
  one wrapped line, topology graph, escalation highlight, spend/breaker gauge,
  heartbeat timeline, inspection drawer. States: live, zero-human unobserved,
  tripped breaker (red gauge + text "tripped"), escalation highlighted
  (path ≥ 3:1 against other edges, plus thicker stroke), no workspaces (empty
  state with action), load error (inline error + Retry).
  ([Workspace-Templates.md → WebUI Org-Chart](../../Workspace-Templates.md#webui-org-chart-and-heartbeat-view)).
- **DASH-40** **Promotion Monitor panel** in the panel grid: a full-row table
  (`span: "row"`), header row sticky, numeric columns right-aligned in mono,
  status cells with glyph + colour; states real snapshot, filtered (PR red /
  green), one cell (narrow box: table scrolls horizontally inside its box,
  never overflows the grid), sessions on hub, empty, loading, forge error,
  hub unreachable, overflow. Inbox items reuse the inbox row style of
  [status-bar.md](status-bar.md); the TUI band is judged for parity of content
  only.
- **DASH-41** **The card's phase badge** (`TaskCard`; the separate
  `TaskPhaseIndicator` was removed, 2026-11-24): Research → Planning → Implementation →
  Review → Complete, current phase highlighted with label, completed filled,
  future outlined; hidden for simple tasks. Readable at 900 px (labels may
  collapse to icons with tooltips below 360 px of container).
- **DASH-42** **MilestoneTracker / TaskProgressViewer / FeatureCatalog**
  (`MilestoneProgressBar` and `MilestonesViewer` were removed, 2026-11-24:
  a card's progress opens `TaskProgressViewer`): blocked milestone uses red/amber **and** a ⚠ glyph;
  "detail" variants list milestones with ≥ 24 px rows; FeatureCatalog's graph
  nodes ≥ 32 px tall, priority badge draggable with a grab cursor and visible
  focus, the detail sidebar divider ≥ 4 px hit area
  ([Feature-Catalog-WebUI.md](../../Feature-Catalog-WebUI.md#inline-priority-control)).
- **DASH-43** **HeroCard** (feed): elapsed time and Stop are visible without
  hover while running (today `opacity-0` until hover — an affordance hidden
  from a screenshot and from touch); docked variant pinned to the bottom with
  the popup/elevated surface and a 1 px border.

## 3. Layout and density

| Width | Dashboard grid (320 px min col, gap 12) | Hero card             | Sidebar card grid (maximized, other sidebar normal) |
| ----- | --------------------------------------- | --------------------- | --------------------------------------------------- |
| 900   | 2 columns                               | full row, 1 column    | 2 columns                                           |
| 1280  | 3 columns                               | full row; panels 2-up | 3 columns                                           |
| 1600  | 4 columns                               | full row; panels 3-up | 4 columns                                           |
| 1920  | 5 columns                               | full row; panels 3-up | 4 columns (max), cards widen                        |

- **DASH-44** At 1600 × 1000 the Default dashboard shows ≥ 2 full rows of
  compact cards below the draft card and filter bar (≥ 8 cards) without
  scrolling.
- **DASH-45** Vertical content budget per compact active card: ≤ 168 px
  (title 2 lines 40 + status 20 + meta 18 + progress 16 + 3 activity rows ×
  16 + actions 26); the card's height adds the executive summary's single
  compact line (DASH-10) and DASH-46's padding and section gaps. A completed
  compact card ≤ 64 px. Cards in one row of a uniform state
  have equal heights (±2 px).
- **DASH-46** Inner padding 16 × 12 px (`px-4 py-3`), section gaps inside a
  card 6 px, card radius 8 px; consistent across task, session and sidebar
  cards (DASH-20, DASH-33).
- **DASH-47** Left text edges inside a card align: the status pill line, the
  metadata line, progress and activity rows share one indent (the title
  text's start, 20 px), as today's `pl-5`; the glyph hangs in the gutter.
- **DASH-48** The filter bar's left edge aligns with the grid's left edge and
  the draft card's; its height 28–32 px.
- **DASH-81 The launcher is an input.** The draft card (the launcher) is the
  page's main input, drawn as the task page's composer is: the input fill
  and the ≥ 3:1 control edge, brand while typing or selected (CARD-1). Its
  repository and branch selects, the agent picker, Arena at rest and the
  options button are ghost controls (a hover fill and a focus ring, no edge
  of their own); the one rule between the prompt and its toolbar stays.
  The repository and branch selects hug their value (or placeholder), so
  each chevron sits right after its label; the box widens only while the
  reader types to filter (at most 9 rem).
- **DASH-49** No text clipping or overlap at 900 px in any card state;
  long branch/repo names truncate with ellipsis and keep a `title`.

## 4. Typography

- **DASH-50** Roles (minimums; the design may go up, not down):
  hero title 18 px/700; expanded title 15 px/600; compact title 13 px/600;
  card metadata, badges, pills, activity rows **≥ 11 px** (today 10 px —
  fails); filter controls and action buttons **≥ 12 px** (today 10 px —
  fails); panel titles (Research Threads, Milestones) 11 px/600 uppercase
  tracking ≤ 0.04 em or 12 px/600 sentence case — one choice for all panels;
  page heading (Org chart) 24 px/700; numbers and paths JetBrains Mono, prose
  Manrope.
- **DASH-51** Line height: titles 1.3, metadata 1.4, activity rows fixed
  16 px (≥ 11 px text), prose (executive summary, research query) 1.5.
- **DASH-52** Measure: the hero card's executive summary and any prose panel
  ≤ 75 ch (target 66); compact cards truncate rather than wrap the summary.
- **DASH-53** Separators in metadata are a middle dot with 4 px spacing in
  `--text-muted`; no stray double separators when a field is absent.

## 5. Colour and contrast

- **DASH-54** Tokens only: card surface `--surface-card` (or the page
  background with a `--border-default` boundary, per the one-background
  direction), hover `--surface-hover`, boundaries `--border-default`,
  selection `--border-active`. Hard-coded `white/[…]`, `gray-*`, `zinc-*`,
  `text-white/40`, `text-green-600` in TaskCard, SessionCardView, FilterSelect,
  ExecutorSummary must be replaced: in light theme `bg-white/[0.05]` on
  `#ffffff` produces cards with **no visible boundary** (fails 3:1).
- **DASH-55** Text contrast ≥ 4.5:1 on the card surface for all text,
  including the agent name (today `text-white/40` ≈ 3.2:1 — fails), the
  timestamp (`zinc-400`), and `--text-muted` (dark `#475c85` is 2.6:1 —
  fails until the token is fixed by the WebUI brief).
- **DASH-56** Filter control boundaries, progress fill vs track, and the
  status pills and "Needs input" banner that carry the waiting, failed and
  paused states (no left-edge accents (Design-System.md, "Borders", rule 7)): ≥ 3:1 against adjacent
  colours in both themes.
  Card boundaries are the structural hairline (`--border-default`,
  1.2–1.7:1; Design-System.md, "Borders"): a card is identified by its
  raised fill, its title and its hairline, and its bordered buttons stay
  the only strong edges inside it.
- **DASH-57** Colour semantics, one meaning each, from the status tokens
  (Design-System.md § Status, through `status-tone.ts`): running blue
  (`--status-active`), queued or starting violet, waiting or blocked amber,
  paused slate, stalled orange, failed red, done green (with glyph). A colour is never the only carrier: every state
  has text or a glyph.
- **DASH-58** Status pill text on its tinted fill ≥ 4.5:1 (e.g. `emerald-300`
  on `emerald-500/10` over the dark card passes; in light it must switch to
  the `-700` shades).

## 6. Interaction states

- **DASH-59** Whole card is a click target opening the task-details page;
  the title is the real link (middle-click opens a new tab); inner buttons
  (actions, progress bar, research thread, filter) stop propagation.
- **DASH-60** Hover: card border goes from `--border-default` to a stronger
  shade (+1 step) within 150 ms; no glow in light theme; no layout shift.
- **DASH-61** Keyboard: the grid is one tab stop with ↑/↓ (and ←/→ across
  columns) moving the selection; Enter opens; the selected card scrolls into
  view; the live region announces it; the focus ring (3 px
  `--focus-ring-width`, 6 px in large-screen mode) in `--border-active`,
  ≥ 3:1. The footer shows "↑↓ Navigate • Enter Select Task"
  ([Keyboard Shortcuts Footer](../../WebUI-PRD.md#keyboard-shortcuts-footer)).
- **DASH-62** Targets: action buttons ≥ 24 × 24 px, filter controls ≥ 28 px
  tall, progress bar hit area ≥ 16 px tall even when the bar is 6 px,
  research-thread lines ≥ 20 px.
- **DASH-63** Disabled actions (e.g. Stop while stopping): 50 % opacity plus
  `cursor-not-allowed` and a tooltip saying why.
- **DASH-64** Motion: running dots pulse at the slower period of
  [WHOME-AREQ8](../../WebUI-PRD.md#whome-areq8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count);
  activity rows scroll up in ≤ 200 ms; at most one pulsing element per card;
  with motion off (Design-System.md § Motion) nothing pulses, shimmers or slides.

## 7. Themes

- **DASH-65** Dark: cards distinguishable from the page by a border at ≥ 3:1
  or a tonal step; selected glow, if any, uses `--brand-glow` only.
- **DASH-66** Light: white page, cards on `--surface-elevated` with the
  structural hairline (`--border-default` `#d9dfe8`, ≥ 1.2:1 on the card
  fill); no glow; status pills use darker text
  shades; amber blocked border uses `--status-warning` `#ca8a04`.
- **DASH-67** Every story in §9 is captured in both themes; a defect seen in
  one theme only is still a fail.

## 8. Anti-patterns that fail the review

- **DASH-68** Any text under 11 px on a card or filter (the 7 px repo mark,
  10 px metadata, 9 px compact phase badge).
- **DASH-69** Cards without a visible boundary in light theme; glow or
  `white/x` overlays leaking into light.
- **DASH-70** The empty state's heading invisible (dark text on dark).
- **DASH-71** Two card styles in one grid (rows-in-a-box beside session
  cards in the maximized sidebar; task vs session cards differing in padding
  or type).
- **DASH-72** Amber used for a phase or panel title, competing with
  "blocked".
- **DASH-73** Progress opening a centred modal instead of the anchored
  popup; a full-screen overlay from any dashboard control.
- **DASH-74** Activity rows that change card height, show placeholders, or
  jump when an event arrives.
- **DASH-75** Hover-only affordances (HeroCard timer/Stop, actions that
  appear only on hover) — anything a reviewer cannot see in a still capture.
- **DASH-76** Running and completed indistinguishable in greyscale.
- **DASH-77** Horizontal page scroll at 900 px; a plugin table overflowing
  its box.
- **DASH-78** Filters that look like plain text (no boundary, no chevron);
  an active filter indistinguishable from the default.

## 9. Review groups and captures

Sizes `900`, `1280`, `1600`, `1920` (height 1000); themes `dark`, `light`.
Page stories at all four sizes; component stories at `1280` unless noted.

### `states-dashboard` (primary)

| Story id                                                                        | Sizes      |
| ------------------------------------------------------------------------------- | ---------- |
| `pages-dashboard--default`                                                      | 900–1920   |
| `pages-dashboard--empty`                                                        | 900, 1600  |
| `components-taskfeed-taskfeedheader--default`                                   | 1280       |
| `components-taskfeed-taskfeedheader--with-status-filter`                        | 1280       |
| `task-feed-taskcard--grid-1-task`                                               | 1280, 1920 |
| `task-feed-taskcard--grid-2-tasks`                                              | 1280       |
| `task-feed-taskcard--grid-3-tasks`                                              | 1600       |
| `task-feed-taskcard--grid-6-tasks`                                              | 900, 1600  |
| `task-feed-taskcard--all-states`                                                | 1600       |
| `task-feed-taskcard--phase-comparison`                                          | 1600       |
| `task-feed-taskcard--hero-research`, `--hero-planning`, `--hero-implementation` | 1280       |
| `task-feed-taskcard--compact-running`, `--compact-completed`                    | 1280       |

### `components` (cards across contexts)

Session card states side by side with the task card and the sidebar's cards:
`components-sessioncard--active-with-three-activity-rows`,
`--active-with-zero-activity-rows`, `--queued-session`, `--paused-session`,
`--completed-session`, `--failed-session`, `--cancelled-session`,
`--stopping-session`, `--provisioning-session`, `--long-prompt-truncated`,
`--session-with-long-file-path`, `--session-on-feature-branch`,
`--mixed-activity-types`, `--bound-to-an-account`,
`--waiting-out-a-rate-limit-after-a-switch` (1280); with
`task-feed-taskcard--compact-running` and
`components-workspacesidebar--width-960` for DASH-20/33. Parts:
`task-details-milestonetracker--in-progress`, `--with-blocked-milestones`,
`--all-completed`, `--early-stage`;
`pages-taskdetails--pie-popup`;
`task-details-featurecatalog--early-research`, `--prioritized`,
`--in-progress`, `--interactive`, `--empty`;
`task-details-herocard--running`, `--docked-running`, `--completed`,
`--docked-completed`, `--long-elapsed-time`, `--without-stop-button`.

### `sidebars` (card-grid half; with LSB's list half)

`components-workspacesidebar--width-320` (rows, reference),
`--width-640`, `--width-960`, `--width-1280`, `--full-screen`, `--in-page`
(1600/1920); `pages-home--left-sidebar-maximized` (all sizes);
`pages-home--many-branches` (1600).

### `shell`

`pages-dashboard--default` beside `pages-home--new-conversation` and
`pages-taskdetails--default` at 1600: top bar, footer, background identical.

### `secondary-pages` (dashboard-family views)

`pages-org-chart--department-owner-live`, `--zero-human-unobserved`,
`--tripped-breaker`, `--escalation-highlighted`, `--no-workspaces`,
`--load-error` (1280, 1920);
`promotion-monitor-web-panel--real-snapshot`, `--real-filtered-pr-red`,
`--real-filtered-pr-green`, `--real-one-cell`, `--hand-sessions-on-hub`,
`--hand-empty`, `--hand-loading`, `--hand-forge-error`,
`--hand-hub-unreachable`, `--hand-overflow` (1280, 1600);
`promotion-monitor-on-the-analytics-screen--reference-tiles`, `--full-row`,
`--one-cell`; `promotion-monitor-inbox-items--all-from-real-snapshot`,
`--session-awaiting-input`; `promotion-monitor-tui-band--real-wide`,
`--real-narrow` (parity only);
`components-layout-executorsummary--empty`, `--single-os`, `--multi-os`,
`--partial-availability`, `--all-unavailable` (900).

### `popups`

The filter bar's three lists open; the progress popup opened from a card;
the ExecutorSummary dropdown — all need popup-open stories (below).

### Missing stories (the capture-tooling agent adds them)

- (Done 2026-11-26: the pie popup's Sessions view is
  `pages-taskdetails--pie-popup-sessions`; the breakpoint edge is
  `components-workspacesidebar--width-560` and `--width-600`; the executor
  summary's dropdown open is `components-layout-executorsummary--multi-os-open`.)
- `pages-dashboard--show-more` (60 sessions): Show more appears when the
  hub's total exceeds the loaded page; the story providers' session list
  serves every session at once, so it needs a paged stand-in session list.
- `pages-dashboard--one-task-hero`, `pages-dashboard--three-tasks-expanded`,
  `pages-dashboard--many-tasks-compact`: a tasks fixture (the page fixture
  has no tasks, so no tier is visible).
- `pages-dashboard--loading` and `--load-error`: the dashboard's stand-in
  reads answer synchronously from the fixture; they need an asynchronous,
  failing read mode.
- `pages-dashboard--filters-match-nothing`, `--keyboard-selected`,
  `--blocked-first` (an awaiting-input card sorted first): plays over the
  filter bar and the keyboard.
- Popup-open: `components-taskfeed-taskfeedheader--repo-list-open`,
  `--status-list-open` and `task-feed-taskcard--progress-popup-open`: those
  component stories are hand-written props (on the WTA-AREQ10 rule-6
  allowlist); the popups come as `pages-dashboard--*` plays instead.
- `components-workspacesidebar--full-screen-nested-selected` (see
  [left-sidebar.md](left-sidebar.md)).

### Target and stop criteria

- **DASH-79** Target rating ≥ 8/10 for `states-dashboard`, the card half of
  `sidebars` and `components`; ≥ 7.5 for `secondary-pages` in this campaign.
- **DASH-80** Stop when: every DASH requirement above passes on the captures
  in both themes; no anti-pattern (§8) is present; remaining notes are minor
  or subjective; every state listed in §2 has a capture (missing stories
  added). Escalate to the operator with screenshots after 4 rounds below
  target.
