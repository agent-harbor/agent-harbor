<!-- cspell:words topbar hte cardless keycap keycaps Keycaps sessionbreadcrumbs visibile breadcrumps harmburger autohide -->
<!-- cspell:ignoreRegExp /[a-z0-9]+(-[a-z0-9]+)*--[a-z0-9-]+/g -->

# Top bar — design brief (prefix `TOP`)

Inherits [WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target,
shell, `WUI-HF-n` human-factors rules, evaluation criteria, report format).
Surface (a) of the campaign: the shared top bar of the home, Manager
conversation and task details pages, the activity strip on its top edge, and
every popup the bar opens. The cross-surface popup rules are in
[modals-and-popups.md](modals-and-popups.md); this brief adds what is
specific to the bar.

Components: `PageTopBar`, `TopBarIconButton`, `TopBarSearch`
(`webui/shared/src/components/task-details/PageTopBar.tsx`),
`bar-icon-button.ts`, `TaskDetailsSidebarToggleButton` (`TaskDetailsShell`),
`HamburgerMenu`, `PageWorkspaceSwitcher`/`WorkspaceSwitcher`, `ProgressDot`,
`TaskProgressViewer`, `PriorityLight`/`TaskPriorityLight`,
`SessionBreadcrumbs` and `ActiveAgentsPill`, `ShareControl`,
`OpenInIdeButton`, `ActivityStrip`; on the dashboard and secondary pages the
app layout's `Navbar`. The shared session's follower seek control
(`SharedSessionTimeline`) draws the same `ActivityStrip`, over the
recording's moments. Removed (2026-11-24): `GlobalSearchPanel` (replaced by the
search box's completion popup, TDP-AREQ20) and `NotificationPanel` (replaced
by the status bar's inbox, TDP-AREQ21); (2026-11-26) `AccountMenu`, which
no route mounted (TOP-36); (2026-11-27) `SessionTimelineScrubber`, the
earlier timeline, once the shared session moved onto `ActivityStrip`.

## 1. Purpose and top workflows

The top bar orients the operator (which workspace, which branch/session, how
far along, how urgent) and holds the few global actions that do not belong to
a column. It must be calm: the operator found it "overcrowded by agent edits"
(TDP-AREQ18). Top workflows:

1. **Know where I am**: workspace › progress › priority › title, and who is
   working (active agents) — at a glance, without opening anything.
2. **See when the task was active or idle and jump to a moment**: hover or
   click the activity strip; follow an event's link; scrub the TUI / scroll
   the GUI to a time.
3. **Change priority** in two clicks (or keyboard) from the chevrons.
4. **Open progress**: the pie's popup with the branch name (copyable) and the
   [Milestones | Sessions] switch.
5. **Search** specs, tasks and sessions with ⌘K / Ctrl+K and a completion
   dropdown.
6. **Share / download / open in an IDE**; **navigate anywhere** through the
   hamburger menu; **switch workspace**; **show, hide or maximize** either
   sidebar.

## 2. Elements and states

