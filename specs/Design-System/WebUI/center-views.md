<!-- cspell:words AREQ AREQs Codex keyframe letterbox letterboxes scrollback xterm ux-home Wireshark desktopsessionviewer lightbox llmrequestdetailmodal llmtraffic neighbours rawllmview taskdetails -->

# The centre views: TUI and RAW LLM (and the desktop session viewer) — design brief

**Prefix:** `VIEW` · **Surface:** the central column's two non-GUI views
(the campaign plan's "RAW LLM, the TUI view in the page") and the desktop
session viewer component · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md),
[Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md). The bottom row under both
views is [instruction-card.md](instruction-card.md); the GUI view is
[activity-feed.md](activity-feed.md).

**Implements:**

- TUI:
  [TDP-AREQ4](../../WebUI-Task-Details-Page.md#tdp-areq4-no-instructions-card-under-the-terminal)
  (only the card's bottom row; focus to the terminal),
  [TDP-AREQ10](../../WebUI-Task-Details-Page.md#tdp-areq10-opening-a-sidebar-resizes-the-terminal-and-hides-none-of-it),
  [TDP-AREQ11](../../WebUI-Task-Details-Page.md#tdp-areq11-switching-gui-and-tui-is-a-visibility-swap),
  [TDP-AREQ15](../../WebUI-Task-Details-Page.md#tdp-areq15-no-infinite-animation-runs-while-the-terminal-is-shown),
  [TDP-AREQ16](../../WebUI-Task-Details-Page.md#tdp-areq16-switching-the-center-view-leaves-the-sidebars-alone),
  [WebUI-Terminal-Size.md](../../WebUI-Terminal-Size.md)
  ([TSIZE-AREQ1](../../WebUI-Terminal-Size.md#tsize-areq1-a-viewers-grid-comes-from-its-window-at-a-fixed-font-statusproposed)
  fixed 13 px font, letterbox or scroll;
  [TSIZE-AREQ8](../../WebUI-Terminal-Size.md#tsize-areq8-keystroke-to-echo-within-15-ms-statusproposed)
  echo within 15 ms, no blinking cursor),
  [WebUI-Terminal-Links.md](../../WebUI-Terminal-Links.md) (TLINK-AREQ1..9:
  links as an overlay, hover tooltip, the Links… list, read-only viewers),
  the seek preview of
  [TDP-AREQ7](../../WebUI-Task-Details-Page.md#tdp-areq7-the-session-timeline-is-a-discreet-activity-strip-on-the-top-bar)
  (the terminal at a moment, "Back to live").
- RAW LLM:
  [LLM-Traffic-Visualizer.md → WebUI redesign: the RAW LLM view](../../LLM-Traffic-Visualizer.md#webui-redesign-the-raw-llm-view-2026-11-19)
  (LTV-AREQ1..9), [WebUI-PRD.md → LLM Request Viewer](../../WebUI-PRD.md#llm-request-viewer),
  [LLM-Traffic-Sources.md](../../LLM-Traffic-Sources.md) (no traffic, why).
- Desktop session viewer: the computer-use viewer (`computer-use-vm.ts`),
  [Computer-Use](../../Computer-Use/) specs; it is a component with stories
  and no page today.

**Code today:** TUI — `webui/app/src/components/task-details/TerminalPanel.tsx`
(xterm.js, 13 px JetBrains Mono, background hard-coded `#0b0f14`, the
read-only reason strip `bg-amber-950/40 text-amber-200`, the Links… button,
the local-echo toggle, the link tooltip), `TerminalSeekPreview.tsx`,
`TerminalLinksMenu.tsx`, `lib/terminal-layout.ts` (grid from pixels,
letterbox/scroll), the page's `center-view-terminal` host. RAW LLM —
`webui/app/src/components/llm-traffic/` (`LlmTrafficView.tsx`,
`TrafficToolbar.tsx`, `TrafficTable.tsx`, `ExchangeDetail.tsx`,
`ChatBlocks.tsx`, `BodyViewer.tsx`, `TimingTab.tsx`, `DiffTab.tsx`,
`TrafficFooter.tsx`, `LlmTrafficButton.tsx`, `LlmTrafficPanel.tsx`).
Desktop — `webui/shared/src/components/task-details/DesktopSessionViewer.tsx`.

**Measured today** (dark, both sidebars open): the centre column is 352 px
at 900, 492 at 1280, 652 at 1600, 812 at 1920; the terminal pane fills it
above the 43 px bottom row (a 492 × ~870 px pane at 1280 holds about 60 ×
50 cells at 13 px). In RAW LLM at 1280 the list is on top and the detail
below (LTV-AREQ1 narrow layout); list rows are 24 px; the column headers
and most labels are 10–11 px; the filter box is 32 px.

## 1. Purpose and top workflows

**TUI** is the agent's own terminal interface, live (read-write or watch
only) or replayed. The operator types into it as into a local terminal and
expects it to feel native: crisp, instant, exact.

1. Watch and drive the agent in its native TUI; answer its prompts.
2. Follow a file path, session handle or URL printed in the terminal
   (sidebar, session switch, new tab).
3. See the terminal as it was at a moment (seek from the timeline strip or
   from RAW LLM's TUI button) and go back to live.
4. Watch without typing (Watch only).

**RAW LLM** is the session's LLM traffic, for debugging the agent loop, in
the tradition of browser DevTools' Network panel, Wireshark and Postman.

1. Scan the exchanges: who (thread, model), when, how big, how long, how
   costly, what failed.
2. Read what one turn added and what the model answered (Turn tab).
3. Inspect the raw request and response, the timing, the diff with the
   previous request.
4. Filter (`!error`, `@model`, `tool:`, `prompt:>50k`) and aggregate.
5. Jump to the same moment in GUI or TUI.

**Desktop session viewer** shows a computer-use session: the screenshot
with highlighted elements and the accessibility tree.

## 2. Elements and states

### 2.1 TUI view

- **VIEW-1** The terminal pane takes exactly the centre column's box above
  the bottom row (TDP-AREQ10): its right and bottom edges never pass the
  column; the xterm screen's scroll width equals its client width when the
  grid fits.
- **VIEW-2** Fixed font: 13 px JetBrains Mono (TSIZE-AREQ1), never scaled
  with the window or the column; the line height is the terminal's
  (1.0–1.2), crisp at 1× and 2× device pixel ratio (no blurred glyphs from
  fractional offsets).
- **VIEW-3** When the session's grid is smaller than the pane, the grid is
  drawn at the top-left and the rest of the pane is empty in the terminal's
  background colour (letterbox, TSIZE-AREQ1), with no visible seam between
  the grid and the empty area. When the grid is larger than the pane, the
  pane scrolls in both directions with the shared quiet scrollbars, and a
  small muted note in a corner states "Session is 120 × 40; this view
  shows 61 × 38" (or similar) on hover or for 3 s after a resize.
- **VIEW-4** The terminal background and the page background are one
  decision per theme: either the terminal uses the page background (the
  one-background direction, TDP-AREQ23) or it is a deliberate, slightly
  recessed `--surface-inset` panel with the same token in both views of the
  shell. Today it is a hard-coded `#0b0f14` that differs from the page's
  `#05070d` by a visible step in dark and is a black slab in light
  (fails: no hard-coded colour; the light theme's terminal is a decision,
  see the spec audit).
- **VIEW-5** The terminal's ANSI palette is defined per theme (16 colours
  plus foreground, background, cursor, selection), each ANSI foreground
  colour ≥ 4.5:1 on the terminal background except the "black/bright black"
  pair, which is ≥ 3:1; selection is visible (≥ 3:1 against the
  background) and does not hide the text.
- **VIEW-6** Cursor: a steady block or bar (no blink, TSIZE-AREQ8), visible
  ≥ 3:1; hidden when the terminal is read-only.
- **VIEW-7** Focus: switching to TUI focuses the terminal (TDP-AREQ4); a
  focused terminal shows a subtle focus cue at the pane's edge (a 1–2 px
  inset line ≥ 3:1) so the operator knows keys go to the agent; an
  unfocused one shows none.
- **VIEW-8 Read-only states.** Watch only, observer, no attach permission
  and an ended session's recording each show **one** quiet strip at the
  top of the pane (≤ 28 px) with the reason in words ("Watching only: what
  you type is not sent", "Session ended — replaying the recording") and,
  where it applies, the action (Stop watching only, Branch). It uses the
  warning or neutral tokens (today `bg-amber-950/40 text-amber-200`), and
  it pushes the grid down rather than covering it.
- **VIEW-9 Links** (TLINK-AREQ3..7): a resolved link is underlined while
  hovered with a pointer cursor; its tooltip (on the shared popup surface,
  12 px, ≤ 320 px wide) names the action ("Open `src/lib.rs:12` in the
  sidebar"); a path with several candidates opens a small menu at the
  pointer on the shared popup surface. Text that is not a link changes
  nothing on hover.
- **VIEW-10 Links… list** (TLINK-AREQ5): the Tab-reachable **Links…**
  control appears only while focused, in a corner, never over the grid
  otherwise; Ctrl+Shift+L opens the list on the shared popup surface,
  arrows and Enter work, Escape returns focus to the terminal.
- **VIEW-11 Seek preview** (TDP-AREQ7): the terminal at a moment is shown
  read-only over the live one with a pill naming the moment ("At 03:36:01")
  and **Back to live** as a button (≥ 28 px); the pill does not cover the
  grid's first row (it sits in the pane's top margin or the read-only
  strip).
- **VIEW-12 Connecting, disconnected, ended.** Connecting: a quiet line
  "Connecting to the terminal…" in the pane, no spinner larger than 16 px.
  Disconnected: the strip of VIEW-8 in the error tokens with Reconnect.
  Ended with no recording: a centred message saying so and offering GUI and
  RAW LLM.
- **VIEW-13** No infinite animation on the page while the TUI is shown
  (TDP-AREQ15); the local-echo toggle and any terminal chrome are static.
- **VIEW-14** Under the terminal the card is only its bottom row, with
  Watch only in the composer slot (CARD-25); nothing else of the page
  overlaps the pane.

### 2.2 RAW LLM view

- **VIEW-20 Layout by container width** (LTV-AREQ1): under ~900 px of
  column (every size with both sidebars open) the list is on top and the
  detail below, with a visible, draggable splitter (≥ 6 px hit area, a
  ≥ 3:1 grip on hover); wide, side by side with a vertical splitter. `z`
  maximizes the detail with a `◀ #7 of 23 ▶` strip.
- **VIEW-21 Toolbar** (LTV-AREQ3): one filter box in the sidebars' filter
  language, visually identical to the left and right sidebars' filter boxes
  (height, radius, placeholder style, `?` help), two quick chips `!error`
  and `kind:other` in the shared chip style with a visible on state, and an
  overflow `⋮` menu (Export HAR/JSONL, Columns) on the shared popup
  surface. No native selects or checkboxes (LTV-AREQ9).
- **VIEW-22 List** (LTV-AREQ2): one line per exchange, 24 px rows; the lane
  gutter (rails ≥ 3:1, a dot per exchange, fork/join connectors with the
  thread's colour), `#`, relative time, thread chip (only when it changes
  or is not `main`), model (friendly name, with the model mark of FEED-11
  allowed at 12 px), status, prompt tokens with a cache-hit bar, Δ, output
  tokens, cost, duration bar (first-byte wait shaded), tool chips and the
  preview. Columns drop by priority as the view narrows; every visible
  column has a header; numbers are right-aligned and tabular.
- **VIEW-23 Row states:** selected (a filled row in a token and a 2 px
  left accent, not only a hue change), related rows (the exchange carrying
  this row's tool results, and the one it answers) marked by a quieter
  tint or a link glyph in the gutter, errors in the danger tint **with** an
  error glyph or the status code in error colour, partial exchanges in the
  warning tint with a glyph; badges (slow first byte, `max_tokens`, cache
  miss, retried) as small labelled chips with tooltips.
- **VIEW-24 Footer**: sticky totals of the visible rows (`20 of 20 · 2.0k
prompt (0 % cached) · 1.0k out · 19 s in calls`) at ≥ 12 px and ≥ 4.5:1.
- **VIEW-25 Detail header** (LTV-AREQ4): `◀ #20 ▶`, the thread, then one
  line of model · status · duration (first byte) · prompt (cached share, Δ)
  · output · cost, and the buttons **GUI**, **TUI**, **Copy ▾** and maximize
  as buttons (not bare text), ≥ 24 px, in the shared icon/text-button style.
- **VIEW-26 Tabs** Turn, Conversation, Request, Response, Timing, Diff
  (keys `1`–`6`) in the page's own tab style (the same as the changes
  sidebar's tabs: underline or filled pill, one choice), ≥ 28 px high, the
  selected one ≥ 3:1 distinct by more than colour.
- **VIEW-27 Turn tab**: only what the turn added, then the response as chat
  blocks with role labels and a role-coloured rule (the author colours of
  the feed where the roles match: user, assistant, tool); tool calls link
  to the exchange carrying their result; a rewritten prompt shows a
  warning banner explaining the cache miss. Today the recorded fixtures
  show "The request has no parsable body; see the Request tab" and "The
  response has no content blocks" (captured 2026-11-21 on
  `pages-taskdetails--recorded-codex-raw-llm` #20 and
  `components-llmtraffic-rawllmview--wide-1100` #15: the fixtures seem to
  lack the parsed conversation the spec says they carry): the review needs a
  fixture whose Turn tab has content (see Missing).
- **VIEW-28 Conversation tab**: system prompt and tools collapsed with
  their sizes, each call paired with its result, earlier messages grouped
  and expandable, long blocks clamped with "show all"; prose at a 45–75 ch
  measure inside a wide detail.
- **VIEW-29 Request / Response tabs**: headers collapsed above the body,
  redacted values marked (`[redacted]` in a muted chip), a Tree | Pretty |
  Raw segmented control, find-in-body; a JSON tree with disclosure
  triangles ≥ 16 px hit areas, keys and values in distinct token colours
  ≥ 4.5:1; streamed responses with Assembled | Events and an SSE table.
- **VIEW-30 Timing tab**: a horizontal bar sent → waiting → streaming →
  end with labelled segments, a mini waterfall of neighbours, the usage and
  cost table right-aligned.
- **VIEW-31 Diff tab**: a structural diff over messages with the diff
  tokens of the right sidebar's diff viewer (added/removed tints, word
  highlights).
- **VIEW-32 Large bodies** (LTV-AREQ5,
  `components-llmtraffic-rawllmview--large-body-500-kb`): the view stays
  responsive; a clamped string ends with "… +N KB (show all)"; past 5 MB a
  "Download / Open raw" panel replaces the viewer.
- **VIEW-33 States** (LTV-AREQ8): first load as skeleton rows in the list
  grammar; a loading detail keeps the previous one dimmed under a thin
  progress line; nothing captured (`--nothing-captured`) explains why and
  shows the config line as a copyable chip; an empty filter result names
  the filter and offers "Clear filter" (`--empty-after-filter`); a load
  error shows the reason and Retry (`--load-error`); a live session shows
  `● live`, a Follow toggle and an "N new" pill (`--live-session`).
- **VIEW-34** The RAW LLM tab is disabled with its reason when the session
  has no traffic (CARD-7), never an empty view without explanation.

### 2.3 Desktop session viewer

- **VIEW-40** Header: "Desktop session", the status as a dot **and** a word
  (Active, Paused, Completed), the platform chip, the focused application;
  one header row ≤ 32 px.
- **VIEW-41** The screenshot keeps its aspect ratio, is never upscaled
  beyond 1:1 device pixels, letterboxes on the background, and opens full
  screen in the shared lightbox; highlighted bounding boxes use a token
  colour ≥ 3:1 against typical screenshots (a 2 px outline with a 1 px
  contrasting halo) and show their element name on hover.
- **VIEW-42** The accessibility tree is a tree with disclosure triangles,
  role icons (not emoji), names truncated with tooltips, keyboard
  navigation (arrows, Enter, Home/End) and selection synced with the
  screenshot's highlight.
- **VIEW-43** States: no screenshot (`--no-screenshot`) shows a quiet
  placeholder with the reason; completed shows the last screenshot and the
  end time; no tree says "No accessibility tree available" at ≥ 4.5:1
  (today `--text-muted`, 3.0:1).
- **VIEW-44** Narrow (< 640 px container): the tree stacks under the
  screenshot or becomes a toggle; the two panels never squeeze below
  240 px each.

## 3. Layout and density

- **VIEW-45** The three centre views share the column box exactly: their
  top edges sit under the question rows (TDP-AREQ22) and their bottom edges
  on the bottom row's top border; switching views moves nothing else
  (TDP-AREQ16, CARD-9).
- **VIEW-46** RAW LLM at 1280 (492 px) shows at least 12 list rows and a
  detail of at least 300 px height by default; the splitter position
  persists per user.
- **VIEW-47** RAW LLM column alignment: the toolbar's filter box aligns
  with the left and right sidebars' filter boxes (same top y ± 1 px, same
  height) at 1280, 1600 and 1920 (the `sidebars` group checks this across
  columns).
- **VIEW-48** The TUI pane has ≤ 8 px inner padding; the grid is never
  scaled to fill the padding.

## 4. Typography

- **VIEW-49** Terminal: 13 px mono, fixed (VIEW-2). RAW LLM: list rows
  12–13 px (mono for figures and ids, UI sans for model names and
  previews); column headers ≥ 11 px (today 10 px uppercase); detail body
  13–14 px prose and 12–13 px code; chips and badges ≥ 11 px (today 10 px
  thread and tool chips). Desktop viewer: 13–14 px UI. Nothing below 11 px
  in any of the three.
- **VIEW-50** Tabular numbers for every figure column and the footer.

## 5. Colour and contrast

- **VIEW-51** All text ≥ 4.5:1 in both themes; the lane rails, duration
  and cache bars, splitter grips, selected-row accent and focus rings
  ≥ 3:1; error and partial tints paired with glyphs or words (colour is not
  the only signal).
- **VIEW-52** Thread colours in the lane gutter come from one categorical
  token set (shared with the author colours of other operators where
  sensible), distinct under the colour-blind captures, `main` neutral.
- **VIEW-53** No hard-coded colours (`#0b0f14`, `bg-[#0b0f14]`,
  `text-amber-200`, the desktop viewer's `#00fff7` design-guideline cyan):
  tokens only.

## 6. Interaction states

- **VIEW-54** RAW LLM keyboard (LTV-AREQ6): `j`/`k`, `J`/`K`, `n`/`N`,
  Enter/Esc, `1`–`6`, `/`, `e`/`a`/`t`, `f`, `g`/`T`, `c`, `z`, listed in
  All shortcuts and as contextual hints in the status bar while the view
  is shown (TDP-AREQ21); a focused list row is visibly focused (2 px ring or
  accent ≥ 3:1), distinct from selected.
- **VIEW-55** Terminal keys go to the agent except the page's reserved
  chords (Ctrl+Shift+L, the leader); the status bar's contextual hints in
  TUI say so ("Keys go to the agent · Ctrl+Shift+L Links").
- **VIEW-56** Every button and chip: rest, hover, pressed, focus-visible,
  disabled, the shared states; targets ≥ 24 × 24 px.
- **VIEW-57** Motion: no list or detail animation beyond 150 ms fades; the
  live "N new" pill and Follow are static under reduced motion.

## 7. Themes

- **VIEW-58** RAW LLM and the desktop viewer pass §5 in dark and light,
  with the shell's one background. The TUI's light-theme look is a
  documented decision (a light ANSI palette, or a dark terminal panel
  inside the light shell framed as `--surface-inset`); either way VIEW-4
  and VIEW-5 hold.
- **VIEW-59** JSON and code colours in RAW LLM use the same syntax tokens
  as the diff viewer and the feed's code blocks in each theme.

## 8. Anti-patterns that fail the review

- A terminal pane that overflows its column, is scaled, blurred, or shows a
  seam between the grid and the letterbox.
- A hard-coded terminal background that is neither the page background nor
  a token; a black slab in the light theme with no frame or decision.
- A blinking cursor; any infinite animation on the page while the TUI is
  shown.
- Read-only or ended states with no words; a strip that covers the grid.
- RAW LLM with native selects, checkboxes or underlined text links as
  buttons; 10 px headers and chips; a filter box that does not look like
  the sidebars' filter boxes.
- A detail whose Turn tab is empty on the reference recordings.
- A list whose selected row differs from the others by hue alone; error
  rows marked by tint alone.
- Emoji or 4xl icons in empty states; a desktop viewer in the old neon
  cyan (`#00fff7`).

## 9. Review groups and captures

### `center-views` (the primary group for this brief)

At 900, 1280, 1600, 1920 × dark, light:

- TUI: `pages-taskdetails--recorded-codex-tui`,
  `pages-taskdetails--recorded-claude-code-tui`,
  `pages-taskdetails--recorded-feed-coverage-tui`,
  `pages-taskdetails--recorded-feed-runs-tui`,
  `pages-taskdetails--terminal-view`;
- RAW LLM: `pages-taskdetails--recorded-codex-raw-llm`,
  `pages-taskdetails--recorded-claude-code-raw-llm`,
  `pages-taskdetails--recorded-feed-coverage-raw-llm`,
  `pages-taskdetails--recorded-feed-runs-raw-llm`.

At their own story widths × dark, light:

- `components-llmtraffic-rawllmview--{narrow-550,wide-1100,codex-narrow-550,error-and-partial-rows,errors-only,empty-after-filter,large-body-500-kb,live-session,load-error,nothing-captured}`;
- `task-details-desktopsessionviewer--{active-session,completed,no-screenshot,with-accessibility-tree}`;
- related modals (also in `popups`):
  `task-details-llmrequestdetailmodal--{session-tied-request,auxiliary-request,high-tokens,long-summary,no-tool-calls}`.

### `instruction-card`

The TUI and RAW LLM captures above also serve the card's bottom row in its
collapsed form (CARD-4, CARD-9, CARD-25).

### `sidebars` and `shell`

RAW LLM at 1280/1600 with both sidebars, to check the filter-box alignment
across the three columns (VIEW-47) and the one background.

### Missing stories (needed for this brief)

- `pages-taskdetails--tui-letterbox` (session grid smaller than the pane)
  and `--tui-scroll` (grid larger than the pane), VIEW-3.
- `pages-taskdetails--tui-watch-only` (live session with Watch only on),
  `--tui-ended-recording`, `--tui-disconnected`, `--tui-connecting`,
  VIEW-8, VIEW-12.
- `pages-taskdetails--tui-link-hover` (play: hover a path, tooltip shown)
  and `--tui-links-list` (play: Ctrl+Shift+L), VIEW-9, VIEW-10.
- `pages-taskdetails--tui-seek-preview` (the terminal at a moment with
  Back to live), VIEW-11.
- `components-llmtraffic-rawllmview--turn-with-content` and
  `--conversation-tab`, `--request-tree`, `--response-events`,
  `--timing-tab`, `--diff-tab`, `--maximized` (play: press `1`–`6`, `z`),
  over a fixture that carries the parsed conversation, VIEW-25..31.
- `components-llmtraffic-rawllmview--overflow-menu-open` (play: click `⋮`),
  VIEW-21.
- `pages-taskdetails--raw-llm-unavailable` (the disabled RAW LLM segment
  with its reason), VIEW-34, CARD-7.
- `task-details-desktopsessionviewer--narrow` and `--lightbox-open`,
  VIEW-41, VIEW-44.

### Target and stop criteria

- **Target rating ≥ 8/10** for `center-views`.
- **Hard gates:** VIEW-1 (no overflow), VIEW-2 (fixed crisp font), VIEW-4
  (no hard-coded terminal background), VIEW-8 (read-only states in words),
  VIEW-21 (no native controls), VIEW-27 (a Turn tab with content on the
  reference set), VIEW-49 (nothing below 11 px).
- **Exit** when the rating is ≥ 8 with only minor or subjective notes and
  every state in §2 has a capture in both themes.
- **Escalate** to the operator after 4 rounds or when a fix would change a
  spec decision (the terminal's light-theme look, the RAW LLM column set,
  the narrow layout's stacking).
- Findings are fixed in `TerminalPanel.tsx` (its theme from tokens), the
  `llm-traffic/` components and the shared chip, tab, filter-box and popup
  tokens, and the whole group is re-captured.
