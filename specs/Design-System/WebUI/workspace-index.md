<!-- cspell:words AREQ AREQs areqs judgeable nonconforming taskdetails workspaceswitcher hiddenInset visibile breadcrumps -->
<!-- cspell:ignoreRegExp /[a-z0-9]+(-[a-z0-9]+)*--[a-z0-9-]+/g -->

# Workspace index (issues and AREQs) — design brief

**Prefix:** `WSI` · **Surface:** the workspace index browse page
(`/workspaces/:id/issues`, `/workspaces/:id/areqs`) and the index counters of
the workspace switcher · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria, report format),
[Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md). The top bar is owned by
[top-bar.md](top-bar.md) (TOP), the left sidebar by
[left-sidebar.md](left-sidebar.md) (LSB), the filter box's look and its `?`
menu by [right-sidebar.md](right-sidebar.md) (RSB-6..RSB-11), the switcher
popup's frame by [modals-and-popups.md](modals-and-popups.md) (POP). This
brief owns the centre column (toolbar, cards, grid), the contents
in the right sidebar, the page-level states, and the switcher's counters.

**Implements:**
[Workspace-Index.md](../../Workspace-Index.md):
[WSIX-AREQ1](../../Workspace-Index.md#wsix-areq1-each-workspace-in-the-selector-popup-shows-its-issue-count-and-its-outstanding-areq-count-statusapproved)
(the counters),
[WSIX-AREQ2](../../Workspace-Index.md#wsix-areq2-a-count-that-is-not-known-is-not-shown-statusapproved)
(unknown counts),
[WSIX-AREQ3](../../Workspace-Index.md#wsix-areq3-clicking-a-counter-opens-the-browse-page-on-the-matching-tab-and-closes-the-popup-statusapproved)
(counter links),
[WSIX-AREQ4](../../Workspace-Index.md#wsix-areq4-the-browse-page-lists-filters-sorts-and-shows-one-item-in-detail-statusapproved)
(the page),
[WSIX-AREQ5](../../Workspace-Index.md#wsix-areq5-the-issue-status-rule-statusproposed)
and
[WSIX-AREQ6](../../Workspace-Index.md#wsix-areq6-the-areq-status-rule-statusproposed)
(the statuses),
[WSIX-AREQ7](../../Workspace-Index.md#wsix-areq7-the-counts-and-listings-come-from-the-daemons-in-memory-index-statusproposed)
(the source); the issue file format of
[Issue-Files.md](../../../ah-lib/specs/Issue-Files.md) (§ Required properties,
§ Required sections, § The `:status:` Vocabulary, § Closure Is Deletion); the
daemon's index of
[Agentic-Issue-Tracking.md → The Daemon's In-Memory Index](../../Agentic-Issue-Tracking.md#the-daemons-in-memory-index);
the endpoints of [REST-Service/API.md → Workspaces](../../REST-Service/API.md#workspaces);
the shell of
[WHOME-AREQ7](../../WebUI-PRD.md#whome-areq7-the-home-page-is-the-task-details-pages-shell-views-and-viewmodels-with-one-definition),
[TDP-AREQ17](../../WebUI-Task-Details-Page.md#tdp-areq17-a-manager-conversation-is-a-chat-with-the-changes-sidebar),
[TDP-AREQ18](../../WebUI-Task-Details-Page.md#tdp-areq18-the-top-bar-is-one-decluttered-row-shared-by-every-page)
and the global search of
[TDP-AREQ20](../../WebUI-Task-Details-Page.md#tdp-areq20-the-search-box-completes-in-a-dropdown-below-it);
the filter language of
[WHOME-AREQ9](../../WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help).

**Operator decisions** (2026-11-23, verbatim). On the switcher: "In the
workspace selector popup, there should be counters showing the number of
issues per workspace and the number of outstanding/unimplemented AReqs. If I
click these counters, I should be taken to a page where I can browse them."
On the page: "The search in the upper right corner should remain global (i.e.
the same control and behavior we use on the task details page). You can
introduce a filter box with the typical "Type ? for help" and auto-completion
menu for filtering the listings on the page. Make sure you are not making up a
design that the implementation cannot deliver as specified. The metadata for
areqs is quite light and they are quite short in practice. The issues files
are specified in the issue files spec. … I think we can keep the sidebar with
running sessions on the pages that list issues and areqs. This will preserve
a bit more the layout of the top bar (the sidebar buttons won't go away). The
central column will host the issues/areq and the changes sidebar will host
the loaded contents. Hiding the sidebars will allow the central column to
display larger cards in multiple columns. When the sidebar is not shown, the
issues and areq can expand below their row/card as an accordion menu."
Reversed on 2026-11-24 (verbatim): "I've changed my mind regarding the behavior of clicking an issue or AREQ while the sidebar is collapsed. This should just open the sidebar". The accordion is gone; the
grid with the sidebars hidden stays (§ 2.8).

**Code today:** `webui/app/src/pages/workspace-index/WorkspaceIndexPageView.tsx`
and `workspace-index-page-vm.ts`, `webui/app/src/viewmodel/workspace-index-vm.ts`
(statuses, tones, filter keys, sorts, counter texts),
`webui/app/src/components/layout/WorkspaceIndexCounters.tsx` and
`WorkspaceSwitcher.tsx`, the shared `HistorySearch`, `TaskDetailsShell`,
`PageTopBar`/`TopBarSearch`, `WorkspaceSidebar`, `lib/org-to-markdown.ts`.
The card list, the page frame, the shell's ViewModel and the list's keys
are `webui/app/src/components/browse-page/` (since 2026-12-03), shared with
the inbox page ([inbox-page.md](inbox-page.md)): a change to them is checked
on both pages.
Stories: `src/stories/pages/WorkspaceIndex.stories.tsx` (`Pages/Workspace
Index`, 9 stories) over `stories/fixtures/workspace-index.generated.json`
(this repository's own issues and AREQs, a 60-issue and 80-AREQ sample), and
`components/layout/WorkspaceSwitcher.stories.tsx` (`with-index-counters`,
`index-counters-loading`). Introduced by `043c1f69e4` (spec) and `e897f1e376`
(page).

**What may be shown.** Everything on this page comes from five REST answers:
`WorkspaceIndexSummary` (counts by status, `legacyMarkdown`, `uncarded`),
`WorkspaceIssue` (`name`, `path`, `title`, `status`, `statusText`, `recorded`,
`observedIn`, `area`), `WorkspaceIssueDetail` (adds the org `text`,
`truncated`), `WorkspaceAreq` (`id`, `title`, `specPath`, `line`, `status`,
`statusTag`, `text`, `milestones[{ file, id, title, status }]`) and
`WorkspaceAreqDetail` (adds `section { heading, startLine, text, truncated }`),
each list with `revision`, `computedAt` and `truncated`. AREQ metadata is light
and cards are short (operator). A design that needs anything else fails
WSI-1.

## 1. Purpose and top workflows

The page answers "what is open in this workspace, and what is written but not
built?" from the files themselves (the issue files under `issues/`, the AREQ
cards in `specs/`), in the task page's shell so the running sessions stay in
view. It should read like a calm tracker list in a pro tool (Linear's issue
list, GitHub's issue index, VS Code's problems view): status legible at a
glance, the text one keystroke away, nothing invented around the files.

Top workflows:

1. **See the size of the backlog per workspace** in the switcher popup (live
   issues, outstanding AREQs) and **jump** to either list in one click.
2. **Scan the live issues** newest first; narrow by `status`, `area`,
   `recorded`, `observed` or free words in the filter box.
3. **Find the AREQs that wait**: `proposed` (on the operator), `approved` (on
   a plan), `planned` (with the milestone that cites it).
4. **Read one item** in full (the issue file rendered, or the AREQ card with
   its milestones and spec section) without leaving the list; move through
   items with `j`/`k`.
5. **Switch tabs** (`[`/`]`) and keep the running sessions in the left
   sidebar.
6. **Widen to an overview**: hide both sidebars for cards in columns, the
   selected card's contents opening under its row.

## 2. Elements and states

### 2.1 Data and shell

- **WSI-1** **Only served data.** Every visible value on the page and in the
  counters maps to a field listed in "What may be shown" or to text inside
  the item's own file. No assignee, priority, label, owner, avatar, comment
  count, activity, progress, evidence summary, "updated" time, or a
  milestone's progress is shown unless the file's own text contains it.
  Fails on any invented column, chip or metric.
- **WSI-2** **The shell is the task page's** (WSIX-AREQ4, WHOME-AREQ7): the
  shared top bar (TOP), the left sidebar of running sessions and
  conversations (`WorkspaceSidebar`, LSB, unchanged here), the centre column,
  the right sidebar in the changes sidebar's place, the shared status bar.
  Its toggles, resize handles and maximize gestures are the shell's
  (WUI-SH-4..WUI-SH-7); no page-specific chrome.
- **WSI-3** **Top bar slots:** left toggle, hamburger, the workspace switcher
  as the first crumb, the tab's title (`Issues` or `AREQs`), the global
  search, the right toggle. No pie, priority, agents, Share or Open in IDE
  (no branch here; TOP-2). The right toggle's tooltip names what it shows
  ("contents"), not "changes".
- **WSI-4** **The global search is the task page's control and behaviour**
  (`TopBarSearch`, ⌘K / Ctrl+K, completion dropdown, TDP-AREQ20; operator
  decision). It never filters the listing; the filter box does. Same width,
  height, placeholder style and position as on the task page at every size.
- **WSI-5** **Electron window controls.** On every OS the Electron app draws
  the whole window and the OS window controls are drawn over the top bar
  (macOS's traffic lights at the top-left, Windows' and Linux's buttons at
  the top-right; Agent-Harbor-GUI.md § Window Management). The page uses the
  shared top bar, which reserves the window-controls safe area
  (WebUI-Design-Brief.md WUI-SH-9, top-bar.md TOP-57): with the Storybook
  global `windowControls` on (`macos`, `windows`, `linux-right`,
  `linux-left`), the left toggle, hamburger and workspace crumb start right
  of a leading inset, the trailing controls end left of a trailing one,
  nothing is drawn under the controls, and the bar's height and axis are
  unchanged. Every review capture of this brief is taken with that global
  on (`macos`, and `windows` for the trailing side).
- **WSI-6** **Document title** `Issues — Agent Harbor` / `AREQs — Agent
Harbor`; the `<h1>` is the tab's title in the bar, not repeated in the
  centre.

### 2.2 The centre toolbar (tabs, filter box, count, sort)

- **WSI-7** **Two rows, aligned with the left sidebar's header block.** Row
  one holds the tabs (and, at its end, the count and the sort); row two holds
  the filter box at full width. Row one's height equals New Conversation's
  row and row two's top edge equals the left filter box's top edge (±0 px at
  1280 and 1920, ±1 px at 900 and 1600; the `sidebars` rule LSB-53 applied
  to the centre); the toolbar's bottom rule continues the left header's
  rule on one y. The toolbar and the card grid under it share one inset,
  `inset-panel` (8 px, the sidebars'; Design-System.md, "Insets and
  gutters"): the filter box's left and right edges and the grid's outer card
  edges are on the same x (the border rule, point 5 — they were 4 px apart
  on both sides with a 12 px grid padding under an 8 px toolbar).
- **WSI-8** **Tabs** `Issues` · `AREQs`: a `tablist` of two tabs, ≥ 28 px
  tall (today 24 px), the selected one marked by a fill step **and** a
  ≥ 3:1 cue (brand underline or border), the rest label at ≥ 4.5:1. `[` and
  `]` switch tabs; each tab keeps its own filter and sort while the page is
  open.
- **WSI-9** **The filter box is the sidebars' `HistorySearch`** (WSIX-AREQ4):
  the same height, radius, fill, border and type as the left and right
  sidebars' boxes (RSB-6..RSB-11), placeholder `Filter issues… Type ? for
help` / `Filter AREQs… Type ? for help`, untruncated at ≥ 280 px.
- **WSI-10** **Its keys are only the served fields:** issues `status`,
  `area`, `recorded`, `observed`; AREQs `status`, `spec`, `milestone`; the
  `!` sigil for `status`; free words over the rest (WSIX-AREQ4). The `?`
  menu lists exactly these keys with their one-line descriptions; the value
  completion offers values present in the listing. A key not in this list in
  the menu fails WSI-1.
- **WSI-11** **The default query is visible and editable:** the issues tab
  opens on `!filed,provisional,open,in_progress`, the AREQs tab on
  `!proposed,approved,planned`, rendered as the filter language's token
  chip(s): a neutral tonal fill (the `.chip-neutral` tint) with no edge of
  its own inside the bordered box, never clipped mid-token, with a clear
  (×) control ≥ 24 × 24 px.
- **WSI-12** **The count** reads `45 of 60 issues` / `63 of 80 AREQs` (shown
  of listed, with the noun), tabular mono 11–12 px at ≥ 4.5:1 (today
  `text-muted`, 2.6:1 in dark). While the listing loads, or when it failed,
  no count is shown (never `0 of 0`; WSIX-AREQ2's rule on the page).
- **WSI-13** **Under the default filter the count agrees with the switcher**:
  the shown number equals the switcher's counter for the same `revision`
  (809 live issues ⇒ `809 of 1002`). The list and the counters come from
  one index, which holds at most 5,000 files of each kind
  ([Agentic-Issue-Tracking.md → The Daemon's In-Memory Index](../../Agentic-Issue-Tracking.md#the-daemons-in-memory-index));
  when the list answer is `truncated`, the count says so
  (`809 of the first 5,000 indexed`) and a one-line notice under the
  toolbar says that the workspace's other files are not indexed, so no
  filter can find them. The bound counts files, not cards: on the AREQs
  tab, whose cards come from spec files and can outnumber them, a
  truncated count keeps the AREQ total and names the files
  (`430 of 6,200 AREQs from the first 5,000 spec files indexed`; below
  1024 px `430 of 6,200`), never a fraction over the bound
  (`6200 of the first 5,000`), and the notice names spec files. A
  story whose fixture shows `45 of 60` beside a switcher counter of `809`
  without a truncation notice fails.
- **WSI-14** **Sort**: a labelled control (`Sort: Newest`, `Title`, `Status`
  for issues; `Id`, `Spec file`, `Status` for AREQs) ≥ 28 px tall, in the
  shared input style (not a bare native `<select>` with the platform's
  arrow and popup), its label at ≥ 4.5:1.

### 2.3 Issue cards (WSIX-AREQ4, WSIX-AREQ5, Issue-Files.md)

- **WSI-15** **An issue card shows exactly:** the status pill, the
  `:recorded:` date (right-aligned, mono), the title (`#+TITLE:`, two lines
  max, ellipsis, full title in the tooltip) and the `:area:` line (one
  line, mono, ellipsis, full value in the tooltip). Nothing else.
- **WSI-16** **Org inline markup is rendered, not printed:** `=verbatim=`
  and `~code~` in `:area:` (and in titles) render as code or plain text;
  the literal `=` and `~` markers never appear (today
  `=crates/ah-voice/src/correction.rs=; …` shows raw). Fails.
- **WSI-17** **A `nonconforming` card shows its `:status:` text** after the
  pill (e.g. `fixed in 4989e26d95`), muted at ≥ 4.5:1, one line — the reason
  it is listed (WSIX-AREQ5: listed "with its full `:status:` text"). A card
  with no `:status:` property says `no :status:`.
- **WSI-18** **Card box:** the one card surface (`SESSION_CARD_SURFACE`:
  `--surface-elevated` with the structural hairline `--border-default`,
  never the control edge), 6 px radius, `inset-card` padding (10 px), and
  the `gutter-grid` gap (8 px) between cards, rows and columns alike; the
  loading skeletons use the same box. The selected card's edge is the brand
  colour (a state, not a frame). Row rhythm inside: pill row 20 px, title
  18 px lines, meta 16 px.
- **WSI-19** **Density:** at 1600 × 1000 with both sidebars shown, the
  issues tab shows ≥ 8 whole cards without scrolling (today 9; keep it).

### 2.4 AREQ cards (WSIX-AREQ4, WSIX-AREQ6)

- **WSI-20** **An AREQ card shows exactly:** the status pill, the id (mono,
  semibold), the title (or the id when the heading has none), the card's
  short text (plain prose, ≤ 4 lines, ellipsis), the spec file and line
  (`specs/Workspace-Index.md:54`, mono, the file part truncating from the
  left so the name and line stay visible), and one chip per citing milestone
  (`M5 · partially completed`). Nothing else.
- **WSI-21** **Milestone chips** are `.chip-neutral`: a tonal fill with no
  edge (the border rule: chips are fills; a card with four outlined chips
  drew forty rings on a screen). They use words, not identifiers
  (`partially_completed` → `partially completed`), 10–11 px at ≥ 4.5:1,
  ≥ 20 px tall, the milestone's title and file in the tooltip; more than
  three chips collapse to `+N`.
- **WSI-22** **The `[status:…]` tag** is not on the card (the pill states
  the computed stage); it appears in the contents (WSI-33) because the
  stage and the tag can differ (`planned` from `[status:approved]`).
- **WSI-23** **Card text is the card's own prose:** inline Markdown reduced
  to plain text (no `**`, backticks or link syntax); a leading `□`/`☑` glyph
  from the spec stays as written.
- **WSI-24** **Equal-height rows in the grid:** cards of one grid row share
  one height (stretch), so the grid reads as rows, not a ragged masonry
  (today `items-start` leaves 40–60 px steps between neighbouring cards).

### 2.5 Status pills (WSIX-AREQ5, WSIX-AREQ6)

- **WSI-25** **The pill shows the status word** (`open`, `in progress`,
  `proposed`, …) in 10–11 px semibold, ≥ 20 px tall, its text ≥ 4.5:1 on
  its fill in both themes; colour is never the only signal.
- **WSI-26** **Tones are distinct where the decision differs:** the three
  outstanding AREQ stages (`proposed` waits on the operator, `approved` on a
  plan, `planned` on its milestone) use three distinguishable tones (today
  `approved` and `planned` share one tone and read the same as `proposed` in
  dark); `implemented` is the success tone; `rejected`, `superseded`,
  `withdrawn` neutral. For issues, `in_progress` is the active tone,
  `provisional` warning, `filed` neutral, `nonconforming` a warning outline
  (the file says it should not exist), and `open` — the normal state of
  most listed files — is **not** the error tone (today 45 red `OPEN` pills
  make the default view an alarm wall). Fails.

### 2.6 List, grid and selection

- **WSI-27** **The listing is a grid** of auto-fill columns, ≥ 20 rem each
  (WSIX-AREQ4): one column in the centre with both sidebars shown at
  1280–1600, two at 1920, and with both sidebars hidden 2 at 900, 3 at
  1280, 4 at 1600, 5 at 1920; 8 px gaps, 12 px padding.
- **WSI-28** **Selected card:** a ≥ 3:1 cue against the centre (brand
  border 1.5–2 px all round, never a left bar (Design-System.md, "Borders", rule 7)) plus a fill step, distinct from hover; the
  selected item is in the URL (`?item=`), and a deep link scrolls it fully
  into view on load (today `pages-workspace-index--areqs` opens with
  `WSIX-AREQ1` selected but off-screen below the `WHOME-*` cards). Fails.
- **WSI-29** **Keyboard:** `j`/`→` next, `k`/`←` previous, `↓`/`↑` one grid
  row, `/` focuses the filter, `Escape` closes the selection, `[`/`]` tabs —
  in both layouts (WSIX-AREQ4); keys typed into a field are not captured.
  The listbox has a visible focus-visible ring (today `focus:outline-none`
  with no replacement: keyboard focus is invisible). Fails.
- **WSI-30** **Hover** is a visible fill or border step in both themes that
  never moves the card; the whole card is the click target; a click opens
  the item in the right sidebar (and opens the sidebar when it is hidden,
  § 2.8); a second click on the selected card keeps it selected.

### 2.7 Contents (the right sidebar)

- **WSI-31** **Issue contents** (WSIX-AREQ4): the status pill and, when it
  differs from the status word, the `:status:` text; the title (16 px
  semibold); `File issues/<name>.org` (mono, wrapping at `/` and `-`, never
  one word per line); then the org file rendered — the `* Issue` drawer as
  a key/value table, the sections (`Observed`, `Expected`, `Evidence`,
  `Suggested direction`, `Related`, `Confirmation`) as one heading level,
  source blocks as code, links as links. The `:observed_in:` value appears
  here (drawer), not on the card.
- **WSI-32** **The drawer table** has no generic `Property | Value` header
  row; keys are mono, muted at ≥ 4.5:1, in a fixed column; values wrap
  inside the sidebar — no horizontal clipping at the 900 px layout (today the
  values are cut off at the sidebar's right edge). Fails.
- **WSI-33** **AREQ contents** (WSIX-AREQ4): pill, id, the heading's
  `[status:…]` tag as written (mono, muted), the title, `Spec
specs/<file>.md:<line>`, the card text rendered as Markdown, **Milestones**
  (id, title, status in words; one line each, status next to the title, not
  pushed to the far edge of a wide sidebar), then the spec section.
- **WSI-34** **The spec section** is a disclosure (`Spec section: <heading>
(line N)`) without a frame of its own inside the sidebar (no nested frame:
  one hairline rule above it, as above an issue's text, and its body under
  the summary) that is **collapsed by default**, so the card's own text is not
  read twice above the fold (today it is open and repeats the card verbatim
  under its own heading). Its `truncated` notice ("The section continues in
  the spec file.") is ≥ 12 px at ≥ 4.5:1.
- **WSI-35** **Contents states:** nothing selected — a short hint at the top
  of the sidebar ("Select an issue, or move with j and k."), 12 px at
  ≥ 4.5:1; loading — a skeleton of the title and three text lines; failed —
  `<item> could not be read: <reason>` with **Retry** (≥ 24 px); while the
  listing itself loads or failed, the sidebar is empty (no hint).
- **WSI-36** **Truncated file:** the `truncated` notice ("The file is longer
  than the server sends; open it in the checkout.") sits after the text, in
  the notice style, with the file path.
- **WSI-37** **Prose:** 13–14 px, line height 1.5–1.6, measure ≤ 75 ch in
  the sidebar. The sidebar is ≈ 800 px wide at
  1920 today, so its prose runs ≈ 110 ch: cap the prose column there too.

### 2.8 The right sidebar hidden: a click opens it

Amended (operator, 2026-11-24, verbatim): "I've changed my mind regarding the behavior of clicking an issue or AREQ while the sidebar is collapsed. This should just open the sidebar". WSI-38 to WSI-41
(the accordion: the contents in a panel under the selected card's row, its
attachment, its measure, its motion) are withdrawn with the accordion's code
and stories; the ids now name the new behaviour.

- **WSI-38** With the right sidebar hidden, a click on a card selects it and
  opens the right sidebar with its contents (2.7), exactly as a click with
  the sidebar open; nothing opens inside the list. A maximized left sidebar
  is restored so the contents show.
- **WSI-39** **Enter** on the selected card (the listbox focused, after
  `j`/`k` or a deep link) does the same; Enter elsewhere is the focused
  control's own (a button, a menu item) and is not taken.
- **WSI-40** With both sidebars hidden the grid keeps its columns (WSI-56);
  opening a card narrows the centre to the sidebar layout, and the selected
  card stays in view.
- **WSI-41** The sidebar opens with the shell's toggle motion (WUI-SH-6),
  none under reduced motion; the right toggle shows it pressed.

### 2.9 Page-level states

- **WSI-42** **Loading:** card-shaped skeletons in the grid's columns
  (status pill, two title lines, meta line), not blank 80 px slabs; the
  tabs and the filter box are present; no count (WSI-12); the right sidebar
  empty; the pulse stops under reduced motion.
- **WSI-43** **No match:** `No issue matches the filter.` / `No AREQ
matches the filter.` at 12–13 px, ≥ 4.5:1, with a **Reset filter** button
  that restores the default query.
- **WSI-44** **Nothing listed:** a workspace with no issue files (or no
  cards) says so in words (`No issue files under issues/.`), distinct from
  the no-match state.
- **WSI-45** **Not hosted / failed:** one centred notice in the empty-state
  style naming the workspace by its **name** (not `ws-client-projects`), with
  no tabs' counts, the filter box and sort disabled and the right sidebar
  empty. For `409` it says the server does not host the workspace's
  checkout and offers no Retry; for a failed request (network, another
  error) it says the list could not be loaded, with the reason, and offers
  **Retry**.
- **WSI-46** **What the index does not list is visible, not silent**
  (WSIX-AREQ5, WSIX-AREQ6): when `legacyMarkdown > 0` the issues tab carries
  one muted line at the end of the list (`7 legacy Markdown issue files are
not listed`); when `uncarded > 0` the AREQs tab carries one
  (`126 AREQ headings are not at the ### card level and are not listed`).
- **WSI-47** **Story consistency:** the breadcrumb's workspace item is the
  page's workspace, with its name and counters, while the selected workspace
  stays as it was
  ([WSIX-AREQ8](../../Workspace-Index.md#wsix-areq8-the-breadcrumbs-workspace-item-shows-the-selected-workspaces-counters-statusapproved));
  the `not-hosted` story names `ws-client-projects` in the crumb.

### 2.10 The switcher's index counters (WSIX-AREQ1..WSIX-AREQ3)

- **WSI-48** Every workspace row of the switcher popup (the component and
  the in-page popup on every shell page) shows, after the name and before
  the row's end, two counters: **live issues** (issue glyph) and
  **outstanding AREQs** (requirement glyph).
- **WSI-49** **Columns:** the issue counters of all rows share one left
  edge and one width, likewise the AREQ counters, regardless of the current
  row's check mark or the digit count (today `809` is 50 px and `0` is 44 px,
  so the left edges differ by 12 px). Numbers are tabular mono 11–12 px at
  ≥ 4.5:1; from 1,000 on they compact (`1.2k`) so the width holds.
- **WSI-50** **Legibility without hovering:** the two glyphs are ≥ 12 px,
  of clearly different silhouettes, and the meaning is readable without a
  tooltip — either a quiet column caption above the counters (`Issues`
  `AREQs`, 10–11 px) or the glyphs alone if a first-time reviewer names
  both correctly from the capture. The tooltip breaks the count down by
  status (WSIX-AREQ1) and states the nonconforming files not counted.
- **WSI-51** **Targets:** each counter is a link ≥ 24 px tall (today 24 px:
  keep), ≥ 40 px wide, 4 px apart; hover fill + heading text, focus-visible
  ring, accessible name `809 live issues` / `430 outstanding AREQs`.
- **WSI-52** **Click:** opens `/workspaces/:id/issues` or `/areqs`, closes
  the popup, does not switch the workspace; middle click opens a new tab
  (WSIX-AREQ3).
- **WSI-53** **Loading:** a skeleton of each counter's exact size with
  `aria-busy`, so the row does not shift; **unknown** (`409`, failed, no
  `issues/` and no spec file): nothing in their place — no `0`, `?`, dash or
  error; **zero known**: `0` (WSIX-AREQ2). The empty slot of an unknown
  row keeps the row's height.
- **WSI-54** **The popup's width** grows to hold the counters (24 rem
  today) and stays inside the viewport at 900 px; the workspace names
  truncate before the counters do.
- **WSI-55** **Story frame:** the switcher stories render the popup inside
  a frame of the theme's page background tall enough for the popup (today
  the light capture shows the popup hanging over Storybook's dark canvas
  below a 300 px white frame).

- **WSI-73** **In the breadcrumb.** The two counters of the crumb's
  workspace (the selected one; on this page, the page's own) also show in its
  breadcrumb item ([top-bar.md](top-bar.md) TOP-60..TOP-63;
  [WSIX-AREQ8](../../Workspace-Index.md#wsix-areq8-the-breadcrumbs-workspace-item-shows-the-selected-workspaces-counters-statusapproved)),
  the same component as WSI-48..WSI-53, asked for when the page shows the
  item. The operator, 2026-11-24 (verbatim): "I'd like to see a version where
  the issue counts and the areqs count are visibile right in the breadcrumps
  for the selected workspace. We can also move the title before the progress
  bar circle and the priority setter."; then: "You really need to reduce the
  proliferation of duplicated code and alternative implementations. Let's try
  to drop the black background on the issues and areqs counters in the top
  bar." The counters, in the bar and in the popup rows alike, are glyph and
  digits without a chip fill or border, with a hover fill and the focus ring
  (WSI-51's targets unchanged).

## 3. Layout and density

- **WSI-56** **Per size** (page stories, sidebars at their default widths):
  - **900:** both sidebars shown leave the centre ≥ 360 px (WUI-SH-5): one
    column of cards, the toolbar in its two rows (WSI-7), the right sidebar's
    contents readable without horizontal clipping (WSI-32). With both
    sidebars hidden, two columns; a click opens the contents sidebar.
  - **1280:** one column with both sidebars; three columns with both hidden;
    the toolbar never wraps beyond its two rows.
  - **1600:** one column with both sidebars (the centre ≈ 640 px); four
    columns with both hidden.
  - **1920:** two columns with both sidebars; five with both hidden.
- **WSI-57** **Vertical budget:** top bar 54 px, toolbar = the left header
  block (WSI-7), an issue card ≤ 96 px with a one-line title (≤ 114 px with
  two), an AREQ card ≤ 170 px with four text lines and one chip row.
- **WSI-58** **Right sidebar:** contents padded 16 px horizontally, 12 px
  top; its first line (the pill row) on the same y as the centre's first
  card row (a reviewer sees one baseline across the columns).
- **WSI-59** No horizontal scroll in any column at any size; long paths,
  areas and titles truncate with a tooltip, or wrap at path separators in
  the contents.

## 4. Typography

- **WSI-60** Roles:

  | Role                               | Size / weight             | Colour              |
  | ---------------------------------- | ------------------------- | ------------------- |
  | Tab label                          | 12–13 px / 500            | secondary / heading |
  | Count, sort label                  | 11–12 px mono / tabular   | ≥ 4.5:1             |
  | Status pill                        | 10–11 px / 600, uppercase | tone text ≥ 4.5:1   |
  | Card title (issue, AREQ)           | 13 px / 400–500, 18 px lh | heading             |
  | AREQ id, recorded date, spec:line  | 11 px mono                | secondary ≥ 4.5:1   |
  | Card text (AREQ), area             | 12 px / 11 px mono        | secondary ≥ 4.5:1   |
  | Milestone chip                     | 10–11 px mono             | ≥ 4.5:1             |
  | Contents title                     | 16 px / 600               | heading             |
  | Contents section heading (org `*`) | 14 px / 600               | heading             |
  | Contents prose                     | 13–14 px, 1.5–1.6 lh      | primary             |
  | Drawer key / value                 | 12 px mono / 12–13 px     | secondary / primary |
  | Switcher counter number            | 11–12 px mono tabular     | secondary ≥ 4.5:1   |
  | Empty states, notices              | 12–13 px                  | ≥ 4.5:1             |

  Nothing below 10 px. Mono only for identifiers, paths, dates and counts.

- **WSI-61** **Heading levels in the contents are flat:** the issue file's
  top-level sections render at one level (14 px), smaller than the
  contents title (16 px); the spec section's headings inside the disclosure
  are one step smaller again, never larger than the contents title (today
  the section's `###` card heading renders at 15–16 px bold with a boxed
  status tag, louder than the title above it).

## 5. Colour and contrast

- **WSI-62** Only semantic tokens (`--surface-*`, `--text-*`, `--border-*`,
  `--status-*`, brand); no raw palette utilities. Status pill fills at
  10–15 % of the tone with the tone's text at ≥ 4.5:1 on that fill in both
  themes (light `--status-warning` text on its tint is below 4.5:1 today:
  use the darkened text variant).
- **WSI-63** Text AA ≥ 4.5:1 for every informative use: the count, sort
  label, recorded date, area line, spec:line, milestone chips, drawer keys,
  empty states and notices (today all use `text-muted`, 2.6:1 in dark).
  Control boundaries ≥ 3:1: filter box, sort, tabs' selected cue, selected
  card, switcher counters' boundary or fill step.
- **WSI-64** Colour is never the only signal: pills carry the word, the
  selected card has a border plus a fill, counters have a glyph plus an
  accessible name.

## 6. Interaction states

- **WSI-65** **Targets:** tabs and sort ≥ 28 px tall; the filter clear,
  Retry, Reset filter, milestone chips that act, and switcher counters
  ≥ 24 × 24 px; cards are whole-card targets; ≥ 4 px between neighbouring
  targets.
- **WSI-66** **Focus:** the focus ring (3 px `--focus-ring-width`, 6 px in
  large-screen mode) in `--border-active` on the tabs, sort,
  filter, counters and the listbox (the active card gets the ring when the
  listbox has keyboard focus); mouse focus shows none.
- **WSI-67** **Keyboard paths:** WSI-29 in the list; Tab order: top bar →
  left sidebar → tabs → filter → sort → list → contents; in the switcher
  popup, Tab reaches each row then its two counters; Escape closes the
  popup and returns focus to the crumb.
- **WSI-68** **Motion:** the contents sidebar opening (WSI-41), sidebar toggles
  and maximize per WUI-SH-6, skeleton pulse; none with
  motion off (Design-System.md § Motion). The selection scroll is instant with
  motion off.
- **WSI-69** **Stability:** the listing never reorders while the pointer is
  over it; a refreshed listing (new `revision`) keeps the selection and the
  scroll position when the selected item still exists.

## 7. Themes

- **WSI-70** **Dark (NeonCyan):** one calm `--surface-section` for top bar,
  toolbar and sidebars; cards on `--surface-card` one step above the
  centre; no glow on the selected card beyond the border; pills tinted, not
  neon blocks.
- **WSI-71** **Light (Figma):** white centre with cards separated by a
  visible `--border-default` and the gap (no white-on-white); the selected
  card's brand border ≥ 3:1 on white; pill texts at the darkened tone
  variants; the drawer table's rules visible but quiet.
- **WSI-72** Every capture in § 9 passes in both themes, with
  `windowControls: macos` and `windowControls: windows` on (WSI-5).

## 8. Anti-patterns that fail the review

- Anything shown that the endpoints do not serve (an assignee, priority,
  labels, progress bars, evidence summaries, activity, comment counts).
- The global search repurposed as the page's filter, or a second search box
  in the top bar.
- A filter `?` menu offering keys the index does not serve.
- Raw org markup (`=…=`, `~…~`, `:PROPERTIES:`) or raw Markdown syntax on a
  card.
- A wall of red `OPEN` pills; `approved` and `planned` in the same tone.
- `0 of 0` while loading or on a failed workspace; `0` or `?` in a switcher
  row whose counts are unknown.
- A count that contradicts the switcher's for the same revision, or a
  truncated listing presented as complete.
- A click on a card with the right sidebar hidden that opens anything but
  the sidebar (an inline panel, a modal), or does nothing visible.
- The AREQ's text read twice (card text, then the open spec section
  repeating it).
- The centre toolbar wrapping to three rows, or its filter box at a
  different y from the left sidebar's.
- Invisible keyboard focus on the list; a deep-linked item off-screen.
- Switcher counters whose numbers do not align across rows, or whose
  meaning needs a hover.
- Controls under the macOS traffic lights.
- Sub-10 px text; `text-muted` informative text in dark.

## 9. Review groups and captures

Groups: `states-workspace-index` (owned here), `shell` (one index page beside
the task and home pages: the same top bar, sidebars, status bar), `popups`
(the switcher with counters), `cross-screen` (one index page), `themes` (one
index page). Sizes `900`/`1280`/`1600`/`1920` (height 1000), themes
`dark`/`light`, every capture with the Storybook global
`windowControls: macos`, and again with `windowControls: windows` (WSI-5).

| Story id                                               | Sizes      | Themes | Group                                 |
| ------------------------------------------------------ | ---------- | ------ | ------------------------------------- |
| `pages-workspace-index--issues`                        | all four   | both   | states-workspace-index, shell, themes |
| `pages-workspace-index--areqs-grid`                    | all four   | both   | states-workspace-index, cross-screen  |
| `pages-workspace-index--issues-nothing-selected`       | 1280, 1600 | both   | states-workspace-index                |
| `pages-workspace-index--areqs`                         | 1280, 1600 | both   | states-workspace-index                |
| `pages-workspace-index--areq-planned`                  | 1280, 1600 | both   | states-workspace-index                |
| `pages-workspace-index--issues-grid`                   | 1280, 1600 | both   | states-workspace-index                |
| `pages-workspace-index--grid-click-opens-sidebar`      | 1280, 1600 | both   | states-workspace-index (play)         |
| `pages-workspace-index--areqs-enter-opens-sidebar`     | 1280, 1600 | both   | states-workspace-index (play)         |
| `pages-workspace-index--loading`                       | 1280, 1600 | both   | states-workspace-index                |
| `pages-workspace-index--not-hosted`                    | 1280, 1600 | both   | states-workspace-index                |
| `components-workspaceswitcher--with-index-counters`    | 1280       | both   | states-workspace-index, popups        |
| `components-workspaceswitcher--index-counters-loading` | 1280       | both   | states-workspace-index                |
| `pages-taskdetails--workspace-switcher-open`           | 1280       | both   | states-workspace-index (in-page)      |
| `shell-top-bar--workspace-switcher-open`               | 1280       | both   | states-workspace-index (in the bar)   |

`pages-taskdetails--workspace-switcher-open` and
`shell-top-bar--workspace-switcher-open` are the in-page popups; their fake
switcher services load the generated counts, so the counters show there.

### Missing stories (needed for this brief)

- (Done 2026-11-26, over the stand-in index API with per-story overrides:
  `pages-workspace-index--workspace-switcher-open`,
  `--filter-key-menu-open`, `--no-match`, `--nonconforming` (the filter
  replaced by `!nonconforming`), `--empty-workspace`, `--truncated`,
  `--detail-error`, `--keyboard-focus` (play: `/`, Escape, `j`, `j`, ↓)
  and `--narrow-phone` (the phone viewport).)
- `pages-workspace-index--legacy-and-uncarded` — the WSI-46 lines: the
  generated index has no legacy or uncarded file to show, so it waits on a
  fixture that carries one.

### Target and stop criteria

- **Target rating ≥ 8/10** for `states-workspace-index`; the index page must
  not lower the `shell`, `popups`, `themes` and `cross-screen` ratings.
- **Hard gates** (must pass in both themes): WSI-1, WSI-4, WSI-5, WSI-7,
  WSI-13, WSI-16, WSI-26, WSI-28, WSI-29, WSI-40, WSI-45, WSI-49, WSI-53,
  WSI-63.
- **Exit** at ≥ 8 with only minor or subjective notes, every judgeable WSI
  requirement passing in both themes at the sizes above, every state of
  § 2.9 intentional, and no element the endpoints do not serve.
- **Escalate** after 4 rounds, or when a fix would change an operator
  decision (the global search, the shell with the left sidebar, the
  contents in the right sidebar, a click opening it), the served fields, or the
  status rules of WSIX-AREQ5/WSIX-AREQ6.
- Fix at the shared level where the defect is shared (`HistorySearch`,
  the status pill, `org-to-markdown`, the empty-state and notice styles,
  `WorkspaceIndexCounters`) and re-capture the whole group.
