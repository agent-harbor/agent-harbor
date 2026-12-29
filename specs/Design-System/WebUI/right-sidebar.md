<!-- cspell:words requirement requirements Shiki gutters cardless ux-home codereviewpanel contextfilespanel diffviewer filediff memorybrowser modifiedfiles semanticsearchpanel snapshotbrowser specsuggestionspanel taskdetails taskdiffsummary braket precisel autohide -->

# Right sidebar (the changes sidebar) — design brief

**Prefix:** `RSB` · **Surface:** (c) of the campaign plan · **Priority:** first
(the operator, 2026-11-19: popups and the contents of the right sidebar are
the weakest areas) · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria),
[Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md).

**Implements:**
[Task-Details-Review-Sidebar.md → The Changes Sidebar](../../Task-Details-Review-Sidebar.md#the-changes-sidebar)
(RS-REQ3..RS-REQ6, RS-REQ9..RS-REQ20),
[WebUI-PRD.md → Review Sidebar](../../WebUI-PRD.md#review-sidebar), the Right
Column of [WebUI-PRD.md → Task Details Page](../../WebUI-PRD.md#task-details-page)
(the diff viewer),
[WHOME-REQ3](../../WebUI-PRD.md#whome-req3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it),
[WHOME-REQ6](../../WebUI-PRD.md#whome-req6-the-changes-sidebar-is-managed-by-the-system),
[WHOME-REQ9](../../WebUI-PRD.md#whome-req9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help),
[TDP-REQ10](../../WebUI-Task-Details-Page.md#tdp-req10-opening-a-sidebar-resizes-the-terminal-and-hides-none-of-it),
[TDP-REQ16](../../WebUI-Task-Details-Page.md#tdp-req16-switching-the-center-view-leaves-the-sidebars-alone),
[TDP-REQ23](../../WebUI-Task-Details-Page.md#tdp-req23-the-central-column-is-a-cardless-activity-feed-on-one-background)
(one background, quiet scrollbars), and the filter language of
[Encrypted-Chat-History-Database.md → shortcuts](../../Encrypted-Chat-History-Database.md#filter-language-shortcuts).

**Code today:** `webui/app/src/components/changes-sidebar/`
(`ChangesSidebar.tsx`, `AreqCard.tsx`, `ChangedFilesPanel.tsx`,
`SelectionComment.tsx`), the shared diff stack in
`webui/shared/src/components/task-details/` (`FileDiff.tsx`,
`DiffViewer.tsx`, `ModifiedFiles.tsx`, `TaskDiffSummary.tsx`,
`HistorySearch.tsx`, `TaskDetailsShell.tsx`), and the page's Code view in
`webui/app/src/pages/task-details/TaskDetailsPageView.tsx`
(`reviewSidebar`).

## 1. Purpose and top workflows

The changes sidebar is where the operator reviews and steers what agents
changed, in a fixed order of importance: requirements, specs, implementation
details, tests, code. It is the same component on the home page, the Manager
conversation page (Manager scope: grouped by active branch) and the
task-details page (branch scope: grouped per milestone or per commit). A
professional developer should feel at home: it reads like the review pane of
GitHub, Linear or Cursor, with a slight power-user bias (filter language,
keyboard, dense but legible).

Top workflows, each of which must be fast and obvious from a screenshot:

1. **Approve, edit or reject a proposed AREQ** from "Needs your approval"
   (one click; inline edit in place; RS-REQ9, RS-REQ11).
2. **Comment on a range** of a requirement or a diff and send it to the Manager as
   `Regarding "<quote>": <comment>` (RS-REQ18).
3. **Scan the spec changes** with the wide-blast-radius files at the top
   (RS-REQ3, RS-REQ9).
4. **Check the tests** of the scope, failing first, added ones marked
   (RS-REQ5).
5. **Read the code diff**: jump between files, read syntax-highlighted
   unified diffs with word diff and line numbers, load the full file,
   widen to read diffs side by side (RS-REQ20).
6. **Narrow** any tab with the filter box (sigils, `?` menu, advanced panel
   with per-milestone / per-commit grouping; RS-REQ19).

## 2. Elements and states

### 2.1 Frame, tab bar and filter

- **RSB-1** The sidebar has exactly two fixed rows above its scroll area: the
  tab bar, then the filter box. Nothing else sits above the tabs (no
  "Files"/"Changes" level, no grouping dropdown, no title row, and no notice:
  "Changes unavailable" sits under the filter box; RS-REQ9, RS-REQ19). The
  tab bar is exactly `--spacing-sidebar-header` tall (42 px, app.css), the
  one token the left sidebar's header band uses too, so the two filter boxes
  sit at the same y on every page and at every width (LSB-52, LSB-53).
  Decided (operator, 2026-11-24, verbatim, typo kept): "Previously, I've
  requested the tab bar of the right sidebar to have a height that precisel
  matches the height of the indicator and the + New button area, so the
  positions of the filter boxes in both sidebars can be vertically aligned.
  This has been broken."
- **RSB-1a** On narrow windows the right sidebar follows the shell
  (WUI-SH-12): below 808 px it shows beside the centre only while the left
  sidebar is hidden (opening one hides the other), and below 584 px its toggle
  opens it as a full-screen overlay named "Changes" (the page's side panel
  elsewhere) with a close button, Escape closing it and the focus kept inside
  it (the operator, 2026-11-24: "When the screen becomes narrow enough, the
  sidebars should autohide as they do now, but then the their buttons should
  start switching to their full screen version (so they hide the content below
  them when toggled)").
- **RSB-2** The five tabs read, in order, **Requirements**, **Specs**,
  **Implementation Details**, **Tests**, **Code** (RS-REQ9). Labels are
  exactly these words in both themes and at every width where they fit.
- **RSB-3** The tab bar is one row at every width, never wrapped and never
  scrolled sideways, in three forms by the room it has: from a 560 px bar
  the tabs with their full labels; narrower, the same tabs with short labels
  (`Reqs`, `Specs`, `Impl.`, `Tests`, `Code`) with the full name as the
  tooltip and accessible name; and where even the short labels do not fit
  (a sidebar near its 220 px minimum, e.g. both sidebars open at 900), a
  compact select: the current category's full name, its count badge and a
  chevron, a 28 px control with the interactive boundary, which opens a
  listbox of every category with its count (the shared `.popup-surface` and
  `.popup-item` rows, placed by the anchored-popup helper, POP-11) with a ✓
  and `aria-selected` on the current one. Decided (operator, 2026-11-24,
  verbatim): "I like how the current tab bar switches to shorter names as I
  make the sidebar smaller, but I don't like how it becomes horizontally
  scrollable in the end. It can switch to a combo-box perhaps." Keyboard and
  screen readers: the tabs are a `tablist` (`aria-selected`, roving
  `tabindex`; ←/→ wrap, Home, End select and focus a tab) over a `tabpanel`
  (the scroll area, labelled by its tab); the compact form is a button with
  `aria-haspopup="listbox"` and `aria-expanded` (↓/↑ or a click open it),
  its listbox takes ↑/↓, Home, End, Enter/Space (choose), Escape (close,
  focus back on the button) and Tab (close).
- **RSB-4** The selected tab is identified by at least two cues: a 2 px
  underline in `--brand-primary` spanning the label, and heading-coloured
  medium-weight text; unselected tabs are `--text-secondary` regular. The
  underline sits on the tab bar's bottom border, not floating above it.
- **RSB-5** A tab's count badge appears only when the count is > 0, after
  the label, as a pill with text ≥ 11 px at ≥ 4.5:1 against the pill (today
  10 px `--text-muted` on `--surface-hover`, ≈ 2.4:1 dark, fails). The
  Requirements count that includes items needing approval is visibly
  distinct (brand-tinted pill) from a plain count.
- **RSB-6** The filter box sits directly below the tab bar and is the same
  component, height, radius, background (`--surface-input`) and type as the
  left sidebar's filter box (WHOME-REQ9). Its placeholder names the tab and
  ends "Type ? for help" ("Filter requirements… Type ? for help",
  "Filter specs…", "Filter implementation details…", "Filter tests…",
  "Filter code…"); the placeholder is not truncated at any captured size
  (shorten the noun before truncating "Type ? for help").
- **RSB-7** The filter box's boundary is recognizable as an input: the
  1 px control edge (`--border-interactive`, ≥ 3:1 against the sidebar
  background), the left sidebar's `.input` frame. It ends the header: no
  rule runs under it.
- **RSB-8** The filter box's right end holds the advanced-panel toggle
  (sliders glyph), ≥ 24 × 24 px hit area, with hover, pressed
  (`aria-expanded`) and focus-visible states distinct from rest.
- **RSB-9** Recognized terms render as tokens inside the box (brand-tinted
  chips, monospace) and unrecognized text stays plain; an invalid term is
  underlined in `--status-error` with its message in the completion popup's
  header (the HistorySearch behaviour).
- **RSB-10** **`?` menu (popup open):** typing `?` opens the key menu
  anchored to the box's bottom edge, full box width, `.popup-surface`
  (elevated surface, `--border-popup`, popup shadow, 8 px radius). Each row
  is the key in monospace and a one-line description; the active row has a
  visible highlight (not colour-only: also a left marker or bold key). Max
  height 240 px with a quiet scrollbar; arrow keys move, Enter/Tab accept,
  Escape closes and keeps the typed text. The menu inserts `key:` without
  the `?` (filter-language shortcuts). Sigil menus (`#` branches, `@`
  agents, `!` statuses) use the same popup.
- **RSB-11** **Advanced panel (open):** expands in flow below the box (it
  pushes content, never overlaps cards), on an inset surface with a visible
  boundary; holds **Group by** (Milestone / Commit in branch scope; a
  read-only "Branch" in Manager scope), **Status (!)** and **Branch (#)**
  selects, a one-line help text and **Clear** (disabled when the box is
  empty). Labels align in one column; selects are ≥ 28 px tall and use the
  same input styling as the filter box (not browser-default chrome on a
  dark page).

### 2.2 Requirements tab (RS-REQ9, RS-REQ11, RS-REQ13, RS-REQ18)

- **RSB-12** Three blocks in order: **Needs your approval**, **In this
  scope**, **Undelivered** (collapsed by default). Each block heading is
  11–12 px semibold uppercase with tracking, `--text-secondary`, followed by
  its count; headings of all tabs share this one style.
- **RSB-13** An empty block shows one muted sentence (≥ 12 px, ≥ 4.5:1) that
  says what is absent ("No requirement is waiting for your approval."), not a
  blank gap and not a large illustration.
- **RSB-14** **requirement card, proposed:** title (13 px medium, heading colour,
  up to 2 lines), a 3-line excerpt (12 px / 1.6, secondary), id · repo ·
  spec path (11 px mono, truncated with the full path as tooltip), the
  origin line (11 px italic, 1 line), a stage chip `proposed`, and the
  footer: **Approve** (primary, filled or brand-outlined), **Reject**
  (secondary), **Comment** (tertiary), and `more ▾` right-aligned when the
  text is clamped. A pending card is spotted in a column of cards by its
  `proposed` stage chip at the top of the card, never by a left-edge accent
  bar (the operator, 2026-11-24: "I don't quite like the braket-like left
  border highlight on the Requirements cards in the right sidebar … Can we avoid
  it?"); its frame is every card's structural hairline, not a brand-tinted
  border (Design-System.md, "Borders", rule 7).
- **RSB-15** **Proposed, expanded:** the whole text, soft-wrapped paragraphs
  (no hard line breaks from the spec file), line measure 45–75 ch at every
  width (the `prose-card-grid` with `--card-min: 40ch` and a ≤ 80 ch
  maximum); `less ▴` collapses. A group with **one card** in a sidebar wide
  enough for two measures: the card spans the full width and its prose flows
  into **two balanced columns** (operator, 2026-11-25, asked how a lone wide
  card should keep its measure: "Two text columns"), each 45–75 ch, a
  paragraph kept in one column where it can be, the page gutter between
  them; the clamped excerpt shows three lines in each column. Narrower than
  two measures, or with two or more cards, nothing changes (`.prose-columns`
  in app.css).
- **RSB-16** **Editing (title or text):** hovering an editable field shows a
  dashed outline and a text cursor; editing replaces it with an input or an
  auto-growing textarea of the same font size and position (no jump > 2 px
  in the text's left edge), a 1 px brand border, and the hint line "Enter
  saves · Shift+Enter new line · Esc cancels" at ≥ 11 px. Approve and Reject
  stay visible and enabled while editing. Approve clicked while the field
  holds an unsaved edit approves the card as edited: the edit is saved
  first, and the approval carries the saved card as its expected value; if
  the save fails or conflicts, nothing is approved and the failure shows on
  the card (RSB-17). Reject clicked while editing discards the edit.
  ☐ Planned:
  [WBG-M17](../../../milestones/2026-11-30-WebUI-Brief-Gaps.milestones.org).
  (Spec says saved on blur or Ctrl/⌘+Enter; the code saves on Enter — see
  section 9's audit note.)
- **RSB-17** **Busy / failed action:** while Approve, Reject or a save runs,
  the buttons are disabled at 50 % opacity and the clicked one says what it
  does ("Approving…"); a failure prints one line in `--status-error` inside
  the card, under the metadata, never a toast that hides the card.
- **RSB-18** **Approved / undelivered:** chip `approved` (success tone) or
  the undelivered stage; the metadata row shows age in stage, initiative,
  milestone ids (mono) and session links; `stuck` is a second chip in
  error tone. Approved cards have the neutral border, so proposed cards
  stand out (RS-REQ11 keeps Undo / Revert and Request Changes for them;
  when implemented they are secondary buttons in the same footer).
- **RSB-19** **Agent-added requirement awaiting post-hoc review** (FM-REQ50) shows
  its own badge ("agent-added") beside the stage chip and an Approve that
  confirms it.
- **RSB-20** **In this scope rows:** one compact row per requirement change: a
  change chip (`added` / `modified` / `removed`, each with a distinct tone
  and the word, never colour alone), the requirement id in mono, the title
  truncated, then path and group label on a second 11 px line. Row height
  ≤ 44 px.
- **RSB-21** **Undelivered:** the disclosure (`▸`/`▾` plus label and count)
  is a button with a ≥ 24 px tall hit area; when open, the **By stage / By
  initiative** select sits on the heading's row, and groups have 11 px
  medium sub-headings with counts.
- **RSB-22** **Range comment on a requirement (popup open):** selecting text in a
  card's title or text shows a small **Comment** button within 8 px of the
  selection end; clicking it opens a popover (`.popup-surface`) with the
  quote (a left-ruled blockquote, ≤ 3 lines), a textarea (≥ 2 rows,
  focused), the destination ("in the conversation it came from" / "in a new
  conversation"), **Cancel** and **Send** (primary, disabled while empty).
  The popover never overflows the viewport; it flips above the selection
  near the bottom edge. After sending: "Sent to the Manager." in success
  tone for ~1.2 s, then it closes.
- **RSB-23** **Comment button composer** (the footer's Comment): the same
  visual as RSB-22, docked inside the card under the footer, with
  "Regarding "<quote>"" or "Regarding the whole requirement" as its first line.
  The two composers are one visual design (same paddings, button styles,
  type).

### 2.3 Specs, Implementation Details, Tests (RS-REQ3, RS-REQ5, RS-REQ6)

- **RSB-24** **Specs:** a "Spec changes" block of one card per spec file:
  path (11–12 px mono, heading colour), a **wide blast radius** chip
  (warning tone, word included) on the files of RS-REQ3, the group label,
  the summary (12 px, secondary, measure ≤ 75 ch), then the file's requirement ids
  as small chips with their change kind. Wide-blast-radius files sort
  first. Below: the "Changed files" diffs of the scope groups (2.4), with a
  "Wide blast radius" notice band at the top of each affected group.
  ☐ Amended 2026-11-24
  ([Specialized-Spec-Renderers.md](../../Specialized-Spec-Renderers.md)
  SSR-REQ2, SSR-REQ4): a card is one **document** (a feature catalog's
  files are one card), carries its kind as a brand chip when a specialized
  renderer exists, and opens the document — its renderer, its Diff, its
  Source — in place of the card list, with "← Specs" back.
- **RSB-25** **Implementation Details:** one card per milestone: id (mono,
  muted), title, status; the milestone's text as written (pre-wrapped,
  12 px / 1.6, measure 45–75 ch); a "Key source files" sub-heading
  (≥ 10 px semibold uppercase) and the files as links (mono 11 px,
  brand-coloured, underline on hover, ≥ 4.5:1).
- **RSB-26** **Tests:** a "Verification" heading with the total, a summary
  line "N failing · N pending · N passing · N added by these changes", and
  one card per milestone listing its entries failing first. Each entry: a
  status dot **and** the status word (never the dot alone), the name, an
  `added` chip where the changes add it, the description (11 px) and the
  file link. Failing entries have the error tone on the dot and the word;
  the card of a milestone with a failing entry is spotted at a glance by a
  failure chip (count and icon) in its header, never a left-edge rule
  (Design-System.md, "Borders", rule 7).
- **RSB-27** Cards of these tabs reflow by the sidebar's own width: one
  column below 440 px, then columns of ≥ 40 ch (prose) or the
  `@xl/@4xl/@7xl` grid (tests), with equal gutters (8 px) and no orphan
  gap at the right edge.

### 2.4 Code tab, files panel and diff viewer (RS-REQ20)

- **RSB-28** The Code tab is the task-details page's diff viewer, the same
  component on every page (no second diff viewer). Its header shows the
  task title (14 px medium, truncated), the session state marker (`●
running`, `● waiting for review`, `● landing`, each with the word and a
  tone) and, below, the **summary button** "N files changed +A −D ▾" as a
  full-width bordered control whose chevron rotates when open.
- **RSB-29** **File list (popup open):** clicking the summary opens a popup
  under it (`.popup-surface`, full panel width, max 320 px tall, quiet
  scrollbar) headed "Changed files" with the **Pin** toggle; each row: a
  status marker, the path (mono 12 px, middle-truncated or end-truncated
  with tooltip) and `+A −D` right-aligned. The status marker pairs colour
  with shape or letter (`A`/`M`/`D` or +/~/−), not a 6 px dot alone. Rows
  ≥ 28 px tall, hover highlight, keyboard reachable; Escape closes.
- **RSB-30** **Pinned list:** narrow (< 896 px container), the list sits
  above the diffs with its search and status filter, max 288 px tall; wide
  (≥ 896 px), a 288 px column beside the diffs separated by a subtle 1 px
  rule. The Pin toggle is ≥ 24 × 24 px with filled/outline glyph states
  and `aria-pressed`.
- **RSB-31** **File header** (sticky at the top of its diff while
  scrolling): a status badge (Added / Modified / Deleted / Renamed /
  Binary, word plus tone), the path in mono 13–14 px semibold breaking at
  `/`, `+A −D lines` (or `binary`), and right-aligned text buttons **Load
  Full File**, **Previous**, **Next**. Buttons have ≥ 24 px hit height and
  a visible hover; disabled Previous/Next (first/last file) are visibly
  disabled but still legible (≥ 3:1).
- **RSB-32** **Diff body:** unified diff, monospace 12–13 px, line height
  1.5–1.6, Shiki syntax highlighting in the theme's own syntax colours
  ([Themes.md THM-4](../Themes.md), `--syntax-token-*`, each >= 4.5:1 on
  the diff rows); word diff marks changed spans inside
  changed lines with a stronger tint of the line's tint.
- **RSB-33** **Gutters:** line numbers are legible (≥ 4.5:1; today
  `text-white/25` is 2.25:1 in dark and invisible in light, fails), right
  aligned, tabular, not selectable. At container widths ≥ 480 px the gutter
  shows the old and the new line number (GitHub style); narrower, one
  column (new number; old for deletions) is acceptable. A `+`/`−` marker
  column (or equivalent glyph) makes added and removed lines identifiable
  without colour (WCAG 1.4.1); the line tint alone is not enough.
- **RSB-34** **Line tints are theme tokens:** addition and deletion line
  backgrounds, their intra-line highlights and the rails come from tokens
  defined per theme. Today they are hard-coded dark hex (`#193223`,
  `#3c1923`), which paints dark bands on the light theme. In light the
  tints are light (GitHub-like pale green/red); syntax colours stay
  readable (≥ 4.5:1) on both tints in both themes.
- **RSB-35** **Hunk separators and expanders:** the `@@` hunk header is a
  11–12 px muted row (≥ 4.5:1) on a faint band; "+ N more lines" expanders
  are dashed-rule rows with a ≥ 24 px hit height and a hover tint.
- **RSB-36** **Long lines** scroll horizontally per hunk (the hunk, not the
  sidebar, scrolls), with the gutter staying visible (sticky left) while
  scrolling; no page-level horizontal scroll.
- **RSB-37** **Narrow** (≤ 420 px, e.g. the 900 size or
  `changes-sidebar--manager-code-narrow`): the file header wraps its
  buttons under the path rather than squeezing the path below ~12 rem;
  long paths break at `/` (`components-taskdetails-filediff--long-path-narrow-panel`).
- **RSB-38** **Wide / maximized** (≥ 1152 px container, unpinned): diffs go
  two abreast with equal column widths and a 1 px divider; pinned, two
  abreast from ≥ 1280 px container. Each column keeps a readable code
  measure (≥ 80 monospace columns visible before horizontal scroll at the
  1920 size).
- **RSB-39** **Diff-only** (`pages-taskdetails--code-wide-diff-only`): the
  unpinned full-width Code view shows only the summary button and the
  diffs; no empty left column remains where the pinned list was.
- **RSB-40** **Per-file states:** loading (a skeleton of 5 code lines at
  the diff's line height, pulsing only without reduced motion), error (the
  message in error tone with a **Retry** button), "no diff in the record"
  (a one-line row with the path and that phrase), binary ("binary" in the
  stat and no body), and **Load Full File** preview (an inset block under
  the diff, max 256 px tall, scrollable, mono 12 px).
- **RSB-41** **Range comment on a diff (popup open):** selecting lines
  offers Comment exactly as RSB-22; the popover names the file and line
  range ("src/x.ts:12–18"), and the selected lines show a selection tint
  that remains visible while the popover is open.
- **RSB-42** **Context files** (`ContextFilesPanel`, under the Code view):
  a collapsible block headed "Context files" with its count, grouped by
  reason (AGENTS.md, referenced guide, requested), each file a mono 11–12 px
  row; it uses tokens (today it hard-codes `gray-*`), and it does not look
  like a second, different panel family.
- **RSB-43** **Scope groups** (Manager scope, or Specs/Implementation/Tests
  "Changed files"): each branch group is a bordered panel with the branch
  as title, repo · session as an 11 px mono subtitle, the stage marker
  (word + tone), then its files panel. Groups are separated by 12 px.

### 2.5 Shell behaviour: width, resize, maximize

- **RSB-44** **Default width** until the operator resizes it: an even split
  with the central column within 1 px (RS-REQ19). The widths per size, the
  900 px behaviour and the minimum (220 px) are the page's, in
  [task-details.md § 3.1](task-details.md#31-proportions-per-size-defaults-the-users-resized-widths-win).
- **RSB-45** **Resize handle:** a 4 px line drawn in `--border-subtle`
  (near-invisible at rest) that turns brand on hover and focus; its hit
  area is ≥ 8 px wide (invisible padding), cursor `col-resize`; it is a
  focusable separator (arrows ±24 px, Enter toggles full width), so it
  shows a focus-visible state.
- **RSB-46** **Maximized** (double click on the right toggle, or
  Shift+Enter): the sidebar takes the page width beside the left toggle bar
  in ≤ 150 ms, ease-out; content reflows (RSB-27, RSB-38); the URL does not
  change; the toggle shows its maximized state (`data-maximized`) in a way
  visible in a screenshot (filled glyph or brand tint). With
  motion off (Design-System.md § Motion) the width changes without animation.
- **RSB-47** **Hidden / collapsed** (`pages-taskdetails--right-collapsed`):
  no remnant strip, no orphan border; the centre takes the room.
- **RSB-48** Switching the centre view (GUI/TUI/LLM) leaves the sidebar's
  tab, scroll, width, pinned state and open file unchanged (TDP-REQ16); a
  capture before and after a switch is pixel-identical within the sidebar.
- **RSB-49** **Opened read-only file** (a file link clicked in the feed):
  shows above the tabs with its path, a close button (≥ 24 px) and the
  content; it does not push the tab bar out of alignment with the left
  filter box when closed.

### 2.6 Whole-sidebar states

- **RSB-50** **Loading:** a skeleton in the shape of the active tab's
  content (three card outlines for Requirements; a header bar and code lines
  for Code), not the bare text "Loading changes…"; the tab bar and filter
  are drawn at once, so nothing below them shifts when data arrives. The
  Code tab does not wait for the changes service (it renders the page's own
  diff).
- **RSB-51** **Error:** a one-line banner under the tab bar (role `alert`,
  error tint, ≥ 12 px, ≥ 4.5:1) "Changes unavailable: <reason>" with a
  **Retry** button; data loaded earlier stays shown beneath it (never
  blanked; the TDP-REQ12 rule applied here).
- **RSB-52** **Empty scope:** each tab's empty message names the scope and
  the category ("No spec changes on `ux-home`", "No changes in this
  category."), muted but ≥ 4.5:1, left-aligned with the cards' left edge.
- **RSB-53** **No changes sidebar supplied** (`pages-home--no-changes-sidebar`):
  the right column's placeholder says why in one sentence, centred
  vertically in the upper third, with no broken frame.
- **RSB-54** **System-managed tab** (RS-REQ13): the sidebar opens on
  Requirements when approvals wait, else on the first tab with changes; it
  never moves away from a tab the operator picked or while the operator is
  typing in it (verified by play function; no visual flicker of the tab
  underline on the 5 s poll).
- **RSB-55** Polling (5 s) causes no visible change when the data is the
  same: no card re-mount, no lost inline edit, no scroll jump.

## 3. Layout and density

- **RSB-56** Horizontal rhythm: content inset 8 px from the sidebar edges
  (the tab bar, the filter and the scroll area alike: the `inset-panel`
  token), card padding 10 px (`inset-card`), gutter between cards 8 px
  (`gutter-grid`). The "In this scope" rows use the approval cards' grid
  (`prose-card-grid`) and gutter, so their columns line up, and are tonal
  rows (`bg-surface-elevated`) without a frame. Card left edges, block
  headings and empty messages share one left edge.
- **RSB-57** Vertical economy budgets (at 12 px body):
  - tab bar: 40–44 px, filter row 50 px including its padding, so the two
    fixed rows take ≤ 96 px;
  - a collapsed proposed requirement card (2-line title, 3-line excerpt, meta,
    origin, footer): ≤ 168 px; an approved card ≤ 132 px;
  - an "In this scope" row ≤ 44 px; a test entry with description ≤ 44 px,
    without ≤ 24 px; a changed-file popup row 28–32 px;
  - a diff line = one line height (18–20 px); file header ≤ 48 px when the
    path fits on one line.
- **RSB-58** **Alignment with the left sidebar** (`sidebars` group): the top
  edge of the right filter box equals the left filter box's top edge
  (±0 px at 1280 and 1920, ±1 px elsewhere); their heights are equal;
  neither header has a rule under its filter box (LSB-52).
- **RSB-59** Per size (the page stories, left sidebar at default):
  - **900:** right sidebar ≈ 220–260 px: tabs one row (RSB-3), cards one
    column, file headers wrapped (RSB-37), nothing clipped.
  - **1280:** ≈ 490 px: five full labels on one row, cards one column, one
    diff column.
  - **1600:** ≈ 650 px: prose cards may go two columns where ≥ 2 × 40 ch
    fit; one diff column.
  - **1920:** ≈ 810 px: two prose columns; one diff column with ≥ 80 code
    columns visible.
  - **Maximized** at any size: 3–4 card columns, diffs two abreast.
- **RSB-60** No horizontal page scroll at any size; only diff hunks scroll
  horizontally.

## 4. Typography

- **RSB-61** Roles and sizes (Manrope for UI, JetBrains Mono for code,
  paths, ids):

  | Role                                 | Size / weight          | Colour            |
  | ------------------------------------ | ---------------------- | ----------------- |
  | Tab label                            | 12 px, 500 selected    | heading/secondary |
  | Block heading (uppercase, tracking)  | 11–12 px / 600         | secondary         |
  | Card title                           | 13 px / 500, lh 1.35   | heading           |
  | Card body, summaries, milestone text | 12 px / 400, lh 1.6    | secondary         |
  | Metadata, ids, paths                 | 11 px mono             | muted (≥ 4.5:1)   |
  | Chips, badges                        | 10–11 px, uppercase ok | per tone ≥ 4.5:1  |
  | Diff code                            | 12–13 px mono, lh 1.5  | syntax            |
  | Line numbers, hunk headers           | 11–12 px mono          | ≥ 4.5:1           |
  | Buttons in cards                     | 12 px / 500            | per role          |

- **RSB-62** Nothing in the sidebar is smaller than 10 px; 10 px only for
  uppercase chips with ≥ 0.04 em tracking. Today's 9 px chips (`wide blast
radius`, `added`) fail.
- **RSB-63** Prose measure 45–75 ch (target ~66) in cards at every width;
  a single full-width card at 810 px must not run 110 ch lines (the
  `--card-split`/`--card-min` grid, or a max-width).
- **RSB-64** Same role, same style across tabs: every block heading, every
  card title, every mono path uses one style (no 11 px path in one tab and
  13 px in another for the same role).

## 5. Colour and contrast

- **RSB-65** Only semantic tokens. The hard-coded colours in this surface
  are migrated: `cyan-500/40`, `cyan-300`, `green-300`, `red-400`,
  `amber-400`, `orange-400/80`, `bg-red-500/10`, `border-white/[0.04]`,
  `text-white/[0.25]`, `#193223`, `#3c1923`, `#0d1117` and `gray-800`
  (`TaskDiffSummary`), the `gray-*` of `ContextFilesPanel`. Each becomes a
  token pair defined for dark and light (e.g. `--diff-add-bg`,
  `--diff-del-bg`, `--diff-add-word`, `--diff-del-word`, `--diff-gutter`,
  `--chip-<tone>-bg/fg`).
- **RSB-66** Text contrast AA: ≥ 4.5:1 for all text < 18.66 px bold / 24 px,
  measured on the actual surface (cards on `--surface-page` inside a
  `--surface-section` sidebar). The dark `--text-muted` #475c85 on #111a2e
  is 2.59:1 and fails wherever it carries information (counts, metadata,
  placeholders, empty states); the light `--text-muted` #7c7c7c on white is
  4.17:1 and also fails for small text.
- **RSB-67** UI boundaries ≥ 3:1 where they identify a control: the filter
  box, selects, the summary button, the Approve button outline, the
  selected tab underline, focus rings. Decorative separators (between
  sections, around passive cards) may stay subtle (TDP-REQ23) but must
  still be perceptible in both themes (today the card surface `#05070d` on
  `#111a2e` is 1.16:1 and card borders 1.08:1 in dark: cards read as
  floating text).
- **RSB-68** Status tones carry a word or glyph too: stage chips, change
  kinds, test statuses, file statuses, branch stages, `stuck`, `wide blast
radius`. In light, the tone text uses the 600-weight hues (≥ 4.5:1 on
  their tint); the dark-theme 300/400 hues (`cyan-300`, `amber-400`,
  `green-300`) are 1.4–1.7:1 on white and fail.
- **RSB-69** Brand (cyan dark / blue light) means "actionable or selected":
  the primary button, links, the selected tab, the proposed-card accent,
  the focus ring. It is not used for passive decoration. The light brand
  `#2881ff` is 3.7:1 on white: links and brand text at 11–12 px need the
  hover shade `#0044ff` or a darker brand token.

## 6. Interaction states

- **RSB-70** Target sizes: tabs ≥ 32 px tall; Approve / Reject / Send /
  Cancel ≥ 28 px tall (≥ 24 px absolute minimum) with ≥ 8 px between
  adjacent targets; text links in card footers (`Comment`, `more ▾`, file
  links) ≥ 24 px hit height via padding; icon buttons (pin, advanced
  toggle, close) ≥ 24 × 24 px. Today the card buttons are ~22 px
  (`py-0.5 text-xs`) and fail.
- **RSB-71** Every interactive element has distinct rest, hover, active,
  focus-visible and disabled states; focus-visible is the focus ring
  (3 px `--focus-ring-width`, 6 px in large-screen mode) in
  `--border-active`, visible on cards, rows, tabs,
  chips and inside popups. Mouse focus shows no ring.
- **RSB-72** Keyboard paths: Tab reaches the tab list (arrow keys move
  between tabs, roving tabindex), the filter box, the advanced toggle, then
  the content; inside the `?` menu arrows/Enter/Escape (RSB-10); inline
  edit Enter/Escape (RSB-16); composer Ctrl/⌘+Enter sends, Escape closes;
  the resize handle arrows/Enter (RSB-45).
- **RSB-73** Reject's hover is the error tone (today `hover:text-red-400`);
  Approve's hover deepens its fill; neither depends on hover to be
  identified at rest.
- **RSB-74** Motion: tab underline and chevron rotations ≤ 150 ms; the
  maximize width animation ≤ 150 ms; skeleton pulses and the ring
  animations stop with motion off (Design-System.md § Motion). No motion on
  poll refresh.
- **RSB-75** Popups (file list, `?` menu, advanced panel, range-comment
  popover) close on Escape and outside click and return focus to their
  trigger; they share the one popup style of the `popups` group (radius
  8 px, `--border-popup`, popup shadow, 8–12 px padding, 12 px text).

## 7. Themes

- **RSB-76** Dark (NeonCyan): one calm background (`--surface-section`)
  for the sidebar, tabs and filter rows; cards a perceptible step away
  (fill or border) from it; no neon glow on cards or tabs.
- **RSB-77** Light (Figma): white sidebar, cards on `--surface-card` or
  with `--border-default`; diff tints pale; no dark bands, no
  white-on-white chips (any `white/[x]` utility is a fail in light);
  chip and link colours at ≥ 4.5:1 on white.
- **RSB-78** Every story in section 9 is captured in both themes and
  passes RSB-65..RSB-69 in each; a requirement that passes only in dark
  fails.

## 8. Anti-patterns that fail the review

- A tab bar on two rows, or a control (dropdown, title) in the tab bar.
- The filter box invisible except for its placeholder; a placeholder in a
  colour below 4.5:1; a truncated "Type ? for help".
- Filter boxes of the two sidebars at different heights or y.
- A proposed requirement that cannot be told from an approved one at a glance.
- Approve and Reject the same visual weight, or Reject styled as primary.
- Text below 10 px; 9 px chips; metadata in the 2.6:1 muted.
- Status dots or diff rails as the only signal for a state.
- Hard-coded dark diff backgrounds in the light theme; line numbers that
  vanish in light.
- Popups clipped by the sidebar's overflow, popups without a boundary or
  shadow, a range-comment popover covering the selected text.
- "Loading changes…" as the only loading state; an error that blanks data
  already shown.
- Cards whose prose runs > 80 ch, or a 1-word-per-line column at 900.
- A page-level horizontal scrollbar from a long diff line.
- Borders as the first thing the eye sees: heavy card outlines, bright
  file separators, a loud sticky header line.
- Two diff viewers that look different (the home page's and the task
  page's; RS-REQ20).
- Inconsistent buttons: card buttons, composer buttons and panel buttons
  with different heights, radii or fonts.

## 9. Review groups and captures

Groups (catalogue in [README.md](README.md#review-group-catalogue)):
`sidebars` (with [left-sidebar.md](left-sidebar.md)), `popups`,
`states-right-sidebar`, `components` (inputs, buttons), `themes`, `shell`.
Sizes `900`/`1280`/`1600`/`1920` (height 1000), themes `dark`/`light`.
Component stories render a fixed-width frame (320/420/640/1400 px); capture
them at `1600` (`1920` for the 1400 px frames) in both themes.

### `states-right-sidebar` (the primary group for this brief)

| Story id                                                     | Sizes     | Themes |
| ------------------------------------------------------------ | --------- | ------ |
| `pages-taskdetails--review-areqs`                            | all four  | both   |
| `pages-taskdetails--review-spec-changes`                     | 1280,1920 | both   |
| `pages-taskdetails--review-implementation-details`           | 1280,1920 | both   |
| `pages-taskdetails--review-tests`                            | 1280,1920 | both   |
| `pages-taskdetails--review-tests-wide`                       | 1600      | both   |
| `pages-taskdetails--review-code`                             | all four  | both   |
| `pages-taskdetails--code-wide`                               | 1600,1920 | both   |
| `pages-taskdetails--code-wide-diff-only`                     | 1600,1920 | both   |
| `pages-taskdetails--right-collapsed`                         | 1280      | dark   |
| `pages-home--with-changes-sidebar`                           | all four  | both   |
| `pages-home--changes-sidebar-maximized`                      | 1600      | both   |
| `pages-home--no-changes-sidebar`                             | 1280      | both   |
| `changes-sidebar--manager-narrow`                            | 1600      | both   |
| `changes-sidebar--manager-medium`                            | 1600      | both   |
| `changes-sidebar--manager-full`                              | 1920      | both   |
| `changes-sidebar--manager-code-narrow`                       | 1600      | both   |
| `changes-sidebar--manager-code-full`                         | 1920      | both   |
| `changes-sidebar--branch-narrow`                             | 1600      | both   |
| `changes-sidebar--branch-code-medium`                        | 1600      | both   |
| `changes-sidebar--branch-code-full`                          | 1920      | both   |
| `changes-sidebar--branch-code-filtered`                      | 1600      | both   |
| `changes-sidebar--manager-filter-shortcuts`                  | 1600      | both   |
| `changes-sidebar--branch-spec-medium`                        | 1600      | both   |
| `changes-areq-card--proposed`                                | 1600      | both   |
| `changes-areq-card--proposed-expanded`                       | 1600      | both   |
| `changes-areq-card--editing-title`                           | 1600      | both   |
| `changes-areq-card--editing-text`                            | 1600      | both   |
| `changes-areq-card--approved`                                | 1600      | both   |
| `changes-areq-card--undelivered-stuck`                       | 1600      | both   |
| `changes-files-panel--task-files`                            | 1600      | both   |
| `changes-files-panel--pinned-narrow`                         | 1600      | both   |
| `changes-files-panel--pinned-full`                           | 1920      | both   |
| `changes-files-panel--full`                                  | 1920      | both   |
| `components-taskdetails-filediff--modified-file-story`       | 1600      | both   |
| `components-taskdetails-filediff--added-file-story`          | 1600      | both   |
| `components-taskdetails-filediff--deleted-file-story`        | 1600      | both   |
| `components-taskdetails-filediff--with-navigation`           | 1600      | both   |
| `components-taskdetails-filediff--load-full-file`            | 1600      | both   |
| `components-taskdetails-filediff--long-path-narrow-panel`    | 1600      | both   |
| `components-taskdetails-diffviewer--simple-change`           | 1600      | both   |
| `components-taskdetails-diffviewer--intra-line-highlighting` | 1600      | both   |
| `components-taskdetails-diffviewer--multiple-hunks`          | 1600      | both   |
| `components-taskdetails-diffviewer--large-diff`              | 1600      | both   |
| `components-taskdetails-diffviewer--added-file`              | 1600      | dark   |
| `components-taskdetails-diffviewer--deleted-file`            | 1600      | dark   |
| `components-taskdetails-taskdiffsummary--small-diff`         | 1600      | both   |
| `components-taskdetails-taskdiffsummary--large-diff`         | 1600      | both   |
| `components-taskdetails-taskdiffsummary--no-changes`         | 1600      | both   |
| `components-taskdetails-taskdiffsummary--untracked-only`     | 1600      | dark   |
| `components-taskdetails-modifiedfiles--default`              | 1600      | both   |
| `components-taskdetails-modifiedfiles--with-search`          | 1600      | dark   |
| `components-taskdetails-modifiedfiles--status-filtered`      | 1600      | dark   |
| `components-taskdetails-modifiedfiles--empty-state`          | 1600      | both   |
| `components-taskdetails-modifiedfiles--many-files`           | 1600      | dark   |
| `components-taskdetails-contextfilespanel--empty`            | 1600      | dark   |
| `components-taskdetails-contextfilespanel--few-files`        | 1600      | both   |
| `components-taskdetails-contextfilespanel--many-files`       | 1600      | dark   |
| `components-taskdetails-contextfilespanel--all-reason-types` | 1600      | both   |
| `components-taskdetails-contextfilespanel--agents-md-only`   | 1600      | dark   |

### `popups` (this surface's popups, reviewed with every other popup)

| Story id                                         | Sizes | Themes |
| ------------------------------------------------ | ----- | ------ |
| `changes-files-panel--file-list-open`            | 1600  | both   |
| `changes-files-panel--range-comment-open`        | 1600  | both   |
| `changes-areq-card--range-comment-open`          | 1600  | both   |
| `changes-areq-card--comment-on-selection`        | 1600  | both   |
| proposed `changes-sidebar--filter-key-menu-open` | 1600  | both   |
| proposed `changes-sidebar--filter-advanced-open` | 1600  | both   |

### `sidebars`

`pages-taskdetails--review-areqs`, `pages-taskdetails--review-code`,
`pages-home--with-changes-sidebar` at 1280 and 1920, both themes, side by
side with the left-sidebar captures of [left-sidebar.md](left-sidebar.md)
§9; plus `pages-home--changes-sidebar-maximized` and
`pages-home--left-sidebar-maximized` at 1600.

### Review-adjacent panels (`components` group, family check)

These panels are not in the sidebar (`SnapshotBrowser` is the
Recorded-changes modal; `SpecSuggestionsPanel` lives in the
Instructions Card), but they show review content and must look like the
sidebar's card family (RSB-12, RSB-14, RSB-61, RSB-65): one capture each at
1600, dark and light:
`task-details-snapshotbrowser--default`,
`task-details-snapshotbrowser--empty`,
`task-details-snapshotbrowser--large-history`,
`components-specsuggestionspanel--mixed-results`,
`components-specsuggestionspanel--collapsed`,
`components-specsuggestionspanel--error-state`. They fail if they use
`gray-*`/`white/x` utilities, sub-10 px text, or a card style unlike
RSB-14. (The story-only `CodeReviewPanel`, `MemoryBrowser` and
`SemanticSearchPanel` were removed, 2026-11-24: review findings are the
changes sidebar's, and no spec places the other two.)

### Missing stories (needed for this brief)

- (Done 2026-11-26: `changes-sidebar--loading` (the stand-in changes API's
  `pending` option, RSB-50) and `changes-sidebar--empty-scope` (a branch with
  an empty record, no requirement and no milestone, RSB-52). The `?` menu is
  `changes-sidebar--filter-key-menu-open`; the advanced panel open is
  `pages-taskdetails--changes-filter-options-open`, RSB-11.)
- `changes-sidebar--error` — the service failing after a first load,
  RSB-51: the stand-in has no "fail from the next read" mode yet, and the
  stories do not poll.
- `changes-sidebar--manager-conversation-scope` — a non-main conversation
  with the switch to all branches (RS-REQ10): the stand-in does not model
  per-conversation branches.
- `changes-areq-card--action-failed` and `changes-areq-card--approving` —
  RSB-17; `changes-areq-card--agent-added` — RSB-19 (FM-REQ50).
- `changes-files-panel--diff-loading-and-error` and
  `changes-files-panel--binary-and-no-diff` — RSB-40: the files panel's
  stories are hand-written props (on the WTA-REQ10 rule-6 allowlist); they
  come with its move onto the stand-in changes API.

### Target and stop criteria

- **Target rating ≥ 8/10** for `states-right-sidebar` and for this surface's
  share of `popups` and `sidebars`.
- **Exit** when: the rating is ≥ 8 with only minor or subjective notes;
  every RSB requirement that can be judged from the captures passes in
  both themes; RSB-3, RSB-7, RSB-33, RSB-34, RSB-58, RSB-66 and RSB-70
  pass without exception (the hard gates); all states listed above are
  intentional (none looks unfinished).
- **Escalate** to the operator with before/after screenshots after 4
  rounds without reaching the target, or when a fix would change a spec
  decision (the tab names, the order, the system-managed tab, the comment
  wording).
- Findings are fixed at the token or shared-component level
  (`HistorySearch`, `FileDiff`/`DiffViewer`, the popup surface, the card
  frame) and the whole group is re-captured, not only the story that
  showed the problem.
