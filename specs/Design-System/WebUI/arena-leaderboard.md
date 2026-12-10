<!-- cspell:words drafttaskcardview instructionscard modelsdropdown uncoloured -->

# Arena, Leaderboard and the arena-mode picker (ARENA)

Prefix `ARENA`. Review groups: `secondary-pages`, `states-arena`,
`components` (the picker inside the models dropdown), `themes`. Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) and the shared controls of
[settings.md §2.1–§2.3](settings.md#21-the-secondary-page-frame-shared-by-every-secondary-brief)
(`SET-1` to `SET-35`).

Surfaces (code checked 2026-11-21):

| Surface                              | Route / component                                                                                                                         | Storybook title                                         |
| ------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| Chat/Research Arena                  | `/arena`, `routes/(app)/arena.tsx`                                                                                                        | `Pages/Arena`                                           |
| Leaderboard                          | `/leaderboard`, `routes/(app)/leaderboard.tsx`                                                                                            | `Pages/Leaderboard`                                     |
| Arena modes                          | the `⚔` options of `ModelsDropdown` (the separate `ArenaModePicker` and `ArenaModeBadge` were removed 2026-11-26: nothing rendered them) | `Common/ModelsDropdown` (`arena-mode`)                  |
| Arena options in the models dropdown | `ModelsDropdown`                                                                                                                          | `Common/ModelsDropdown` (`arena-mode`, `compact-arena`) |

Both pages render under the global `Navbar` (SET-1). Each page is a View
driven by a page ViewModel over its services (WTA-AREQ3):
`pages/arena/ArenaPageView.tsx` with `createArenaPageVM`, and
`pages/leaderboard/LeaderboardPageView.tsx` with `createLeaderboardPageVM`.
The routes supply the live services (`pages/*/services-context.tsx`; the
REST server serves no arena routes yet, so the live arena keeps a started
battle waiting and the live leaderboard is empty), and the stories the
stand-ins of `stand-ins/arena.ts` (the ratings per category, a battle whose
answers arrive at once) in the story app frame. A story is an initial state
of the ViewModel, and the stories stay interactive (start a battle, vote,
change the category). A parity test
(`pages/__tests__/arena-leaderboard-parity.test.tsx`) checks that the route
and the story render the same page.

Specs: [ArenaMode.md](../../ArenaMode.md),
[WebUI-PRD → Arena & Leaderboard System](../../WebUI-PRD.md#arena--leaderboard-system),
[Chat/Research Arena page](../../WebUI-PRD.md#chatresearch-arena-page-arenachat),
[Arena mode in the model picker](../../WebUI-PRD.md#arena-mode-in-model-picker-unified-approach),
[Leaderboard pages](../../WebUI-PRD.md#leaderboard-pages),
[Arena mode on the draft card](../../WebUI-PRD.md#arena-mode-blind-model-comparison).

## 1. Purpose and top workflows

Users: power users comparing models blind, and anyone reading the rankings.

1. **Run a blind battle**: type a question, pick a thinking level and arena
   mode, press Battle!, watch two anonymous answers stream side by side.
2. **Judge and vote**: read both answers at a comfortable measure, vote A /
   B / Tie / Both bad.
3. **See the reveal**: model names, providers, ELO change per side, then start
   a new battle.
4. **Read the leaderboard**: rank, model, provider, ELO, battles, win rate,
   trend, filtered by category, language and time range; sort by a column.
5. **Pick an arena mode when launching a task**: the arena section at the top
   of the models dropdown, the "Arena: Balanced ×2" badge, clear it.

## 2. Elements and states

### 2.1 Arena page

- **ARENA-1 Header.** Page title "Arena" (SET-2 size, shared with the other
  secondary pages) and the category tabs Chat / Research / Deep Thinking
  (SET-34; today `role="tab"` items in a `nav` with no `tablist`, no arrow
  keys). Tabs and title share the 24 px left edge.
- **ARENA-2 Prompt.** A multi-line textarea, 4 rows (≈ 112 px) growing to 12
  rows, on the shared input surface with a ≥ 3:1 boundary (SET-11), a visible
  label or a heading that names it ("Your question" / "Research brief"),
  placeholder as an example. Disabled (read-only look per SET-23) while a
  battle runs, still showing the prompt.
- **ARENA-3 Controls row.** Thinking level as a segmented control (SET-19:
  `role="radiogroup"`, arrow keys; four items Instant / Think / XThink / Deep
  Think, each with its description in a tooltip), the arena-mode select
  (SET-15, label "Arena mode" visible or as a leading text inside the
  control, not "Arena: Balanced" repeated in every option), and the primary
  "Battle!" button right-aligned (SET-20, label ≥ 4.5:1: `text-on-brand` maps
  to `--text-inverse`, white on light `#2881ff` is 3.7:1). All three at one
  height (SET-10 compact, 32 px; today the pills are ~28 px, the select ~30
  px, the button 36 px). Battle! is disabled with the reason ("Type a
  question") while the prompt is empty.
- **ARENA-4 Response panes.** Two equal columns, 16 px gap, each a bordered
  pane (one level): header "Model A" / "Model B" (14 px 600) with a status at
  the right (streaming dot + "Writing…", "Done", thinking indicator for
  Think levels), then the answer. Panes are equal height within the viewport
  and scroll independently when long (max height = viewport − header −
  controls − vote row), with a sticky pane header.
- **ARENA-5 Answer text.** Rendered markdown (headings, lists, bold, code
  blocks with the app's code style); today the answer is a raw string, so
  `**TCP**` shows its asterisks: fails. Body 14 px / 1.6 `--text-primary` (not
  `--text-secondary`: the answer is the content), measure 60–75 ch per pane at
  1280 px; at 1920 px the panes cap at ~760 px each and centre (the current
  `max-w-4xl` gives ~430 px panes at every width: under 60 ch at 14 px).
- **ARENA-6 Streaming.** A 3-line skeleton until the first token, then text
  with a blinking-free caret or a pulsing dot at the end; skeleton pulse off
  under reduced motion.
- **ARENA-7 Vote row.** Centred under the panes, appears when both answers
  are complete (disabled with "Waiting for both answers" while streaming).
  "A is better" and "B is better" are the two primary choices, visually equal
  and placed under their own pane's centre or as a symmetric group; Tie and
  Both bad secondary (SET-20). Keyboard shortcuts 1 / 2 / 3 / 4 shown as key
  caps in the buttons' tooltips. 36 px tall. When a side fails, times out or
  the battle is cancelled, the vote row does not appear: that side's pane
  shows the reason in `--status-error` in place of its answer, and the row
  under the panes offers New battle and, unless cancelled, Retry
  ([ArenaMode.md → When an answer does not complete](../../ArenaMode.md#when-an-answer-does-not-complete)).
- **ARENA-8 Reveal.** After the vote, each pane header shows the model name
  (a model mark + friendly name, the same avatar-like mark the feed uses), the
  provider, and the ELO delta with sign and arrow (▲ +12 green, ▼ −12 red, –
  0 neutral; SET-32 contrast in both themes); the result line ("Result: B is
  better") and a secondary "New battle" button. The winner's pane's edge is
  the success colour (one edge, no second outline around it) so the outcome
  is visible at a glance; the revealed model's name is a tonal tag.
- **ARENA-9 Battle history** (spec: collapsible list below; not built: audit
  only, no requirement on the capture).
- **ARENA-10 Empty state.** Before the first battle, the area under the
  controls explains the flow in one line and shows nothing else (no empty
  panes).

### 2.2 Leaderboard page

- **ARENA-20 Header.** Title "Leaderboard" and category tabs (Coding / Chat /
  Deep Thinking / Research per spec) per SET-34.
- **ARENA-21 Filters row.** Each category's own filters, as
  [WebUI-PRD.md](../../WebUI-PRD.md) "Leaderboard Pages" names them, then
  the time range (All time / Last 30 days / Last 7 days), which every
  category has:
  - Coding: language (All / Rust / TypeScript / Python / Go / Java / C/C++ /
    Ruby) and task type (All / Bug fix / Feature / Refactor / Test writing).
  - Chat: question complexity (All / Simple Q&A / Analysis / Creative).
  - Research: research type (All / Literature review / Technical analysis /
    Competitive analysis).
  - Deep Thinking: the time range only.

  A category shows only its own filters, and choosing a category sets them
  all back to All. Each filter is the same select with its own option list,
  at 32 px (SET-15) with a visible or leading label; the row is a toolbar
  above the table, 48–56 px, sharing the left edge.

- **ARENA-22 Table.** Columns Rank, Model, Provider, ELO, Battles, Win rate,
  Trend; headers per SET-30 and sortable (clickable column headers,
  `aria-sort`, ELO descending by default; ties keep rank order); rows per
  SET-31 at 40–44 px with 12–16 px cell padding; numbers right-aligned,
  tabular. No rule between the filter row and the table (the space
  separates them); the footer's rule is as wide as the table, so the rules'
  ends line up. The podium ranks (1–3) are a brand-tinted circle without a
  ring.
- **ARENA-23 Rank.** Top three marked by a shape and a word, not emoji only:
  a 20 px medal glyph (SVG, gold / silver / bronze tones with ≥ 3:1) plus the
  digit, `aria-label="Rank 1"`. Today the ranks are Unicode emoji medals
  that render differently per platform and replace the number: fails.
- **ARENA-24 Model.** The model mark (16–20 px) and friendly name (14 px 500);
  long names truncate with a tooltip at ~280 px.
- **ARENA-25 Provider.** A provider badge or dot + name. Today the dot uses
  `var(--color-provider-…)` tokens that are not defined in `app.css`, so it
  renders no colour: define provider tokens (one hue per provider, ≥ 3:1 dot)
  or drop the dot.
- **ARENA-26 Trend.** "▲ 12", "▼ 5", "–" with success / error / neutral tones
  (spec: arrows). Today the tone class is built at runtime
  (`text-${color}`), which Tailwind cannot see, so it is likely uncoloured.
- **ARENA-27 Footer.** "N total battles · Last updated 3 m ago" (12–13 px
  `--text-secondary`), relative time with the absolute on hover.
- **ARENA-28 Empty.** "No battles yet" per SET-6 with a primary "Start a
  battle" linking to `/arena`; the filters stay visible. Shown only when a
  read succeeded and returned no ratings.
- **ARENA-29 Loading and error:** skeleton rows while the first read of a
  filter runs; a failed read shows an error banner with Retry (SET-8), never
  the empty state, and rows from an earlier read stay under the banner
  marked stale with their "Last updated" time.

### 2.3 Arena-mode picker and badge

The picker is the models dropdown's arena section and the badge the
dropdown's selected arena chip (`ModelsDropdown`, `Common/ModelsDropdown`
`arena-mode`); there is no other picker component (the unrendered
`ArenaModePicker` / `ArenaModeBadge` were removed 2026-11-26). Today the
dropdown lists the arena options (`⚔`) among the models without a section of
their own: ARENA-40 to ARENA-43 are not met yet.

Spec: [ArenaMode.md → arena options in the model picker](../../ArenaMode.md#arena-options-in-the-model-picker),
[behaviour](../../ArenaMode.md#behavior).

- **ARENA-40** The section sits at the top of the models dropdown, inside the
  shared popup surface (WUI-AREQ2), with a section label "Arena modes" (11–12
  px, 600, uppercase or small caps, `--text-secondary`: not `--text-muted`)
  and a divider before the individual models.
- **ARENA-41** Each option: a 16 px line icon (SVG, one family with the app's
  icons), the label "Arena High Effort / Balanced / Low Cost / Random" (14 px
  500), the description (12 px `--text-secondary`, one line, truncation with
  the full text in a tooltip). Emoji icons (sparkles, money bag, die) fail the
  style target: replace with line icons.
- **ARENA-42** Selected: brand-tinted fill (`--brand-subtle`), brand label
  ≥ 4.5:1, a check at the right (16 px, `aria-hidden`; the selection is
  `aria-selected`); hover: `--surface-hover`; focus-visible ring (SET-14).
  Rows 44–48 px (two lines), full-width hit target. Arrow keys move,
  Enter/Space selects, selecting the selected one deselects.
- **ARENA-43 Badge.** "Arena: Balanced ×2" (spec) as a chip per SET-35 with a
  brand border, the crossed-swords as a line icon, and a 24×24 px clear
  button with the name "Exit arena mode" (today the × is ~12 px: fails the
  target size).

## 3. Layout and density

- **ARENA-50 900 px.** Arena: prompt and controls full width (minus 24 px
  gutters); the controls row wraps to two lines (segmented + select, then
  Battle! right-aligned) without overlap; the panes stack vertically (A then
  B) below 1024 px of content, each with its header, so neither drops under
  45 ch. Leaderboard: Provider and Battles columns may hide below 900 px, or
  the table scrolls in its frame (SET-33).
- **ARENA-51 1280 px.** Arena: panes side by side, each 60–75 ch; the vote
  row fits on one line. Leaderboard: all seven columns without horizontal
  scroll.
- **ARENA-52 1600 / 1920 px.** Arena content capped at ~1560 px and centred
  so each pane stays ≤ 75 ch; leaderboard table capped at ~1200 px so the
  numbers are not 1000 px from the model names.
- **ARENA-53 Vertical economy.** Arena header (title + tabs) ≤ 104 px; the
  prompt + controls block ≤ 180 px at rest, so at 1000 px height the panes
  start above 360 px and show ≥ 20 lines of answer each. The vote row stays
  visible without scrolling the page (sticky at the bottom of the content
  area while the panes scroll).

## 4. Typography

- **ARENA-60** Page title per SET-2; tab labels 13–14 px 500; answer text 14
  px / 1.6; code blocks JetBrains Mono 13 px; table body 14 px; table header
  11–12 px; ELO values mono or tabular sans, 600; minimum 12 px (the
  segmented control's 12 px labels are the floor).
- **ARENA-61** Model names and providers in sans; numbers tabular.

## 5. Colour and contrast

- **ARENA-70** Tokens only; `bg-surface` (= `--surface-card`) panes on the
  page background with a pane border ≥ 1.5:1 (decorative) and the controls'
  boundaries ≥ 3:1 (SET-122).
- **ARENA-71** ELO deltas and trends: success / error tones with arrows and
  signs (colour never alone), ≥ 4.5:1 in both themes (light
  `--status-success` `#16a34a` is 3.3:1: darken or use the word in
  `--text-primary` with a coloured arrow).
- **ARENA-72** Selected segment and selected picker option meet SET-19 /
  ARENA-42 contrast in both themes.
- **ARENA-73** Medal tones (gold, silver, bronze) are decorative; the digit
  carries the rank at ≥ 4.5:1.

## 6. Interaction states

- **ARENA-80** Targets: segmented items ≥ 28 px tall and ≥ 24 px wide (32 px
  preferred to match the select and button); vote buttons 36 px; sortable
  headers full-cell hit area.
- **ARENA-81** Keyboard: Tab order prompt → thinking level (arrows inside) →
  arena mode → Battle!; Ctrl/⌘+Enter in the prompt starts a battle; 1–4 vote
  when the vote row is active; Escape in the picker closes the dropdown and
  returns focus.
- **ARENA-82** Disabled Battle! and vote buttons show their reason
  (SET-21). Busy: Battle! shows "Starting…" until the stream opens.
- **ARENA-83** Motion: streaming caret/dot and skeletons stop under reduced
  motion; the reveal does not animate the ELO numbers beyond a 150 ms fade.

## 7. Themes

- **ARENA-90** Dark: the panes are a quiet step above the page; the brand cyan
  marks only the selected tab, selected segment, Battle! and the winner's
  outline.
- **ARENA-91** Light: the selected segment's white label on blue passes
  (SET-20); provider dots and trend tones visible on white; medal glyphs keep
  ≥ 3:1 outlines.
- **ARENA-92** Both themes captured for every state in §9.

## 8. Anti-patterns that fail the review

- Stories that render a copy of the page instead of the page.
- Markdown shown as raw text in the answers.
- Answers in `--text-secondary` at a 430 px measure on a 1920 px screen.
- Emoji as rank medals or picker icons.
- Undefined colour tokens (provider dots) and runtime-built Tailwind classes
  (trend tones) that silently render nothing.
- Controls in one row at three different heights.
- A vote row that scrolls out of view while the answers are read.
- "Arena:" repeated inside every select option.
- The page's own 700 px height inside a 1000 px viewport (story frame).

## 9. Review groups and captures

Sizes 900, 1280, 1600, 1920 (height 1000); themes dark and light.

### `states-arena`

| Story id                                              | Sizes                 | Notes                       |
| ----------------------------------------------------- | --------------------- | --------------------------- |
| `pages-arena--empty-state`                            | 900, 1280, 1920       |                             |
| `pages-arena--battle-in-progress`                     | 1280                  | streaming skeletons         |
| `pages-arena--battle-complete`                        | 900, 1280, 1600, 1920 | vote row; measure check     |
| `pages-arena--after-vote`                             | 1280                  | reveal                      |
| `pages-arena--deep-thinking-mode`                     | 1280                  |                             |
| `pages-leaderboard--coding-leaderboard`               | 900, 1280, 1920       |                             |
| `pages-leaderboard--chat-leaderboard`                 | 1280                  |                             |
| `pages-leaderboard--deep-thinking-leaderboard`        | 1280                  |                             |
| `pages-leaderboard--empty-leaderboard`                | 1280                  |                             |
| `pages-leaderboard--loading`                          | 1280                  | skeleton rows               |
| `pages-leaderboard--error`                            | 1280                  | banner with Retry, no empty |
| `pages-leaderboard--sorted-by-win-rate`               | 1280                  | `aria-sort`; ranks kept     |
| `pages-leaderboard--research-leaderboard`             | 1280                  |                             |
| `common-modelsdropdown--arena-mode`                   | 1280                  | picker in context           |
| `common-modelsdropdown--compact-arena`                | 1280                  |                             |
| `components-drafttaskcardview--arena-mode`            | 1280                  | the badge on the draft card |
| `task-details-instructionscard--task-feed-arena-mode` | 1280                  |                             |

Story work needed (capture-tooling agent):

- (Done 2026-11-24: the routes and the stories render `ArenaPageView` and
  `LeaderboardPageView` over their page ViewModels, in the app frame.)
- (Done 2026-11-26: `pages-arena--streaming-partial` and
  `pages-arena--long-answers`, battle states of the page ViewModel;
  `common-modelsdropdown--arena-mode` opens the list in its play, in the
  `popups` group.)

### `secondary-pages`

`pages-arena--battle-complete` and `pages-leaderboard--coding-leaderboard` at
1280 and 1600, both themes.

### Target and stop criteria

- Target ≥ 8/10 for `states-arena` with only minor notes.
- Stop when: the stories render the real pages in the shell; answers render
  markdown at 60–75 ch; the controls row is one height; ranks, providers and
  trends render with shapes, words and defined tokens in both themes; the
  picker meets ARENA-40–ARENA-43; the family matches the other secondary
  pages (title size, tabs, tables).
- Escalate after 4 rounds below 8.