Slot order is fixed by the
[Header model](../../WebUI-Task-Details-Page.md#header-model-shared-by-tdp-areq2-5-6-8-9-18).
"Branch pages" are the task details page (a branch or a session); a Manager
conversation and the new-conversation page show only the "every page" slots
([TDP-AREQ18](../../WebUI-Task-Details-Page.md#tdp-areq18-the-top-bar-is-one-decluttered-row-shared-by-every-page)).

### 2.1 The bar

- **TOP-1** One row, 44 px, under a 10 px top edge (54 px in all) on every
  page of the shell, with or without the strip (the edge keeps its height on
  the home and conversation pages). Background `--surface-section`, one
  1 px `--border-subtle` bottom border, no shadow, no blur.
- **TOP-2** Slots left to right: left toggle, hamburger, workspace switcher
  (with its counters, TOP-60), title, pie†, priority†, active agents†, separator†, Share, Open in IDE†,
  search, a 1 px separator, right toggle († branch pages only). No other
  element appears in the row: no progress bar, no "N/M" count, no copy
  button beside the title, no chips (starting point, agent, cost, runway,
  handle, upgrade), no inbox bell, no Portal/Account-limits links
  ([TDP-AREQ6](../../WebUI-Task-Details-Page.md#tdp-areq6-portal-and-account-limits-take-no-top-bar-space)).
- **TOP-3** No control paints over another or over the title at any width
  ≥ 360 px; the title is the only `flex-1 min-w-0` element and truncates
  first; no absolute positioning in the row
  ([TDP-AREQ9](../../WebUI-Task-Details-Page.md#tdp-areq9-header-controls-never-overlap)).
- **TOP-67 Spacing and edges.** The bar follows the border rule
  ([Design-System.md, "Borders"](../Design-System.md#borders)): its one
  bottom rule (TOP-1) is the only line between the bar and the page — no
  column header, tab bar or toolbar under it draws a second rule or frame
  edge within 8 px of it. The trailing controls (`PageTopBar`'s `actions`
  slot and the `Navbar`'s primary nav) sit **8 px apart**, so two bordered
  controls (Settle or Reopen and the search box on the conversation page,
  the executor-fleet button and the search box on the `Navbar` pages) never
  draw edges 2–4 px apart; the search box to the right separator is 8 px
  too. Icon buttons without a frame (Share and Open in IDE, the crumb
  buttons) keep their tight 2 px clusters. Key caps — the search box's
  `⌘K` / `Ctrl K` and every status-bar hint key — are the one `.kbd` style:
  a 11 px mono label on a tonal fill, no edge.
- **TOP-68 The menu sits evenly between its neighbors, as the eye sees
  it.** The operator, 2026-11-24 (verbatim): "The chevron before the
  workspace in the top bar appears a bit too far from the hamburger menu on
  its left. I think the space around the menu should be equal with regard to
  the sidebar button on the left and the chevron on the right", and, after a
  fix that measured button boxes, "The chevron in the top bar is still far
  from the hamburger menu." The gaps are measured between what is
  **visible**: from the left toggle's pressed fill (its state whenever the
  left sidebar is shown; its glyph when it is not) to the menu's glyph, and
  from the menu's glyph to the workspace crumb's ▾ (TOP-65). Then, the
  operator, 2026-11-24 (verbatim): "slightly increase the distances between
  the sidebar button, the harmburger menu and the workspace picker
  chevron." Both are **18 px** at every width (equal within 1 px, each
  17–20 px). The menu is the bar's 28 px icon button
  (TOP-7), its glyph 6 px inside its box like the toggles'; the spacing
  tokens `topbar-toggle` (10 px, between the toggle's and the menu's boxes)
  and `topbar-leading` (6 px, between the menu's box and the crumb) and the
  crumb's 2 px of padding before its ▾ make the two visible gaps equal once
  the glyphs' own insets (about 2 px in a 16 px icon, 2.25 px in the 12 px ▾)
  are counted. With the left sidebar hidden the first gap is measured from
  the toggle's glyph and is wider by the toggle's 6 px inset. `PageTopBar`
  applies the tokens to its `left` and `crumbs` slots, so every page with
  its own top bar (task, home, conversation, workspace index) and every page
  in the shell's `Navbar` gets them; the window-controls inset (TOP-57)
  only moves where the toggle starts. The `TopBarSpacing` story renders the
  shell's own bar (`AppShellView` in the story frame) at two widths and
  under each OS's window controls, and measures the glyphs' and the fill's
  drawn boxes, not the buttons', and fails when the two differ by more
  than 1 px or either leaves 17–20 px.
- **TOP-4** Every control's vertical centre is on the row's axis (± 0.5 px);
  icon glyphs are 16 px in 28 px buttons and 14 px in 24 px crumb buttons;
  stroke width 2 px everywhere in the bar (the priority chevrons may be
  2.5 px, "a bit bolder", TDP-AREQ5).
- **TOP-57 Window controls (desktop app).** Under
  `data-window-controls="start|end|both"` (the desktop app on every OS,
  WUI-SH-9; the operator, 2026-11-24: "we draw the entire window, but we
  leave room for the window control buttons and we let the desktop system
  to draw them") the row keeps `--window-controls-inset-start` free at its
  start (macOS's traffic lights: 80 px) and `--window-controls-inset-end`
  free at its end (Windows' and Linux's minimize / maximize / close), with
  its controls centred on `--window-controls-center-y`. The macOS case:
  the row's first control starts at 80 px (the lights end at about 70 px,
  then a 10 px gap) instead of the 12 px padding, and the lights are
  centred on the row's axis (`--window-controls-center-y`, 32 px = 10 px
  edge + half the 44 px row; `trafficLightPosition` `{ x: 16, y: 25 }`).
  Nothing — a control, the title, a strip tick — is under the window
  controls.
- **TOP-58 Drag area.** In that mode the bar (`.window-titlebar`) is the
  window's drag area (`-webkit-app-region: drag`; a double click zooms the
  window as a title bar does), and every interactive element in it is
  `no-drag`: buttons, links, inputs, menus and their triggers, the activity
  strip, and every popup or dialog over the bar. A control that cannot be
  clicked because the window moves instead is a defect.

### 2.2 Sidebar toggles

- **TOP-5** Two 28 px icon buttons, the left at the row's start, the right
  at its end after a 1 px separator. States: hidden (rest), shown (pressed:
  brand glyph), maximized (pressed + a distinct glyph or indicator, e.g. the
  panel icon filled), other-maximized (rest). Tooltip/label states the
  gesture: "Hide sidebar (double-click or Shift+Enter to maximize)"
  ([WHOME-AREQ3](../../WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it)).
- **TOP-6** The left toggle sits horizontally inside the left sidebar's
  column when that sidebar is shown, the right toggle inside the right
  sidebar's column (alignment across columns).
- **TOP-66 Both toggles on every page, at the same places.** The operator,
  2026-11-24: "The sidebar buttons should remain drawn in the top bar, so the
  top bar contents don't move around when the user moves between screens.
  When a particular page doesn't have a right sidebar, we can gray its button
  out." Every page in the shell — the pages with their own `PageTopBar`
  (task, home, conversation, workspace index) and every page in the shell's
  `Navbar` (settings, arena, leaderboard, marketplace, dashboard, org chart,
  portal, admin, …) — draws the left toggle at the row's start (before the
  hamburger) and the right toggle at its end after the 1 px separator
  (TOP-2, TOP-5). A page without a right sidebar (WUI-SH-11) draws the right
  toggle disabled: the bar buttons' shared disabled style (muted glyph, no
  hover fill, `cursor-not-allowed`), not pressed, with the tooltip "This page
  has no side panel". Neither toggle is ever left out, so moving between
  pages never shifts the hamburger, the crumbs or the search. The user's
  open/closed choice is remembered per sidebar across pages (`ui.sidebar.left`,
  `ui.sidebar.right`; LSB-58).
- **TOP-69 The toggles on narrow windows.** At every width both toggles keep
  their places (TOP-66) and their pressed state shows whether the sidebar is
  shown. Below 808 px a toggle shows its sidebar beside the centre and hides
  the other one; below 584 px it opens its sidebar as a full-screen overlay
  under the top bar (pressed while it is open; a second click, the overlay's
  ×, or Escape closes it), never pushing or squeezing the centre; what the
  width hides is not a choice: widening the window shows the sidebars the
  user had open (only a toggle saves the open/closed choice, TOP-66)
  ([WUI-SH-12](../WebUI-Design-Brief.md#one-layout-on-every-page-wui-sh-10-wui-sh-11);
  the operator, 2026-11-24: "When the screen becomes narrow enough, the
  sidebars should autohide as they do now, but then the their buttons should
  start switching to their full screen version (so they hide the content below
  them when toggled)").

### 2.3 Hamburger menu

- **TOP-7** A 28 px icon button (`aria-label="Menu"`, `aria-expanded`), same
  states as the other bar icon buttons (WUI-HF-8)
  ([TDP-AREQ8](../../WebUI-Task-Details-Page.md#tdp-areq8-the-brand-label-is-a-hamburger-menu-of-every-destination)).
- **TOP-8** Its panel: the shared popup surface, anchored below the button,
  left edges aligned, 4 px gap; sections Dashboard; Portal (with Account
  limits pinned); Analytics; Org & Heartbeat; Settings; the "Theme ▸" row
  and its submenu (TOP-64); group labels 11 px
  600 uppercase; items in the **sans** UI font at the popup item size
  (13 px), 16 px icons, rows ≥ 28 px; the current page marked
  (`aria-current="page"`: brand text + a 2 px leading indicator or a check,
  not only a fill). Today's items are 14 px **mono** with 10 px labels —
  fails WUI-HF-2/HF-3.
- **TOP-9** Keyboard: Enter/Space/↓ open and focus the first link, ↑/↓ wrap,
  Home/End, Escape closes and returns focus, Tab out closes; a route change
  closes it. Max height 70 vh, scrolls inside with the quiet scrollbar.
- **TOP-64 Theme picker.** Below the destinations, after a divider, a
  "Theme ▸" row (the shared `.popup-item`, a palette icon, the current choice
  as its trailing meta text (the theme's name; for `system` the theme it
  shows now, "System → Graphite"), a chevron; `aria-haspopup="menu"`,
  `aria-expanded`) opens a traditional cascading submenu beside the panel
  (a `role="menu"` named "Theme", the shared `.popup-surface`), on the
  panel's right, else its left, its first row level with the row and kept
  inside the viewport (`submenuPosition` in the shared popup-position
  helper). Its items are `menuitemradio`s, the chosen one `aria-checked`
  with a leading brand check in its own 16 px column: "System (dark/light)"
  first (the default, following `prefers-color-scheme`; its meta text the
  theme it shows now, "→ Graphite"), then every theme of
  [Themes.md](../Themes.md), each its name, the editor scheme it is modelled
  on as muted meta text, and a live preview of the UI in that theme
  (`ThemePreview`, 176 px, 6 px rounded: the page and a card, a primary
  button, an input, chips in four status tones, a code line in the syntax
  colours, an added diff line, all as that theme's fills with no frame
  around the preview or its card; the theme scoped to the preview by `data-theme`, plus the
  `light` class for a light-based theme, which app.css's theme blocks also
  key on below the root; no screenshots), in two columns read top to bottom.
  Keyboard, as a native menu: a click, Enter, Space or → on the row opens it
  and focuses the checked item; ↑/↓ move (wrapping), Home/End; Enter or
  Space picks; ← or Escape closes it back to the row; Tab closes the whole
  menu. Hovering the row opens it (without moving focus); hovering another
  entry closes it after 250 ms, so the pointer can cross entries on its way
  in. A pick applies the theme at once, saves the personal setting
  `ui.theme` and keeps the submenu open, so the next theme can be tried.
  The submenu is the shared `ThemeList` in its `menu` layout; the Settings
  page's General tab shows the same component as a grid of radio cards
  ([settings.md SET-51](settings.md)), on the same state, so a choice in
  either is checked in both.
  Where the submenu fits beside the panel on neither side (a phone), it
  opens in place below the row, one column, with the same items and keys
  (hover does not open it there). The page itself does not preview a
  hovered theme: the previews show it. The operator, 2026-11-24: "A theme
  switched can be added to the hamburger menu in the top bar." and "I think
  the theme selector should be drawn as more traditional menu (except
  perhaps on narrow screens) and it can show a grid of small representative
  example of the UI elements under the theme".

### 2.4 Workspace switcher (first crumb)

- **TOP-10** The workspace name as the first breadcrumb item, followed by the
  crumbs' chevron, shown once on the page
  ([TDP-AREQ2](../../WebUI-Task-Details-Page.md#tdp-areq2-one-top-bar-one-breadcrumb),
  [Workspace Navigation](../../WebUI-PRD.md#workspace-navigation)). Trigger
  24–28 px tall, the name at the breadcrumb size, **13 px, 500, sans,
  `--text-primary`** (the operator, 2026-11-24: "I think hte workspace label
  got smaller for some reason as well. Looks a bit wrong now": a change to
  the sans font had left it at 12 px in the icons' quieter grey), max 160 px then
  truncated with a tooltip; a ▾ glyph that reads as a dropdown, drawn on the
  left of the label (TOP-65); a single-workspace deployment shows the name
  without the ▾ and without hover.
- **TOP-65 The ▾ leads the workspace label.** The operator, 2026-11-24:
  "the chevron hinting for the drop down menu for the workspace should be on
  the left side of the workspace label." The ▾ is the first thing inside the
  switcher's trigger, before the initials avatar and the name: `[▾ AG name]`,
  then the counters (TOP-60) after the name. It is part of the trigger (one
  tab stop, one hover fill), not a second button; there is no ▾ after the
  name or after the counters.
- **TOP-11** Dropdown: shared popup, 320 px wide (with the issue and AREQ
  counters beside each name, 256 px left the name about 76 px; design
  campaign, 2026-11-24), anchored below; each entry
  a two-letter initials avatar (20 px), the name, the repository count as
  metadata (11 px), the default workspace first then alphabetical, the
  current one checked; "Create Workspace" last, separated by a divider; with
  a template picker, it opens the Workspace Template Picker modal
  ([modals-and-popups.md](modals-and-popups.md)). ↑/↓/Enter/Escape. Entry
  names in the sans font (today: mono 14 px — fails WUI-HF-3).

### 2.4a The workspace item's counters and the title first (TOP-60..TOP-63)

Decided (operator, 2026-11-24, verbatim, typos kept). First, as a variant to
compare:

> I'd like to see a version where the issue counts and the areqs count are
> visibile right in the breadcrumps for the selected workspace. We can also
> move the title before the progress bar circle and the priority setter.

Then, adopting it as the one design (no layout option, no second
implementation) and taking the chip fill off the counters:

> OK, I see the stories that you are mentioning, but the task details pages
> are still using the old designs. You really need to reduce the proliferation
> of duplicated code and alternative implementations. Let's try to drop the
> black background on the issues and areqs counters in the top bar.

```text
[▾ AG workspace ◎ 809 ▤ 430] › title (pie) (priority) … agents | share IDE
```

- **TOP-60 Counters in the crumb.** The crumb's workspace's live issues and
  outstanding AREQs (the selected workspace's, or on a workspace's own index
  pages that workspace's; [Workspace-Index.md → WSIX-AREQ8](../../Workspace-Index.md#wsix-areq8-the-breadcrumbs-workspace-item-shows-the-selected-workspaces-counters-statusapproved))
  sit after the workspace name (its ▾ leads the label, TOP-65) on every page whose switcher can
  load the counts (the shell pages' crumb and the secondary pages' `Navbar`),
  drawn by the switcher's own `WorkspaceIndexCounters` (glyphs, tabular mono
  digits, `1.2k` compaction, accessible names and status-breakdown tooltips,
  as in the popup rows, WSI-48..WSI-53). They are plain glyph and digits on the
  bar's own background — no chip fill, no border — with a hover fill and the
  focus ring as their link affordance; the popup rows use the same look. Each is
  a link to `/workspaces/:id/issues` or `/areqs` and does not open the popup;
  the trigger (the ▾ and the name, one tab stop) opens it. They belong to the workspace item, before the crumbs' chevron, so
  they are not "counters back in the row" (§ 8).
- **TOP-61 Width.** The workspace item never shrinks; its name yields first:
  at most 120 px (160 px from 1280 px), and below 1024 px only the initials
  avatar remains beside the counters (the name stays the trigger's tooltip and
  accessible name), so the title keeps ≥ 120 px at 900 px (TOP-37), the macOS
  inset included (TOP-57). Below 640 px the counters hide with the name
  (TOP-40).
- **TOP-62 States.** Loading: two skeletons of the counters' size
  (`aria-busy`), no shift when they arrive; unknown (409, a failure): nothing,
  only the ▾ and the name; a known zero: `0`. From 1024 px the counters keep
  the popup's 44 px minimum width; below it they hug their digits.
- **TOP-63 Title first.** The title follows the workspace item (after the crumbs' chevron), then
  the pie and the priority chevrons, then the live agents, the separator and
  the icons (TOP-2). The title is still the only element that truncates; the
  pie and the priority keep their popups and sizes. Pages without a pie or
  priority (home, conversation, workspace index) show the workspace item and
  the page title through one component (`PageTitleCrumbs`).

Stories: every page story shows this bar. The states the regular page
stories do not reach are `pages-taskdetails--workspace-counters-loading`,
`--workspace-counters-zero`, `--workspace-counters-unavailable`,
`--long-names` and `--long-names-900` (a long title and a long workspace
name, at 900 px). Capture at 900 and 1600, dark and light, and with the
`windowControls` global on.

### 2.5 Pie and the progress popup

- **TOP-12** The pie is the one progress/activity ring of
  [WHOME-AREQ8](../../WebUI-PRD.md#whome-areq8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count):
  a 10 px coloured outline with an empty centre, the state's status token
  (running `--status-active` blue, waiting `--status-waiting` amber, the
  other states' tones as in LSB-13) with the progress arc in
  a subtly different shade; in a 24 px button with the crumb icon-button
  states. The arc counts the plan's deliverables checked over all its
  deliverables, falling back to its milestones when no deliverable is known
  (WHOME-AREQ8; operator, 2026-11-24: "We can count the deliverables for the
  circles. We should probably print both milestones and deliverable rations
  in tooltips and detailed progress popups."). Tooltip "9 of 19 deliverables
  · 0 of 3 milestones", then " · now <current milestone>" when one is under
  way ("2 of 5 milestones" alone when the deliverables are not known);
  accessible name gives the same ratios and says it opens the milestones and
  sessions; the popup's overall progress (TOP-13) shows the same percentage
  and both ratios. A running ring rotates slowly; static under
  reduced motion and while the terminal is shown (TDP-AREQ15).
- **TOP-13** Its popup (Task Progress Viewer) is anchored below the pie,
  left-aligned, 448 px wide (≤ viewport − 16 px), ≤ 70 vh, **never full
  screen**; `Escape` or a click outside closes it and returns focus to the
  pie
  ([TDP-AREQ19](../../WebUI-Task-Details-Page.md#tdp-areq19-the-pie-opens-an-anchored-progress-popup-headed-by-the-branch-name)).
- **TOP-14** Its top row: the branch icon, the branch name in mono 12 px,
  selectable, truncated with a tooltip, a copy button that copies exactly the
  name and says "Copied" (or "Copy failed" when the clipboard refuses) for
  ~1.5 s, and on the same row the [Milestones | Sessions] segmented switch
  (each segment ≥ 24 px tall, 12 px text, the selected one filled — today
  10 px text in a `border-white/[0.08]` frame: fails WUI-HF-2 and HF-5). The
  title is not repeated. On a page with no branch the row holds only the
  switch.
- **TOP-15** Milestones view: campaigns, milestones and their states with
  status glyph + colour; empty state ("No milestones yet" with one line of
  why). Sessions view: the branch's sessions as rows (role glyph, name,
  state), the current one marked; choosing one opens it.

### 2.6 Priority chevrons

- **TOP-16** Three chevrons side by side in a 24 px crumb button right after
  the pie, which follows the title (TOP-63); lit count = level (`urgent` 3, `high` 2, `normal` 1,
  `low` 0); unlit chevrons visible at ≥ 3:1 against the bar so the control is
  recognizable at `low`; one small level-coloured dot as the only accent;
  `aria-label="Priority: <level>"`
  ([TDP-AREQ5](../../WebUI-Task-Details-Page.md#tdp-areq5-priority-is-a-light-with-a-menu-in-the-top-bar)).
  Same size, shape and hover as Share and Open in IDE.
- **TOP-17** Menu: shared popup anchored below, left-aligned, 160 px; one
  `menuitemradio` per level with its chevron glyph, its name and its `1`–`4`
  key hint (11 px mono), the current level checked; ↑/↓, Home/End,
  Enter/Space, Escape. An optimistic change reverts on error and the menu
  shows the error in one line (≥ 12 px, `--status-error` at AA).

### 2.7 Title

- **TOP-18** The branch/session/conversation title as **plain text** at the
  breadcrumb size (13 px, 500, `--text-primary` or `--text-heading`), up to
  40 rem wide, truncating first, the full title in a tooltip. It is **not a
  dropdown trigger** and has no chevron (TDP-AREQ18; the sessions are the
  progress popup's Sessions view). Today it is still a button opening the
  SessionGraph dropdown and is coloured with the hard-coded `text-cyan-300`
  — both fail.
- **TOP-19** A compaction segment label, when shown, is metadata (11 px,
  muted at AA) — not 9 px.

### 2.8 Active agents

- **TOP-20** Right after the title, before the separator: one plain
  role-coloured glyph per live agent, each ≤ 16 px (no ring, no pulse),
  overlapping by ≤ 4 px; with more than three, three glyphs and a `+N`
  counter (11 px, not 10 px); the focused agent marked by a ring or underline
  that is not colour alone; tooltips name the agent and its state.
- **TOP-21** The Manager's glyph carries its chevron that opens the
  "Message Manager" popover (`Ctrl+M`); the chevron's hit area is ≥ 24 px
  (today 16 px next to the avatar — fails WUI-HF-7) and the popover uses the
  shared popup surface without a coloured border override
  (`border-purple-400/30` today), 640 px wide ≤ viewport − 16 px, anchored
  right-aligned below.

### 2.9 Share and Open in IDE

- **TOP-22** After a 1 px × 16 px separator: Share and Open in IDE as 24 px
  crumb icon buttons with identical rest/hover/pressed/focus states
  (WUI-HF-8; the operator: the share icon "using a different color in its
  dimmed non-mouse over state"). Share shows "pressed" while a link is active
  or its popup is open; a small viewer badge (≥ 11 px number) never overlaps
  a neighbour. Open in IDE uses a glyph that reads "open in an editor".
- **TOP-23** Share popup: shared popup, 320 px, placed by the shared popup
  helper below its trigger (left-aligned for the crumb trigger, clamped 8 px
  inside the viewport, so full-width minus 16 px on phones) with its edges
  settled against the columns and cards under it (POP-54: its top edge on
  the bar's bottom rule, a side never 1–7 px beside a card edge), sections Mode
  (View only / Can suggest / Can drive as a segmented control, only View for
  a completed session with a note), Scope, TTL, **Copy link** as the primary
  button (brand token, not `bg-cyan-500/80 text-black`), Manage (active links
  and participants with Revoke/Remove/Downgrade), the "Anyone with the link"
  first-time confirmation (warning tone at AA), and the **Download** section:
  Markdown and HTML in the GUI view, plain text instead of Markdown in the
  TUI view
  ([Session-Sharing.md → The Share Control](../../Session-Sharing.md#the-share-control-webui-top-bar)).
  Section labels 11 px (today 10 px — fails WUI-HF-2); field controls ≥ 28 px.
- **TOP-24** Open in IDE popup: shared popup anchored below; the IDE list
  (176 px) as menu rows ≥ 28 px with the preferred IDE marked, and the
  local/remote detail panel (384 px) with copyable commands in mono 12 px
  (today 11 px) and copy buttons ≥ 24 px; errors in one line at AA; focus
  rings use the brand ring, not `ring-cyan-400`
  ([IDE Launch Integration](../../WebUI-PRD.md#ide-launch-integration)).

### 2.10 Search and its completion dropdown

- **TOP-25** A text box 28 px tall, 160 px wide (288 px from `lg`),
  background `--surface-input` (the shared filter-box background,
  WHOME-AREQ9), a boundary that identifies it as an input (≥ 3:1 outline,
  or a fill difference a reviewer sees at a glance — today the box is 1.04:1
  against the bar with a 1.08:1 border, close to invisible), a 14 px search
  glyph, the placeholder "Search specs, tasks, sessions…" at AA, and a
  `⌘K` / `Ctrl K` keycap at 11 px (today 10 px)
  ([TDP-AREQ20](../../WebUI-Task-Details-Page.md#tdp-areq20-the-search-box-completes-in-a-dropdown-below-it)).
- **TOP-26** Focus: a visible focus ring (3 px `--focus-ring-width` in
  `--border-active`) — not only a border
  tint; clicking or focusing opens **no** modal or overlay.
- **TOP-27** As the operator types, a dropdown anchored below the box,
  right-aligned to it, 448 px wide (≤ viewport − 16 px), ≤ 60 vh, shared
  popup; states: **Searching…** (a status line, no spinner wobble),
  **results** (rows ≥ 32 px: title 13 px, detail line 11 px — today 10 px
  mono — and a kind tag at 11 px — today 9 px uppercase), **No matches**,
  **The search failed: <reason>** (`--status-error` text at AA). The
  highlighted row is a filled `--surface-hover` with ≥ 3:1 or a 2 px leading
  indicator so it differs from pointer hover; matched characters may be bold.
- **TOP-28** Keyboard: ↑/↓ move (wrapping), Enter opens, Escape closes the
  list (a second Escape leaves the box), Tab closes; ⌘K/Ctrl+K focuses the box
  except inside a text field or the terminal; an empty query closes the list.

### 2.11 Activity strip (session timeline)

- **TOP-29** A thin strip flush with the viewport's top edge, above the row
  (operator, 2026-11-18: "a setting, easy to flip back": `PageTopBar`'s
  `edgePlacement`, `top` by default, `bottom` puts it under the row),
  full width less the row's padding
  ([TDP-AREQ7](../../WebUI-Task-Details-Page.md#tdp-areq7-the-session-timeline-is-a-discreet-activity-strip-on-the-top-bar)):
  at rest a 2 px bar in low-contrast theme tones (active a brand tint, idle a
  muted hatch, both on an interactive-border track; gaps outside sessions),
  ticks dimmer than the bar;
  on hover or focus it grows (≤ 4 px drawn, ≥ 16 px hit area) in ≤ 200 ms.
  It never carries text. The viewing position is a bright marker; a live
  session shows a "now" end marker that does **not** ping infinitely (today
  `animate-ping` — fails TDP-AREQ15 and WUI-HF-12).
- **TOP-30** Hidden for a session with no recorded moments and no span; the
  edge keeps its 10 px so the bar's height does not change.
- **TOP-31** Hover/focus popup: the shared popup surface, 256 px, anchored at
  the pointer, opening **downward** over the bar (the strip is at the top),
  with the event's label (13 px, 500), time and relative time (11 px,
  tabular), the active/idle state at that instant ("Idle for 12 min: waiting
  for your answer"; "approximate" marked), its links (brand text, underline on
  hover/focus), and for a snapshot moment (a fork point) **Fork here** with its one-line
  explanation; the scrub-mode switch (click / hover) in its footer. It stays
  open while the pointer moves into it. No `backdrop-blur` on the popup.
- **TOP-32** Keyboard: the strip is focusable; ←/→ step between events,
  Enter opens the first link, Escape closes the popup, End returns to live.
  A seek shows a **Back to live** pill (≥ 28 px, in the centre column).
- **TOP-33** The ticks are not individual pointer targets smaller than
  24 px: the nearest-event rule (24 px reach) is the target model; event
  dots grow on hover without shifting the bar.

### 2.12 The dashboard and secondary pages' `Navbar`

- **TOP-34** The shell's `PageTopBar` itself (WUI-SH-3), with the two
  sidebar toggles of TOP-66: same height (44 px row; 54 px with the edge), padding, hamburger position, icon-button size and states, and
  background as `PageTopBar`; no `backdrop-blur`, no `flex-wrap` to a second
  row, no 20 px bell with an 8 px-offset badge. The workspace switcher and
  breadcrumbs follow the same type sizes as the shell bar.
- **TOP-35** The executor summary and the notifications bell, where kept,
  are bar icon buttons (28 px) with shared-popup panels; a badge count is
  ≥ 11 px and stays inside the button's box.

### 2.13 Legacy surfaces (only if remounted)

- **TOP-36** There is no upper-right account menu. `AccountMenu`, which no
  route mounted, was removed (2026-11-26; `NotificationPanel` and
  `GlobalSearchPanel` on 2026-11-24: the status bar's inbox and the search
  completion popup replaced them). Its entries (the executors by OS, the
  Manager's status and per-network chat presence, "Onboard to new channel")
  are to be built into the hamburger menu; until then the WebUI has no UI
  for them (the executors are in the `Navbar`'s `ExecutorSummary`). Their
  placement and look are specified there first, meeting TOP-8/TOP-27 (shared
  popup, 13 px items, 11 px labels).

## 3. Layout and density

- **TOP-37 900 px.** Shown: toggles, hamburger, workspace (truncated ≤ 120 px),
  pie, priority, title (≥ 120 px visible), the first two agent glyphs + `+N`,
  Share, Open in IDE, the 160 px search, right toggle. Nothing overlaps
  (TOP-3); the `⌘K` keycap is hidden below `lg`.
- **TOP-38 1280 px.** Everything shown; search 288 px with its keycap; the
  title shows ≥ 40 characters of a long title.
- **TOP-39 1600 / 1920 px.** The title grows to its 40 rem cap; extra width
  is empty space between the title group and the search, never stretched
  controls; the search stays 288 px.
- **TOP-40 Below 640 px** (phones; not a capture size but must not break):
  workspace name hidden behind its icon, Open in IDE folded into Share or
  hidden, popups span the viewport less 16 px.
- **TOP-70 Safe areas** (phones; [WebUI-PRD.md WUI-PHONE-AREQ1](../../WebUI-PRD.md#wui-phone-areq1-the-shell-on-a-phone)).
  The bar pads its top by `env(safe-area-inset-top)` and its sides by
  `env(safe-area-inset-left)` / `env(safe-area-inset-right)`, so the
  installed app (`viewport-fit=cover`) clears the notch upright and held
  sideways; the 44 px row keeps its height below the inset. In a browser tab
  the insets are zero.
- **TOP-71 Touch targets.** On a coarse pointer each control's hit area is at
  least `--touch-target` (44 px) square, the drawn icon unchanged, and no two
  hit areas overlap. Controls that do not fit at that size move into the bar's
  overflow menu in TOP-40's narrowing order, lowest priority first; they never
  shrink.
- **TOP-72 Overlays and the keyboard.** A sidebar overlay (TOP-69) pads its
  sides and its last row by the safe-area insets like the bar. While the
  on-screen keyboard is up (`interactive-widget=resizes-content`, or
  `visualViewport` where that is ignored), the bar stays and the bottom band
  hides.
- **TOP-41 Spacing.** 4 px between controls in a group, 8 px between groups
  (left group | crumbs | actions | right toggle); 12 px row padding from
  `sm`. The separator before Share is 16 px tall, `--border-default`.
- **TOP-42 Vertical economy.** The bar is 54 px total — the strip's edge
  included — and nothing (an inbox strip, a banner) is stacked inside it.
  The InboxItemStrip and the mock/deployment banners sit below the bar, in
  the page.
- **TOP-59 Window-controls layout.** The window-controls insets (TOP-57)
  replace the row's padding at their edge, they are not added to it, so the
  bar shows no empty band beyond the controls' own corner. The `Navbar`
  reserves the same insets and centres its 36 px row on the controls (on
  macOS 14 px top padding); the portal and admin sidebars' 64 px brand rows
  reserve them too. A page frame with no top bar (`AppFrame` without one)
  draws a blank 54 px drag band so the controls never sit on the page's
  first row. The 54 px band and the Navbar/portal insets apply to both
  edges. In full screen macOS hides the lights and the inset is dropped; in
  a browser, and in the app with the native frame
  (`gui.windowFrame = "native"`, or `auto` on a Linux tiling compositor;
  Agent-Harbor-GUI.md § Window Management), nothing is marked and the bar
  is unchanged.

## 4. Typography

- **TOP-43** Workspace name, title, menu items, search input and completion
  titles: 13 px (12 px minimum, one value for all of them). Metadata (search
  detail, repository count, times in the strip popup): 11 px. Group labels:
  11 px 600 uppercase +0.04 em. Keycaps: 11 px mono. Mono only for the
  branch name, commit ids, commands and keycaps.
- **TOP-44** No text in the bar or its popups below 11 px (today: 9 px kind
  tags, 9 px compaction label, 10 px keycap, 10 px search detail, 10 px
  Share/Hamburger labels, 10 px `+N`, 10 px segmented switch).

## 5. Colour and contrast

- **TOP-45** Bar icon glyphs at rest `--text-secondary` (7.5:1 dark on the
  bar); muted text (placeholder, metadata) meets 4.5:1 on the bar **and** on
  the popup surface — the current dark `--text-muted` (2.59:1 / 2.39:1) and
  light (4.17:1 on white) fail WUI-HF-4.
- **TOP-46** The title uses `--text-primary`/`--text-heading`, not a brand
  or Tailwind cyan; brand colour marks pressed toggles, the current page in
  the hamburger, links and the viewing marker only.
- **TOP-47** Status colours in the bar (pie, agent glyphs, priority dot)
  are paired with shape (ring arc, role glyph, lit-chevron count).
- **TOP-48** Every popup the bar opens has the shared surface with a
  boundary ≥ 3:1 or an equally obvious fill+shadow (WUI-HF-5; today the dark
  popup fill is 1.08:1 and its border 1.87:1 against the bar).

## 6. Interaction states

- **TOP-49** Targets: 28 px bar buttons, 24 px crumb buttons, popup rows
  ≥ 28 px; nothing interactive smaller than 24 px (WUI-HF-7: the Manager
  chevron, the strip's dots).
- **TOP-50** One icon-button state set for every icon button in the bar,
  the crumbs and the status bar (`barIconButtonClass`): rest, hover
  (`--surface-hover` fill, heading glyph), pressed (brand glyph), focus-visible
  (the focus ring, 3 px `--focus-ring-width` in `--border-active`), disabled
  (muted, no hover). The Storybook stand-in's
  `CrumbIcon` (rest `text-muted`) must match the page's buttons
  (WHOME-AREQ7: one definition).
- **TOP-51** Every trigger has `aria-haspopup` and `aria-expanded` and shows
  its pressed state while its popup is open; only one bar popup is open at a
  time — opening another closes the first.
- **TOP-52** Keyboard path: Tab order follows the visual order (left toggle →
  … → right toggle); every popup obeys arrows/Enter/Escape and returns focus
  to its trigger (TOP-9, TOP-17, TOP-28, TOP-32).
- **TOP-53** Motion: popups 100–150 ms fade/translate ≤ 4 px; the strip's
  hover growth ≤ 200 ms; pie rotation slow; everything static under reduced
  motion and while the terminal is shown.

## 7. Themes

- **TOP-54 Dark.** The bar is the chrome blue (`--surface-section`
  #111a2e); popups must separate from it (WUI-HF-5); the strip's cyan is muted
  (not `--brand-primary` at full strength); no glow on text.
- **TOP-55 Light.** The bar is white; the bottom border visible but quiet;
  popups separate from the white bar by border + shadow (the current
  `--border-popup` #b8c2d0 is 1.80:1 — strengthen or rely on a stronger
  shadow); lit priority chevrons and the pie keep ≥ 3:1 against white
  (`--status-warning` #ca8a04 is 2.94:1 — use a darker tone for strokes).
- **TOP-56** Every theme (the two above and those of [Themes.md](../Themes.md)):
  the same slots, sizes and states; a screenshot pair differs only in colour.

## 8. Anti-patterns that fail the review

- A second row in the bar, at any width; controls overlapping the title.
- Chips, progress bars, counters or a copy button back in the row (the
  workspace item's own counters, TOP-60, excepted).
- The title as a dropdown (a ▾, a hover fill implying it opens something).
- Icon buttons of the bar with different rest colours, sizes or radii; a
  bespoke focus ring (`ring-cyan-400`, `ring-offset-*`) on one of them.
- A popup that opens full screen, centred instead of anchored, clipped by
  the bar, or without a visible edge against the bar; two bar popups open at
  once.
- A search box that cannot be recognized as an input; a full-screen search
  overlay.
- An infinitely pulsing or pinging indicator; a strip that shows text or
  looks like a progress bar.
- 9–10 px text anywhere in the bar or its popups; mono for navigation labels.
- Hard-coded Tailwind colours (`text-cyan-300`, `bg-cyan-500/80`,
  `border-purple-400/30`, `border-white/[0.08]`) where tokens exist.
- The stand-in story looking different from the page (WHOME-AREQ7).
- In the desktop app: a control, the title or a strip tick under the
  window controls; a bar control that drags the window instead of
  responding; an inset added on top of the row padding (a visible empty
  band after the controls); controls not centred on the row (TOP-57 to
  TOP-59).

## 9. Review groups and captures

Groups: `shell` (the bar on every page), `popups` (every bar popup beside
the others), `components` (pie rings across top bar / sidebar / instruction
card; icon buttons across bars), `states-top-bar`, `themes`.

**The macOS window-controls overlay** (TOP-57 to TOP-59): the full-page
stories with the Storybook `windowControls` global set to "macOS traffic
lights", which applies the production safe area and draws the lights where
the app puts them. Capture `pages-taskdetails--default`,
`pages-home--conversation`, `pages-dashboard--default` and
`pages-settings--default` at 1280 dark with `--window-controls macos` (the
files end in `-wc-macos`):

```sh
just webui-screenshot-stories --group themes --sizes 1280 --themes dark \
  --window-controls macos --story pages-taskdetails--default \
  --story pages-home--conversation --story pages-dashboard--default \
  --story pages-settings--default --round <round> --storybook-url <url>
```

| Group            | Stories (Storybook ids)                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Sizes                 | Themes      |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------- | ----------- |
| `shell`          | `shell-top-bar--task-page`, `shell-top-bar--conversation`, `pages-taskdetails--default`, `pages-home--new-conversation`, `pages-home--conversation`, `pages-dashboard--default`, `components-layout-navbar--default`                                                                                                                                                                                                                                                                      | 900, 1280, 1600, 1920 | dark, light |
| `states-top-bar` | `shell-top-bar--task-page-six-agents`, `pages-taskdetails--one-agent`, `pages-taskdetails--six-agents`, `pages-taskdetails--narrow`, `components-layout-navbar--narrow-viewport`                                                                                                                                                                                                                                                                                                          | 900, 1280             | dark, light |
| `popups` (bar)   | `shell-top-bar--search-completions`, `shell-top-bar--search-fails`, `pages-taskdetails--pie-popup`, `pages-taskdetails--pie-popup-clipboard-refuses`, `pages-taskdetails--pie-popup`, `components-workspaceswitcher--dropdown-open`, `components-workspaceswitcher--with-template-picker`, `components-taskdetails-openinidebutton--story-task-details-open-ide-local-and-remote`, `task-details-sessionbreadcrumbs--dropdown-open`                                                       | 1280, 1600            | dark, light |
| strip            | `components-taskdetails-activitystrip--default`, `components-taskdetails-activitystrip--running`, `components-taskdetails-activitystrip--viewing`, `components-taskdetails-activitystrip--idle-spans`, `components-taskdetails-activitystrip--mostly-idle`, `components-taskdetails-activitystrip--mostly-active`, `components-taskdetails-activitystrip--empty`; `components-taskdetails-timelinescrub--one-hour-terminal`, `components-taskdetails-timelinescrub--five-thousand-events` | 1280                  | dark, light |
| `components`     | `components-taskdetails-progressdot--all-states`, `shell-top-bar--task-page`, `shell-top-bar--status-bar-row`, `task-details-instructionscard--full-featured-session`                                                                                                                                                                                                                                                                                                                     | 1280 (zoom 2×)        | dark, light |

Also in `task-details-sessionbreadcrumbs--*` (`simple-task`, `with-active-agents`,
`parallel-agents`, `large-scale`, `viewing-reviewer`, `compaction-origin`) for
the crumbs in isolation at 1280.

**Popup-open stories.** The `Shell/Top bar` stories are the task details
and home pages themselves (their Views and ViewModels over the stand-ins),
so a popup has the whole page's height. They exist (2026-11-26):

- `shell-top-bar--hamburger-open` — the menu panel open with its Theme
  submenu beside it (TOP-8, TOP-64); `-light`, the same in the light theme;
  `-narrow` and `-narrow-light`, at phone width, the submenu in place.
  `pages-taskdetails--hamburger-menu-open` shows the panel alone in the page.
- `shell-top-bar--priority-menu-open` (TOP-17),
  `shell-top-bar--workspace-switcher-open` (TOP-11),
  `shell-top-bar--strip-popup-commit` and `--strip-popup-moment` (Create
  Branch), opened by focusing a tick (TOP-31).
- `shell-top-bar--search-completions`, `--search-fails`, `--search-loading`
  (the search never answering) and `--search-no-matches` (TOP-27).
- `shell-top-bar--manager-popup-open` (TOP-21): the Manager chevron of the
  six-agent pill pressed.
- The Share and Open in IDE popups are the page's own stories, the same bar:
  `pages-taskdetails--share-menu-open` (TOP-23) and
  `pages-taskdetails--open-in-ide-menu-open` (TOP-24); the pie's
  `pages-taskdetails--pie-popup` and `--pie-popup-sessions` (TOP-15).

Still missing, each needing more than a stand-in option:

- `shell-top-bar--priority-change-fails` (TOP-17): the stand-in inbox's
  priority write has no failing mode yet.
- `pages-taskdetails--share-menu-open-tui` (plain text, TOP-23): a TUI
  session fixture with the share menu.
- `shell-top-bar--sidebar-maximized` (TOP-5) and
  `shell-top-bar--keyboard-focus` (the focus ring on each control): a play
  walking every control.
- `pages-taskdetails--pie-popup-no-branch` (a Manager conversation's pie,
  switch only): the home page's conversation has no pie today.

**Critical ids** (per-requirement pass/fail in every report): TOP-1, TOP-2,
TOP-3, TOP-8, TOP-13, TOP-18, TOP-22, TOP-25, TOP-27, TOP-29, TOP-44, TOP-48,
TOP-50.

**Target rating ≥ 8/10. Stop when** the critical ids pass in both themes at
all four sizes, every bar popup has a capture and passes the `popups` group
review, and the remaining notes are minor or subjective; or after 4 rounds,
escalate to the operator with the before/after captures.
