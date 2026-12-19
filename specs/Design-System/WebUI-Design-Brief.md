<!-- cspell:words cardless maximizable lightbox keycaps autohide configuraton WINBOX -->
<!-- cspell:ignoreRegExp /[a-z0-9]+(-[a-z0-9]+)*--[a-z0-9-]+/g -->

# WebUI — Design Brief

**Inherits**: [Design-System.md](Design-System.md) and the two themes,
[Theme-Dark-NeonCyan.md](Theme-Dark-NeonCyan.md) and
[Theme-Light-Figma.md](Theme-Light-Figma.md). Every per-surface brief in
[WebUI/](WebUI/README.md) inherits this one: it adds requirements, it never
relaxes them.

This brief is the yardstick of the WebUI visual design iteration campaign
([WebUI-PRD.md → Visual design iteration campaign](../WebUI-PRD.md#visual-design-iteration-campaign-planned)).
It describes the **current** shell (November 2026), the style it is judged
against, the human-factors rules every screen must meet, the evaluation
criteria, the review groups and the report format. The goal is to improve the
current design by fixing its imperfections, not to redesign it (operator,
2026-11-19).

## Style target

The operator's words (2026-11-19): "a modern mainstream design aimed for
professional developers with a slight bias towards power users". In practice:

- **Mainstream, not themed.** The WebUI should sit comfortably next to Linear,
  GitHub, Vercel, Zed, Raycast, Cursor and Claude Code web: calm surfaces,
  one sans family for UI, one mono family for code, restrained colour, crisp
  1 px lines, 6–8 px radii. No neon glow on UI text, no decorative gradients,
  no grid-dot backgrounds inside the app (the dark theme's `.neon-text` and
  `.bg-grid-pattern` are for marketing surfaces only).
- **Slight power-user bias.** Dense but legible: compact rows, keyboard
  shortcuts visible as `kbd` hints and as buttons, monospace for identifiers,
  every popup driven from the keyboard. Density never goes below the minimum
  sizes of [Human-factors rules](#human-factors-rules).
- **Recognizable affordances.** The operator likes the calmer screen but
  "some elements now are a bit hard to distinguish and some affordances are
  hard to recognize". A reviewer must be able to tell, from a still
  screenshot, which things are buttons, inputs, chips, tabs, toggles, popup
  edges and the active/selected item. Restoring that is a first-class
  criterion ([Evaluation criteria](#evaluation-criteria), item 7).
- **One calm background is a direction, not a rule.** The shell's sections
  share one background with very subtle 1 px section borders
  ([TDP-AREQ23](../WebUI-Task-Details-Page.md#tdp-areq23-the-central-column-is-a-cardless-activity-feed-on-one-background)).
  Tonal separation (a slightly different fill for an input, a selected row, a
  popup, the instruction card) is allowed wherever it makes an element or an
  affordance recognizable. Borders still never dominate the content.
- **Content first.** Text, code, diffs and status dominate; chrome recedes.
  Colour carries meaning (status, author, selection), never decoration.

The competitor screenshots that calibrate this target are indexed in
[WebUI/benchmarks.md](WebUI/benchmarks.md) ([Benchmarks](#benchmarks)).

## Shell

The home page, the Manager conversation page and the task details page are
**one shell** with one definition
([WebUI-PRD.md → WHOME-AREQ7](../WebUI-PRD.md#whome-areq7-the-home-page-is-the-task-details-pages-shell-views-and-viewmodels-with-one-definition)):
the same top bar, status bar, sidebars, resize handles and toggles. The
dashboard (`/dashboard`) and the secondary pages (Settings, Portal, Auth,
Arena, Leaderboard, Admin) use the app layout's `Navbar` and the same status
bar. Each part below has its own brief in [WebUI/](WebUI/README.md); the
`WUI-SH-n` items are the shell-level requirements those briefs share.

```
┌─ activity strip (10 px edge, flush with the viewport top) ───────────────┐
│ ◧ ≡  Workspace ›  ◔ ⌃⌃⌃  Title…………………  ●● │ ⇪ ⟨⟩   [🔍 Search ⌘K]  │ ◨ │  44 px row
├──────────────┬─────────────────────────────────────────┬─────────────────┤
│ left sidebar │ Questions rows (≤ 3)                    │ right sidebar   │
│ filter box   │ cardless feed / TUI / LLM           │ 5 tabs + filter │
│ tree         │                                         │ cards / diff    │
│              │ instruction card (bottom row: GUI TUI   │                 │
│              │   LLM · indicators · composer · Go) │                 │
├──────────────┴─────────────────────────────────────────┴─────────────────┤
│ 🔔 3  ⌥] Next in inbox  ⌘N New conversation  ⌘? All shortcuts   ↑↓ Nav… │  32 px
└──────────────────────────────────────────────────────────────────────────┘
```

### Top bar — brief: [WebUI/top-bar.md](WebUI/top-bar.md)

One row shared by every page of the shell
([TDP-AREQ18](../WebUI-Task-Details-Page.md#tdp-areq18-the-top-bar-is-one-decluttered-row-shared-by-every-page),
[Header model](../WebUI-Task-Details-Page.md#header-model-shared-by-tdp-areq2-5-6-8-9-18)),
left to right: left sidebar toggle, hamburger menu, workspace switcher (the
first breadcrumb, with its issue and AREQ counters), the title (the only
element that shrinks; title first, TOP-63), pie (progress + activity; opens
the progress popup), priority chevrons, active-agent icons, a separator, Share and Open in IDE, the search box with its completion
dropdown, the right sidebar toggle. The session timeline is a thin activity
strip on the viewport's top edge
([TDP-AREQ7](../WebUI-Task-Details-Page.md#tdp-areq7-the-session-timeline-is-a-discreet-activity-strip-on-the-top-bar)).
A Manager conversation and the new-conversation page show only the
"every page" slots.

- **WUI-SH-1** The top bar is 54 px tall on every page of the shell (10 px
  edge + 44 px row), with or without a strip, and never wraps to a second row
  at any width ≥ 360 px.
- **WUI-SH-2** Every control in the row is one of two sizes: 28 px (bar icon
  buttons, toggles, search box height) or 24 px (crumb actions: pie,
  priority, Share, Open in IDE); all centred on one horizontal axis (± 0.5 px).
- **WUI-SH-3** The dashboard and secondary pages' `Navbar` matches the shell
  top bar's height, padding, hamburger position and icon-button style (today
  it is a taller, blurred, wrapping header).
- **WUI-SH-9** In the desktop app the WebUI draws the whole window and
  the OS window controls are drawn over its top bar, on every OS: "we draw
  the entire window, but we leave room for the window control buttons and
  we let the desktop system to draw them" (the operator, 2026-11-24;
  [Agent-Harbor-GUI.md § Window Management](../Agent-Harbor-GUI.md#window-management)).
  macOS's traffic lights sit at the top-left, Windows' and Linux's
  minimize / maximize / close at the top-right (Linux: drawn by Electron).
  The WebUI learns where they are from the Window Controls Overlay
  (`navigator.windowControlsOverlay`, its titlebar area and
  `geometrychange`), one code path for every OS, and marks the root element
  `data-window-controls="start|end|both"` with the room they take
  (`--window-controls-inset-start`, `--window-controls-inset-end`), their
  vertical centre (`--window-controls-center-y`) and the overlay's height
  (`--window-titlebar-height`). Every top bar then keeps its controls clear
  of both insets and is the window's drag area with every control in it
  still clickable. No control, text, strip tick or popup trigger sits under
  the window controls; a page frame without a top bar draws a blank drag
  band as tall as the overlay instead. In a browser, with the native frame
  (the `gui.windowFrame` setting, a Linux tiling WM) and in full screen
  nothing changes. Storybook previews every OS with the `windowControls`
  global (`macos`, `windows`, `linux-right`, `linux-left`), which feeds a
  simulated overlay to the production code; the capture tool takes the
  same values with `--window-controls`
  ([top-bar.md](WebUI/top-bar.md) TOP-57 to TOP-59).

### Three-column layout, resizable and maximizable

([WHOME-AREQ3](../WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it))

- **WUI-SH-4** Left sidebar, centre, right sidebar, separated by 4 px resize
  handles that are invisible at rest (the section border only), show the
  brand tint on hover and a visible focus state; each handle is a focusable
  `separator` (←/→ move it 24 px).
- **WUI-SH-5** Minimum widths: sidebar 220 px, centre 360 px. At 900 px with
  both sidebars open nothing is clipped or overlapped; at 1280 px the centre's
  prose keeps a 45–75 ch measure.
- **WUI-SH-6** Each toggle: hidden → click → normal; normal → click → hidden,
  double click → maximized; maximized → click → normal, double click →
  hidden. Maximizing animates the width in ≤ 150 ms (none under reduced
  motion), never changes the URL. The pressed state of the toggle (sidebar
  shown) and the maximized state are visually distinct from rest.
- **WUI-SH-7** A maximized left sidebar reflows into the **card grid**
  (auto-fill columns, 320 px minimum, 480 px breakpoint) — it is not the
  dashboard. A maximized right sidebar reflows its prose cards by
  `--card-split`/`--card-min` (no empty band beside or inside the cards).

### One layout on every page (WUI-SH-10, WUI-SH-11)

Decided (operator, 2026-11-24, verbatim, typo kept):

> As a general rule, I think most pages should keep the left sidebar open.
> Where appropriate they can also have a right sidebar as a content area for
> loading stuff clicked in the central column. THis would keep the design
> consistent. The sidebar buttons should remain drawn in the top bar, so the
> top bar contents don't move around when the user moves between screens.
> When a particular page doesn't have a right sidebar, we can gray its button
> out.

- **WUI-SH-10 The left sidebar is open by default on every page.** The
  workspace tree (the left sidebar of WHOME-AREQ2) is the left column of
  every page in the shell, not only of the home, conversation, task and
  workspace-index pages: settings, arena, leaderboard, marketplace,
  dashboard, org chart, analytics, traffic, plan, the portal and the admin
  pages draw it too, with the same toggle, resize handle and maximize
  (WUI-SH-4..WUI-SH-7). It is open unless the user closed it; the user's
  choice is one setting per sidebar (`ui.sidebar.left`, `ui.sidebar.right`)
  that holds on every page, saved in the browser. A window too narrow for
  both sidebars beside the centre (< 808 px, WUI-SH-12) starts with both
  sidebars hidden, the page alone. The rule is
  implemented once, in the shell (`AppShellView` for the pages in the
  shell's `Navbar`; the task, home, conversation and workspace-index pages
  draw the same `TaskDetailsShell` in their own bars). **Exceptions** — pages
  with no shell, where the tree's content makes no sense: the sign-in,
  sign-up, password, passkey, device and invite pages (`/auth/*`: signed out,
  there is no workspace to show), onboarding (no workspace yet) and the
  not-found page. No page in the shell is an exception.
- **WUI-SH-11 The right sidebar is the page's side panel.** A page whose
  centre column opens things (a role, a person, a row's details) shows them
  in the right sidebar, as the task page's files and the workspace index's
  selected item do: the page declares its panel (`ShellSidePanel`), the
  shell draws it in the right column, and opening something in the centre
  shows the panel if it was hidden. A page without one draws no right column
  and its right toggle disabled (TOP-66). Forms and confirmations (create an
  API key, invite a member, change the plan, revoke) stay modals. Today's
  side panels: task (files and changes), home and conversation (changes),
  workspace index (the selected issue or AREQ), org chart (the role or
  person inspector).
- **WUI-SH-12 Narrow windows: one sidebar at a time, then full screen.**
  Decided (operator, 2026-11-24, verbatim, typo kept): "When the screen
  becomes narrow enough, the sidebars should autohide as they do now, but
  then the their buttons should start switching to their full screen version
  (so they hide the content below them when toggled)". The breakpoints
  follow from WUI-SH-5's minimums (sidebar 220 px, centre 360 px, a 4 px
  resize handle per sidebar) and are defined once, in
  `webui/shared/src/lib/shell-layout.ts`, which the shell (`TaskDetailsShell`,
  used by `AppShellView` and the task, home, conversation and
  workspace-index pages) reads. The toggles stay at their places in the top
  bar at every width (TOP-66, TOP-69) and show the pressed state while their
  sidebar is shown, overlay or not.
  - **≥ 808 px** (2 × 220 + 2 × 4 + 360): both sidebars sit beside the
    centre, narrowed to fit (WUI-SH-5).
  - **< 808 px:** the page opens with both sidebars hidden, the page alone
    (this start does not change the user's saved choice); a toggle shows its
    sidebar, and only one shows at a time: opening one hides the other.
    From 584 px it sits beside the centre (maximize, WUI-SH-6, still works).
  - **< 584 px** (220 + 4 + 360: a sidebar no longer fits beside the
    centre): a toggle opens its sidebar as a **full-screen overlay** over the
    content below the top bar, never pushing or squeezing the centre. The
    overlay is a modal dialog named after the sidebar ("Conversations and
    branches", "Changes", the page's side panel) with a top row holding that
    name and a close button (×, "Close (Esc)"); Escape (outside a text field)
    closes it; the focus moves to the close button on open, Tab and
    Shift+Tab stay inside the overlay, and on close it returns to the toggle;
    the page behind is inert and does not scroll. Narrowing the window into
    this range hides the sidebars that were beside the centre.
  - **The width never changes the user's choice.** What the width hides —
    the start of a page in a narrow window, the other sidebar where only one
    fits, the sidebars beside the centre on narrowing into the overlay range,
    an overlay closed with × or Escape — is hidden for now, and the saved
    choice (`ui.sidebar.left`, `ui.sidebar.right`, the task page's per-session
    right sidebar) stays as the user left it: widening the window back to
    ≥ 808 px shows the sidebars the user had open. Only a toggle changes the
    choice (a toggle of a sidebar the width hid shows it). One place
    implements it: `createShownSidebars` (`webui/shared/src/lib/sidebar-preference.ts`),
    which the shell drives with `onSidebarHide(side, 'layout')` and
    `onSidebarsFit()`.

### Left sidebar — brief: [WebUI/left-sidebar.md](WebUI/left-sidebar.md)

The tree
([WHOME-AREQ2](../WebUI-PRD.md#whome-areq2-the-left-sidebar-is-a-tree-conversations-then-active-branches)):
New Conversation and the Manager conversations, then **Active Branches** (one
row per branch: pie, title, sub-session count;
[WHOME-AREQ8](../WebUI-PRD.md#whome-areq8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count)),
their live sessions as an indented tree, then a collapsed History. A filter
box at the top speaks the filter language and ends its placeholder with
"Type ? for help"
([WHOME-AREQ9](../WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)).

### Central column — briefs: [WebUI/activity-feed.md](WebUI/activity-feed.md), [WebUI/feedback.md](WebUI/feedback.md), [WebUI/instruction-card.md](WebUI/instruction-card.md), [WebUI/center-views.md](WebUI/center-views.md)

- **Questions rows** at the very top: one collapsed row per open feedback
  request ("Question" / "Notice", who asks, title), at most three rows with
  `Questions 1–3 of N` paging; opening one expands its form (rich, agent-
  written HTML) downward as an overlay, the feed and card not moving; every
  attachment opens in a lightbox
  ([TDP-AREQ22](../WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).
- **The cardless feed** (GUI view): the activity feed on the shell background, no card
  borders, unified command display for shell runs, hidden/coalesced events
  and a verbosity knob
  ([TDP-AREQ23](../WebUI-Task-Details-Page.md#tdp-areq23-the-central-column-is-a-cardless-activity-feed-on-one-background),
  [Activity-Feed-Presentation.md](../Activity-Feed-Presentation.md)). The
  operator's 2026-11-21 direction applies: the model is **not a row of its
  own** but an avatar-like provider/model mark at the event's top-right (name
  in its tooltip); colour coding by author — this operator, other operators
  (each a stable colour), the agent, sub-agents, system events — always paired
  with a shape, rail or label; vertical economy. Three alternative feed styles
  are proposed in [WebUI/activity-feed-gui.md](WebUI/activity-feed-gui.md); the operator
  chooses.
- **TUI** and **LLM** views replace the feed in the same column
  ([LLM-Traffic-Visualizer.md](../LLM-Traffic-Visualizer.md)).
- **The instruction card** pinned at the bottom; its bottom row holds the
  GUI / TUI / LLM switch at the left, the centred indicator chips
  (`[model | spend rate ◔]`, `[N halts prevented]`, `[N changes recorded · S]`)
  and the composer buttons before Go
  ([TDP-AREQ24](../WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)).
  In TUI and LLM the card is only that row.

### Right sidebar — brief: [WebUI/right-sidebar.md](WebUI/right-sidebar.md)

The changes sidebar, managed by the system: five tabs — **Requirements,
Specs, Implementation Details, Tests, Code** — in one row, a filter box below
the tab bar whose top edge is level with the left sidebar's filter box,
prose cards at a reading measure, the diff viewer in Code, range comments
([Task-Details-Review-Sidebar.md → RS-AREQ19](../Task-Details-Review-Sidebar.md#rs-areq19-the-tab-bar-fits-one-row-and-the-filter-box-sits-below-it)).

### Status bar — brief: [WebUI/status-bar.md](WebUI/status-bar.md)

- **WUI-SH-8** One 32 px row, never two
  ([TDP-AREQ21](../WebUI-Task-Details-Page.md#tdp-areq21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)):
  left the bell with its count, `⌥] Next in inbox`, `⌘N New conversation`,
  `⌘? All shortcuts`; right-aligned the focused element's hints. Every hint is
  a button; every text in the bar is ≥ 12 px.

### Pages

- **Home** — brief: [WebUI/home.md](WebUI/home.md). The app opens on the
  new-conversation page: tree on the left, an empty activity-feed column with the
  input focused (no model or repository named; a settings icon opens the
  Advanced Launch dialog), the changes sidebar on the right
  ([WHOME-AREQ1](../WebUI-PRD.md#whome-areq1-the-app-opens-on-the-new-conversation-page-the-dashboard-is-a-page-of-its-own),
  [WHOME-AREQ4](../WebUI-PRD.md#whome-areq4-the-input-names-no-model-or-repository-settings-open-the-advanced-launch-task-dialog)).
  The first message turns it into the conversation's page.
- **Task details** — brief: [WebUI/task-details.md](WebUI/task-details.md).
- **Dashboard** — brief: [WebUI/dashboard.md](WebUI/dashboard.md). A page of
  its own at `/dashboard`, reached from the hamburger menu: the session card
  grid with filters ([Dashboard Layout](../WebUI-PRD.md#dashboard-layout)).
  The maximized left sidebar's card grid must look like a sibling of it.
- **Inbox** — brief: [WebUI/inbox-page.md](WebUI/inbox-page.md). `/inbox`,
  reached from **Show all** in the bell's list: every waiting item as a card
  in the workspace index's card list, in the server's order, the focused
  item in the right sidebar
  ([WINBOX-AREQ1](../WebUI-PRD.md#winbox-areq1-show-all-in-the-bells-list-opens-the-inbox-page-every-item-as-a-long-list-of-cards-statusproposed)).
- **Popups and modals** — brief:
  [WebUI/modals-and-popups.md](WebUI/modals-and-popups.md). Every popup has
  the one shared look
  ([WUI-AREQ2](../WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page)).
- **Secondary pages** — [WebUI/settings.md](WebUI/settings.md),
  [WebUI/auth.md](WebUI/auth.md),
  [WebUI/arena-leaderboard.md](WebUI/arena-leaderboard.md),
  [WebUI/portal-and-admin.md](WebUI/portal-and-admin.md).

## Human-factors rules

Numbered `WUI-HF-n`; every per-surface brief inherits them and reviews cite
them. Contrast is measured with the WCAG 2.x relative-luminance formula on
the actual surface the element sits on (the chrome surface
`--surface-section`, the page, a popup, a hover fill), in both themes.

### Reading and type

- **WUI-HF-1 Measure.** Prose (feed messages, requirement and spec cards,
  question forms, dialog body text, empty-state copy) is set at 45–75
  characters per line, ~66 preferred. Prose cards follow the two settings of
  the 2026-11-19 amendment (`--card-split` ≈ 66 ch: one card below it;
  `--card-min` ≈ 40 ch: a further column opens when one fits), so no empty
  band appears beside or inside a card. Code, diffs, tables and terminals are
  exempt.
- **WUI-HF-2 Minimum text sizes per role.** No role is set below its minimum;
  one role has one size across the app. Nothing anywhere is below 10 px (the
  9 px of the old footer, `text-[9px]` tags and compaction labels are gone).

  | Role                                                           | Size (min → target)                                   | Weight / line height       |
  | -------------------------------------------------------------- | ----------------------------------------------------- | -------------------------- |
  | Prose body (feed messages, cards, forms, dialogs)              | 13 → **14 px**                                        | 400 / 1.5                  |
  | Dense UI text (row titles, menu items, breadcrumb, tabs)       | 12 → **13 px**                                        | 400–500 / 1.35             |
  | Popup and menu items (one value for every popup)               | 12 → **13 px**                                        | 400 / 1.35                 |
  | Section and group labels inside popups (may be uppercase)      | **11 px**, +0.04 em track                             | 600 / 1.3                  |
  | Metadata (timestamps, counts, secondary lines, file paths)     | **11 px**                                             | 400 / 1.35                 |
  | Status-bar shortcut keys **and** labels (was 9 px, too small)  | **12 px**                                             | key 600, label 400 / 1     |
  | Code and mono identifiers (feed, diff, branch names, commands) | 12 → **13 px**                                        | 400 / 1.5 (diff 1.45)      |
  | Chips, badges, tags                                            | **11 px** (10 px uppercase tags only with 600 weight) | 500 / 1                    |
  | Tooltips                                                       | **12 px**                                             | 400 / 1.4, max 320 px wide |
  | `kbd` keycaps                                                  | **11 px** mono                                        | 500 / 16 px box            |
  | Page titles / dialog titles                                    | 16–20 px                                              | 600 / 1.3                  |

- **WUI-HF-3 Fonts.** UI text in the sans family (Manrope), code and
  identifiers in JetBrains Mono. Mono is not used for ordinary menu labels or
  navigation (the hamburger menu's mono links are an anti-pattern).
  Tabular numerals for counts, costs, times and percentages that update.

### Contrast

- **WUI-HF-4 Text contrast.** Text meets WCAG AA: ≥ 4.5:1, or ≥ 3:1 for
  ≥ 24 px regular / ≥ 18.66 px bold, on the surface it sits on, in both
  themes. This includes muted metadata, placeholders, disabled-but-readable
  labels and status-bar hints. Measured today and failing:

  | Token on surface                                   | Now        | Fix                                                             |
  | -------------------------------------------------- | ---------- | --------------------------------------------------------------- |
  | dark `--text-muted` #475c85 on `--surface-section` | **2.59:1** | e.g. #8190b6 (≥ 4.76:1 on section, popup and hover fills)       |
  | dark `--text-muted` on `--surface-popup` #16213a   | **2.39:1** | same token fix                                                  |
  | dark `--text-ghost` (white 30 %) on section        | **2.70:1** | decorative/disabled only, or raise to the new muted value       |
  | light `--text-muted` #7c7c7c on `--surface-card`   | **3.76:1** | e.g. #6b6b6b (≥ 4.79:1 on white, card and hover fills)          |
  | light `--text-ghost` (black 30 %) on white         | **2.12:1** | decorative/disabled only                                        |
  | light `--status-warning` #ca8a04 as text on white  | **2.94:1** | darker text tone (e.g. yellow-700) for text; keep 600 for fills |

  Text that is truly disabled (a control that cannot be used) is exempt but
  must still be legible (≥ 3:1 preferred) and paired with a non-colour cue
  (no hover, `cursor-not-allowed`).

- **WUI-HF-5 Non-text contrast.** The boundary that identifies a control
  (input outline, an unfilled button's border, a toggle's track, a
  segmented control's selected segment, a checkbox, a popup's edge against
  what it overlaps) and every focus
  indicator reach ≥ 3:1 against the adjacent colour. Section dividers between
  regions are decorative and exempt — they stay subtle (TDP-AREQ23). Measured
  today: dark `--border-popup` #34476d on the chrome surface 1.87:1 (popup
  fill vs chrome 1.08:1), dark `--border-interactive` 1.20:1, light
  `--border-popup` #b8c2d0 on white 1.80:1, light `--border-interactive`
  1.47:1. A popup may meet the rule by border **or** by a fill+shadow
  combination that a reviewer can see at a glance; a control boundary token
  around #5a6f9c (dark, ≥ 3.0:1 on every chrome surface) and #7f8a9c (light,
  ≥ 3.1:1) is the reference.
- **WUI-HF-5a One boundary per separation** (the operator, 2026-11-24:
  "too heavy on high-contrast borders … particularly bad when they are close
  to each other, but not aligned"). The ≥ 3:1 edge of WUI-HF-5 is for
  controls and popups only. Cards, panels, tables and section rules use the
  structural hairline (`--border-default`, 1.2–1.7:1) or no border; chips,
  tags, badges and key caps are fills. No nested or doubled frames; two
  close parallel edges share one inset/gutter token or one of them goes.
  The rule and the tokens are in [Design-System.md](Design-System.md#borders).
- **WUI-HF-6 Colour is never the only signal.** Status, author, priority,
  active/idle, selection and error each pair colour with a shape, icon, text,
  weight or position. Colour-blind check: the dark and light status pairs
  (running/waiting, success/error) remain distinguishable in a deuteranopia
  simulation by their glyph or label.

### Targets and states

- **WUI-HF-7 Target sizes.** Every pointer target is ≥ 24×24 px (WCAG 2.2
  2.5.8), or undersized with no other target inside a 24 px circle around
  it. Primary controls (Go/Send, dialog buttons, the bar's icon buttons,
  sidebar toggles) are ≥ 28 px, 32 px preferred in dialogs. Row targets in
  lists and menus are ≥ 28 px tall. Known failures: the Manager chevron
  (16 px, adjacent to an avatar), 12 px timeline ticks without a larger hit
  area, 20 px status-bar hints (pass only by spacing — keep ≥ 8 px gaps).
- **WUI-HF-8 Consistent icon-button states.** Icon buttons that sit together
  share one state set, defined once (`barIconButtonClass`):
  rest `--text-secondary` on transparent; hover `--surface-hover` fill and
  `--text-heading`; pressed/on (a shown panel, an open popup) `--brand-primary`
  glyph; focus-visible the focus ring (`focus-ring`: 3 px `--focus-ring-width`,
  6 px in large-screen mode, `--border-active`, ≥ 3:1); disabled
  `--text-muted`, no hover fill, `cursor-not-allowed`. No icon button of the
  same group differs at rest (the operator's "share icon using a different
  color"), no ad-hoc `ring-cyan-400`, no `opacity-40` disabled variant beside
  a `text-muted` one.
- **WUI-HF-9 Focus visibility.** Every interactive element shows a visible
  focus indicator on keyboard focus (`:focus-visible`), never only a
  background tint that fails 3:1; focus is never clipped by an
  `overflow-hidden` parent; a closed popup returns focus to its trigger.
- **WUI-HF-10 Hover, active, selected, disabled** are distinct from each
  other and from rest in both themes: hover ≠ selected (selected adds a
  brand tint or a 2 px indicator, not only the hover fill).

### Motion

- **WUI-HF-11 Motion.** UI transitions are short: 100–150 ms for popups
  (fade + ≤ 4 px translate or 0.98→1 scale), ≤ 150 ms for sidebar maximize,
  ≤ 200 ms for colour/height changes. Nothing bounces. No infinite animation
  runs while the terminal is shown
  ([TDP-AREQ15](../WebUI-Task-Details-Page.md#tdp-areq15-no-infinite-animation-runs-while-the-terminal-is-shown));
  running pies rotate slowly (twice the 2026-11-18 period).
- **WUI-HF-12 Reduced motion.** While motion is off (`data-motion="off"`:
  `ui.motion` is Off, or System on an OS that asks for reduced motion;
  [Design-System.md § Motion](Design-System.md#motion); the operator,
  2026-11-25: "The use of animations should be controlled by a configuraton
  value everywhere") every transition and animation has zero length, pies
  and the strip's live marker are static (state still shown by colour +
  glyph), `animate-ping`/`animate-pulse` are off, and scrolling is instant.

## Evaluation criteria

In order. Criteria 1–6 are the original ones (kept); 7–13 were added for the
campaign. A review answers each that applies to the group.

1. **Border subtlety.** Section borders are near-invisible (one low-contrast
   1 px token). No border is the first thing the eye sees: column separators,
   file separators, diff gutters, sticky headers recede behind content. (This
   applies to **section** borders; control and popup boundaries follow
   WUI-HF-5 and criterion 7.)
2. **Typography consistency.** One size and weight per hierarchy level
   (WUI-HF-2): all row titles alike, all metadata alike, all body text alike,
   all popup items alike, across surfaces.
3. **Spacing rhythm.** A 4 px grid; consistent padding inside rows, cards and
   popups; the gaps between left sidebar and centre and between centre and
   right sidebar weigh the same; the two sidebars' headers and filter boxes
   align.
4. **Colour harmony.** Accents belong to one palette; no jarring or
   over-saturated element; status colours distinguishable without being loud;
   no hard-coded Tailwind palette colours (`text-cyan-300`, `bg-gray-700`,
   `border-purple-400/30`) where a token exists.
5. **Information density.** Compact without being cramped; every pixel earns
   its place; vertical economy in the feed and the sidebars (per-surface
   budgets); chrome (top bar + status bar) ≤ 86 px of the viewport height.
6. **Professional polish.** Looks like a shipping product from a well-funded
   company: no stray pixels, no clipped text, no misaligned baselines, no
   placeholder copy, no dev-only labels.
7. **Affordance recognizability.** From a still screenshot a reviewer can
   name every button, input, chip, tab, toggle, link, popup edge and the
   current selection. Inputs read as inputs (fill or ≥ 3:1 outline, a
   placeholder that names the action), buttons as buttons, tabs show the
   active one, clickable text is distinguishable from static text.
8. **Popups and overlays.** One elevated surface (`.popup-surface`: one fill,
   one border, one radius, one shadow), one padding and type scale; a visible
   boundary against whatever they overlap (WUI-HF-5); anchored to their
   trigger (edge-aligned, 4 px gap, flipping at the viewport edge, never
   clipped by a scrolling parent); arrow keys move, Enter chooses, Escape
   closes and returns focus; max sizes (≤ 70 vh tall, ≤ viewport − 16 px wide,
   content scrolls inside); modals centred with one backdrop. Details:
   [WebUI/modals-and-popups.md](WebUI/modals-and-popups.md).
9. **Scroll areas.** Rails blend into the background (transparent track);
   thumbs auto-hide while the pointer is not over the area and show on hover,
   focus-within and while dragging (`.scrollbars-autohide`); one width
   (10 px, 8 px in code); no double scrollbars; no horizontal page scroll.
10. **Alignment across columns.** The left and right filter boxes share a top
    edge (± 1 px); tab bars and sidebar headers share a height; row baselines
    in adjacent columns line up where the rows are peers; the top bar's
    slots line up with the columns below where they belong to them (sidebar
    toggles over their sidebars).
11. **Density at four widths.** Judge at 900, 1280, 1600 and 1920 px (height
    1000): at 900 nothing overlaps or clips and the right drop order holds; at
    1280 the default layout is comfortable; at 1600/1920 extra width goes to
    content (more card columns, wider centre up to the measure), not to empty
    bands.
12. **Both themes.** Every criterion holds in dark (NeonCyan) and light
    (Figma); a fix in one theme is checked in the other; no element vanishes
    or glows in one theme only.
13. **Accessibility basics.** WUI-HF-4 to WUI-HF-12: contrast, targets,
    focus, motion.

## Review groups

The unit of review is a **group**: a named set of stories × sizes × themes
seen side by side by one reviewer, so consistency between them can be judged.
The group catalogue (`shell`, `popups`, `sidebars`, `feed`, `activity-feed-gui`,
`instruction-card`, `center-views`, `feedback`, `components`,
`states-<surface>`, `themes`, `secondary-pages`, `cross-screen`) and the
capture conventions (sizes `900`/`1280`/`1600`/`1920`, themes
`dark`/`light`) are in
[WebUI/README.md → Review group catalogue](WebUI/README.md#review-group-catalogue).
Each per-surface brief's section 9 names its groups and exact Storybook ids.

A finding about a group is fixed at the shared token or component level, and
the whole group is re-captured and re-reviewed, not only the story that
showed it.

The `shell` group itself (owned by this brief): `pages-home--new-conversation`,
`pages-home--conversation`, `pages-taskdetails--default`,
`pages-dashboard--default`, `pages-home--left-sidebar-maximized`,
`pages-home--changes-sidebar-maximized`, at 900, 1280, 1600 and 1920, dark
and light. It checks WUI-SH-1 to WUI-SH-8 and that the four pages read as one
product; the same stories at 1280 dark with `--window-controls` `macos`,
`windows`, `linux-right` and `linux-left` check WUI-SH-9.

The `phone` group (also owned by this brief) is the installed app on a phone
(WebUI-PRD.md WUI-PHONE-AREQ1): `pages-home--new-conversation-i-phone`,
`pages-taskdetails--default-i-phone`, `pages-notes--new-note-i-phone` and
`pages-settings--notifications-i-phone` at `mobile` (390 × 844), and
`pages-home--new-conversation-pixel`, `pages-taskdetails--default-pixel`,
`pages-notes--new-note-pixel`, `pages-notes--list-pixel` and
`pages-settings--general-pixel` at `pixel`
(412 × 915), and `pages-taskdetails--phone-keyboard-live-call` (a live call
with a simulated on-screen keyboard) at `phone360` (360 × 640), dark and
light. Each story sets the shell's
`--safe-area-inset-*` tokens to its phone's insets, because Storybook cannot
create real ones. It checks WUI-PHONE-AREQ1: 44 px targets that do not
overlap, the bands padded once by the insets, and no sideways scroll.

Exit (per group): rating ≥ 8/10, only minor or subjective notes left, every
state intentional, both themes; at most 4 rounds before escalating to the
operator with screenshots.

## Benchmarks

Public screenshots of comparable products (Cursor, Windsurf, Copilot agents,
Devin, Codex web, Claude Code web, Linear, Vercel, GitHub, Raycast, Zed,
Warp, and chat UIs — Slack/Discord threads, ChatGPT, Claude.ai — for the
feed) are indexed with their source URL, what each shows and what to learn in
[WebUI/benchmarks.md](WebUI/benchmarks.md); the images live outside git under
`~/.cache/ah/design-captures/benchmarks/`. A reviewer may receive the
matching benchmark set with a group, to calibrate the target, not to copy it.

## How to report

200–300 words, in this order:

1. **One-sentence impression** of the group as a whole.
2. **Issues with exact locations**, most severe first: the story id, size and
   theme, the element, and what is wrong (e.g. "`pages-taskdetails--default`
   1280 dark, status bar: `New conversation` label 2.6:1 on the bar").
   Cite requirement ids (`TOP-4`, `WUI-HF-2`) where one applies.
3. **Pass/fail per critical requirement**: one line each for WUI-HF-2,
   WUI-HF-4, WUI-HF-5, WUI-HF-7, WUI-HF-8, WUI-HF-9, criteria 7 and 8, and
   the critical ids the surface brief marks (its section 9).
4. **Top 3 fixes**, each with a token- or CSS-level suggestion (the token to
   change and its proposed value, the shared class to use, the Tailwind
   utility to replace).
5. **Rating 1–10** against this brief and the surface brief (10 = indistinct
   from the best benchmark; 8 = ship it with minor notes; 5 = clearly
   unfinished).

## Design token usage

Components use the semantic tokens of `webui/app/src/app.css`, never
hard-coded Tailwind palette colours. This keeps the two themes consistent and
lets a token change sweep the app.

**Token families:**

- `--surface-*` — backgrounds: `surface-page`, `surface-section` (the
  shell's one chrome/column background), `surface-card`, `surface-overlay`,
  `surface-hover`, `surface-elevated` (raised elements), `surface-inset`
  (recessed areas, code blocks), `surface-input` (filter boxes and the
  search box, WHOME-AREQ9), `surface-popup` (every popup, with
  `--border-popup` and `--shadow-popup` through `.popup-surface`)
- `--text-*` — text: `text-primary`, `text-secondary`, `text-muted`,
  `text-ghost` (decorative only after WUI-HF-4), `text-heading`,
  `text-inverse`
- `--border-*` — borders: `border-default`, `border-subtle` (section
  dividers), `border-active`, `border-interactive` (buttons, inputs; must
  meet WUI-HF-5), `border-popup`
- `--brand-*` — accent: `brand-primary`, `brand-hover`, `brand-light`,
  `brand-glow` (transparent in light; not for UI text)
- `--status-*` — semantic status: `status-success`, `status-active`,
  `status-warning`, `status-error`, `status-neutral`
- `--scrollbar-*` — thumb and track; the track is transparent in the shell
- `--card-min`, `--card-split` — the prose-card layout of WUI-HF-1

**What to avoid:** hard-coded Tailwind colours such as `bg-gray-700`,
`text-cyan-300`, `text-gray-400`, `border-white/[0.08]`, `bg-black/50` in
components; overriding `.popup-surface`'s border or radius at a call site
(`rounded-xl`, `border-bdr-subtle`, `border-purple-400/30`); per-component
focus rings. Replace them with their semantic equivalents or a shared class.

## Small-screen & phone viewports

Operator direction (2026-12-18): _"The hub is complicated system and it
frequently has issues. I'd love to have it accessible while I'm away and the
UIs definitely need to improve their support for working well on small
screens."_

### MOBILE-AREQ1: Responsive single-column shell at phone widths (`<= 768px`) `[status:proposed]`

- **Outcome:** At viewport widths `<= 768px` (covering 390×844 and 375×812
  phones in portrait), the WebUI shell collapses to a single-column layout
  with zero horizontal page overflow (`scrollWidth <= innerWidth`). Left and
  right sidebars are closed by default on phone entry and open as full-screen
  or sheet overlays with a clearly visible close control; selecting a
  navigation target closes the drawer automatically.
- **Rationale:** Desktop 3-column shells squeeze the active session and inbox
  into unusable strips on a phone screen while travelling.
- **Observation:** Playwright assertions at 390×844 and 375×812 confirm
  `document.documentElement.scrollWidth <= window.innerWidth`, closed
  sidebars on initial load, overlay open/close, and auto-close on navigation.

### MOBILE-AREQ2: Touch-safe controls and non-zooming inputs on phones `[status:proposed]`

- **Outcome:** At phone viewports (`<= 768px`), every primary interactive
  control (navigation toggles, tab switches, inbox actions, submit/send
  buttons, drawer close buttons) meets a `>= 44×44px` tap target, and text
  inputs/composers use `font-size >= 16px` so mobile Safari and Chrome do
  not auto-zoom on focus. The viewport uses `viewport-fit=cover`, `100dvh`,
  and `env(safe-area-inset-*)` padding so bottom composers stay clear of
  mobile browser chrome and home indicators.
- **Rationale:** Sub-44px hit targets and iOS focus-zoom break one-handed
  triage and prompting on phones.
- **Observation:** Playwright bounding-box and computed-style checks at
  390×844 verify `>= 44px` interactive hit targets and `>= 16px` composer
  font sizes without altering `>= 1280px` desktop layout.

### MOBILE-AREQ3: Top bar, inbox, session feed, and feedback frames stay usable on small screens `[status:proposed]`

- **Outcome:** On phone viewports (`<= 768px`), the top bar wraps or moves
  secondary metadata into an overflow/drawer control without clipping the
  title or primary actions; the inbox list, session activity feed, manager
  chat, and embedded `FeedbackFormFrame` render full-width with readable
  wrapping, sticky/reachable composer or submit controls, and no sideways
  scroll.
- **Rationale:** Monitoring sessions, answering inbox questions, and talking
  to the Manager are the primary mobile workflows when away from a desk.
- **Observation:** Phone-viewport Storybook and Playwright interaction tests
  exercise inbox selection, feedback submission, and manager/session prompt
  submission at 390×844 and 375×812, plus a `1280×800` negative control
  confirming desktop layout is unchanged.

### MOBILE-AREQ4: Mobile layout regression coverage `[status:proposed]`

- **Outcome:** Phone-viewport regressions at 390×844 and 375×812 (both Neon
  Cyan and Figma Clean themes) run in the WebUI test suite, failing if any
  page introduces horizontal overflow, sub-44px primary controls, or
  auto-opened sidebars covering the main view.
- **Rationale:** Desktop-only visual checks silently regress mobile usability
  as new panels and toolbars are added.
- **Observation:** Automated WebUI mobile regression test suite passes in
  headless Chromium with falsifying CSS mutations verified red before
  restoration.

## See also

- [WebUI/README.md](WebUI/README.md) — the per-surface briefs and their format
- [WebUI-PRD.md](../WebUI-PRD.md),
  [WebUI-Task-Details-Page.md](../WebUI-Task-Details-Page.md) — requirements
- [Visual-Design-Iteration.md](../../ah-lib/guides/Visual-Design-Iteration.md)
  and
  [How to Iterate on Visual Designs](../../docs/contributors/how-to-iterate-on-visual-designs.md)
  — the review loop
