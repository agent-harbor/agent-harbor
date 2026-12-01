<!-- cspell:words cardless navs instructionscard keycaps Grotesk lightbox taskdetails llmtraffic rawllmview -->

# Spec audit: what the WebUI briefs require that the specs do not say

This is input for a spec update. The per-surface briefs in this directory are
the yardstick of the WebUI visual design iteration campaign (see
[README.md](README.md)); auditing them against the specs found requirements that
no spec states, and a few that a spec contradicts. Each item names the brief ids
that state it, what they require, which spec or section is silent or contradicts
it, and condensed proposed wording. Nothing here changes a spec yet; the
operator decides what is adopted.

Brief ids: FEED [activity-feed.md](activity-feed.md), CARD
[instruction-card.md](instruction-card.md), VIEW
[center-views.md](center-views.md), FB [feedback.md](feedback.md), HOME
[home.md](home.md), TDP [task-details.md](task-details.md), SET
[settings.md](settings.md), AUTH [auth.md](auth.md), ARENA
[arena-leaderboard.md](arena-leaderboard.md), PORT
[portal-and-admin.md](portal-and-admin.md), WUI
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md), TOP [top-bar.md](top-bar.md),
STAT [status-bar.md](status-bar.md), POP
[modals-and-popups.md](modals-and-popups.md), DASH [dashboard.md](dashboard.md),
RSB [right-sidebar.md](right-sidebar.md), LSB
[left-sidebar.md](left-sidebar.md), WSI [workspace-index.md](workspace-index.md).

## [WebUI-PRD.md](../../WebUI-PRD.md)

### Design principles and visual design

- **WUI-SH-1, WUI-SH-3, TOP-34.** **Requires:** the dashboard and secondary
  pages' Navbar match the shell top bar. **Spec:** § Dashboard Layout and
  TDP-AREQ18 cover only the three shell pages. **Proposed:** "Pages that render
  the app layout's Navbar (dashboard, Settings, Portal, Analytics) use the same
  44 px row, hamburger position, icon-button size and states as the shell top
  bar, without blur or wrapping."
- **WUI-HF-8.** **Requires:** one icon-button state set (rest secondary, hover
  fill + heading, pressed brand, focus ring, disabled muted) for every icon
  button. **Spec:** § Visual design iteration campaign ("Consistent icon
  actions") covers grouped buttons only. **Proposed:** "Every icon button uses
  the shared bar icon-button states (rest, hover, pressed, focus-visible,
  disabled); disabled is muted with no hover, never an opacity variant."
- **WUI (Design-System audit).** **Requires:** the themes are
  Theme-Dark-NeonCyan and Theme-Light-Figma. **Spec:** § Design Principles still
  says "Dark Theme: Catppuccin Mocha-inspired colors" — contradicts
  Theme-Dark-NeonCyan.md. **Proposed:** replace the line with links to the two
  theme files.

### WUI-AREQ2 and popups, dialogs, toasts

- **POP-11, POP-12, WUI criterion 8.** **Requires:** popup anchoring rules.
  **Spec:** WUI-AREQ2 covers the look only. **Proposed:** "Every popup is
  anchored 4 px from its trigger, aligned to the trigger's start (or end, for
  trailing triggers), flips when it would overflow, stays 8 px inside the
  viewport and is never clipped by a scrolling ancestor."
- **POP-8.** **Requires:** popup max heights (70 vh popovers, 60 vh completion
  lists, upward popups ≤ the room above). **Spec:** WUI-AREQ2 is silent.
  **Proposed:** add these limits.
- **POP-15..POP-17.** **Requires:** one keyboard contract per popup role (menu,
  listbox/combobox, dialog; non-modal panels not `aria-modal`). **Spec:** spread
  per component over TDP-AREQ5/8/20. **Proposed:** a new WUI-AREQ3 "Every popup
  obeys one keyboard contract by role".
- **POP-19..POP-24.** **Requires:** one modal frame, backdrop,
  header/body/footer, primary action token and motion. **Spec:** silent
  (Advanced Options Modal specifies content only). **Proposed:** a "Dialogs"
  subsection with these rules.
- **POP-27.** **Requires:** toasts never cover the top bar, use the popup
  surface with a status rail, and errors persist. **Spec:** § Toast
  Notifications for Errors — contradicts: "top-right corner, auto-dismiss after
  5 seconds" (errors included) and red/green/blue backgrounds. **Proposed:**
  "Toasts appear at the top right below the top bar (never over it); they use
  the popup surface with a status-coloured rail and icon; info and success
  dismiss after 5 s, errors stay until dismissed."
- **POP-30, POP-34, POP-35, POP #60.** **Requires:** a decision on
  `ExportDialog`, `ConversationSearch`, `SubSessionMenu` and
  `ToolConfigurationPanel`, which no route mounts. **Spec:** still references
  export (M19) and Ctrl+Shift+F conversation search. **Proposed:** mark them
  retired (Share → Download replaces export; top-bar and timeline search replace
  conversation search) or give each a place.

  **Done (2026-11-24):** `ExportDialog`, `ConversationSearch` and `SubSessionMenu` were removed as retired (Share → Download, the timeline search and top-bar search, the progress popup's Sessions view); `ToolConfigurationPanel` was removed as unreferenced, its ViewModel kept for the PRD's Tool Configuration.

### Home and sidebars (WHOME-AREQ1..9)

- **HOME-8.** **Requires:** intro and input as one unit, input centred until the
  first message. **Spec:** WHOME-AREQ1 says only "an empty chat column with the
  input box focused". **Proposed:** "On an empty conversation the input sits
  under the intro in the vertical centre band and docks to the column's bottom
  after the first message" (default; operator may revise).
- **LSB-2.** **Requires:** New Conversation reads as a button at rest (label ≥
  4.5:1, boundary ≥ 3:1). **Spec:** WHOME-AREQ2 specifies capitalization only.
  **Proposed:** "…heads the group as a full-width button, legible and outlined
  at rest."
- **LSB-8.** **Requires:** the visible group headings as built. **Spec:**
  WHOME-AREQ2 — contradicts the code: "Manager conversations" (code
  "Conversations"), "Active Branches" (code "Active branches"). **Proposed:**
  state the headings verbatim: "Conversations", "Active Branches", "History".
- **LSB-18.** **Requires:** settled conversations dimmed by colour at ≥ 4.5:1,
  not by opacity. **Spec:** WHOME-AREQ2 says "dimmed" only. **Proposed:** "…then
  the settled ones, in a muted text colour that keeps AA contrast, until
  hidden."
- **LSB-22.** **Requires:** History rows end with a short relative date
  (operator, 2026-11-21). **Spec:** WHOME-AREQ2 still lists "what History rows
  show" as ☐ Open. **Proposed:** "A History row is the usual row and ends with
  its last activity as a short relative date (`3d`, `2w`), the full time in its
  tooltip."
- **LSB-47.** **Requires:** tree keyboard navigation. **Spec:** WHOME-AREQ2 is
  silent. **Proposed:** "The tree is a keyboard-navigable tree view: arrows move
  and expand or collapse, Enter opens."
- **TDP-28, LSB-7, LSB-54.** **Requires:** one group/section heading style and
  one row rhythm across both sidebars. **Spec:** WHOME-AREQ2 and RS-AREQ19
  specify only the filter boxes' alignment. **Proposed (RS-AREQ19):** "The two
  sidebars share the header height, the filter box, the group heading style, the
  content inset and the separator token."
- **DASH-32.** **Requires:** the sidebar's card breakpoint the code uses.
  **Spec:** WHOME-AREQ3 — contradicts: "default 480 px" vs 600 px in code
  (`CARD_MIN_WIDTH`, container queries 600/900/1200). **Proposed:** "past a
  breakpoint (default 600 px of the sidebar's width; two columns from about 640,
  three from about 960, four from about 1280 px)".
- **DASH-33.** **Requires:** one card family in the maximized sidebar's grid.
  **Spec:** WHOME-AREQ3 is silent. **Proposed:** "Conversation, branch and
  History cards use the session card's frame, padding and title style, headed by
  the row's pie, title and sub-session count (WHOME-AREQ8)."
- **TDP-17, TDP-18.** **Requires:** default column proportions per viewport and
  minimum region widths (today left 288 px fixed, rest split equally; at 900 the
  right tab bar wraps, at 1280 the card's indicator group disappears). **Spec:**
  no spec states them (WHOME-AREQ3 or TDP-AREQ10 would). **Proposed:**
  "Defaults: left 288 px; centre ≥ 560 px at ≥ 1280 px; below 1100 px the right
  sidebar starts collapsed; minimums left 240, centre 360, right 320 px; a
  region below its minimum collapses to its toggle" (defaults; operator may
  revise).
- **RSB-45, TDP-40.** **Requires:** keyboard-resizable gutters with a ≥ 8 px hit
  area and a visible focus state. **Spec:** WHOME-AREQ3 covers the toggles, not
  the handles. **Proposed:** "Each sidebar's resize handle is a focusable
  separator (arrows resize, Enter toggles full width) with a pointer target at
  least 8 px wide."
- **RSB-46, LSB-32.** **Requires:** maximize animation ≤ 150 ms and none under
  reduced motion (see also WUI-HF-11/12 under Design-System.md). **Spec:**
  WHOME-AREQ3 is silent. **Proposed:** "…animate the width fast (at most 150
  ms), and not at all under `prefers-reduced-motion: reduce`."
- **HOME-9.** **Requires:** a recognizable settings icon. **Spec:** WHOME-AREQ4
  says "a settings icon"; the control is a `≡` glyph. **Proposed:** "a sliders
  icon with the tooltip 'Advanced launch options'".
- **POP-29.** **Requires:** Send to as the Advanced Launch dialog's first
  section. **Spec:** WHOME-AREQ4 adds Send to without a position. **Proposed:**
  "Send to is the dialog's first section."
- **HOME-19.** **Requires:** a placement for the routing outcome ("Sent to the
  Manager · Send to web chat instead"). **Spec:** WHOME-AREQ5 specifies it
  without wording or placement (not built, no story). **Proposed:** "a one-line
  system note under the first message".
- **LSB-14, LSB-15.** **Requires:** the pie (10 px ring) and count (16 px pill)
  keep their visuals but get ≥ 24 × 24 px hit areas; expanded and collapsed
  counts look different. **Spec:** WHOME-AREQ8 is silent. **Proposed:** "The pie
  and the count are buttons with a pointer target of at least 24 × 24 px around
  their small visuals. The count shows whether its sub-tree is open (default:
  outlined when open, filled when collapsed)."
- **TOP-25, RSB-7, LSB-4.** **Requires:** search and filter boxes recognizable
  as inputs (boundary ≥ 3:1 or a perceptible fill plus a search glyph; today
  ~1.05–1.08:1). **Spec:** WHOME-AREQ9 asks only for a background "close to the
  interface's blue". **Proposed:** "…a shade close to the page background, with
  a boundary of at least 3:1 against the sidebar (WCAG 1.4.11) so the box reads
  as an input."
- **TDP-21, LSB-53.** **Requires:** the two sidebars' filter boxes share top
  edge, height and styling (today they differ by 1–2 px). **Spec:** WHOME-AREQ9
  and RS-AREQ19 say "same vertical position" only. **Proposed:** "…at the same
  vertical position, with the same height and styling."

### Left column and Session Graph

- **LSB-20.** **Requires:** a selected-row cue ≥ 3:1, distinct from hover.
  **Spec:** § Task Details Page, Left Column ("Selected State") says
  "highlighted with brand accent" without a strength. **Proposed:**
  "…highlighted with a brand accent bar on its left edge and a stepped
  background, distinct from hover."
- **LSB-37.** **Requires:** no Session Graph text below 10 px and the current
  session marked by more than colour. **Spec:** § Session Graph as History
  Navigator specifies the cyan accent, tint and "viewing" label (the code
  reduces them to a 3 px bar and 7–8 px labels) but no size floor. **Proposed:**
  add "no label below 10 px".

### Task Details Page: activity feed and Hero Card

- **FEED-74.** **Requires:** one background, rows grouped by spacing and author
  cues. **Spec:** § Activity Card Types ("alternating subtle background tints")
  — contradicts TDP-AREQ23 (one background, subtle borders). **Proposed:** "Rows
  are separated by spacing and author cues; alternating tints, if used, are ≤ 4
  % luminance and never the only grouping cue."
- **FEED-20.** **Requires:** row forms (verb + subject per AFP-AREQ5). **Spec:**
  § Activity Card Types still names carded labels ("YOU WROTE", "RAN", "PLAN",
  "DELETED", "TASK COMPLETED") — contradicts the cardless feed and AFP-AREQ5.
  **Proposed:** amend the list to row forms.
- **FEED-23, FEED-24.** **Requires:** output size on the result line and Inspect
  as a row action, not a permanent row. **Spec:** § RAN Card — contradicts:
  "inspect button showing total bytes and line count" (built as its own 24 px
  row). **Proposed:** "The size (`62 B · 2 lines`) is muted text on the result
  line; Inspect (the full-output modal) is a row action."
- **FEED-38, DASH-43.** **Requires:** the Hero Card's accent from a token, and
  its elapsed time and Stop visible without hover. **Spec:** § Hero Card —
  contradicts the token rule with `border-l-2 border-l-cyan-400`; silent on
  hover. **Proposed:** "a ≤ 2 px left accent in the running-state token"; "The
  running action's elapsed time and Stop are always visible, not only on hover."
- **VIEW-8, VIEW-12.** **Requires:** one set of read-only, ended, connecting and
  disconnected states for the TUI view. **Spec:** partly in the terminal bridge
  section and `TerminalPanel` code; no spec lists them together. **Proposed:**
  "Each read-only or connection state shows one strip at the top of the pane
  with the reason in words and the action, pushing the grid down."

### Task Details Page: Instructions Card

- **CARD-32.** **Requires:** no floating "Waiting for server confirmation…" /
  "Submitted successfully" pills. **Spec:** § Optimistic UI for Draft Auto-Save
  and § User Instructions Card describe the feed-side state only. **Proposed:**
  "Submission feedback is the optimistic message in the feed; the card shows
  only a failure, with Retry."
- **CARD-46.** **Requires:** composer text at the feed's prose size (14 px;
  today 11 px mono). **Spec:** § Instructions Card is silent. **Proposed:** "The
  composer's text uses the font and size of the feed's user messages."

### Task Details Page: right column (diffs)

- **RSB-29, RSB-31, RSB-33.** **Requires:** file status and added/removed lines
  marked by glyph or letter as well as colour. **Spec:** Diff Display and File
  List Popup say "status dots". **Proposed:** "File List Popup: changed files
  with a status marker (letter and colour)…; Diff Display: a +/− marker column
  beside the line numbers."
- **RSB-33.** **Requires:** old and new line numbers at ≥ 480 px. **Spec:**
  "GitHub-style line numbers" without saying one or two gutters (code shows
  one). **Proposed:** "Line Numbers: two gutters (old and new) where the column
  is at least 480 px wide; one below (the new; the old for deletions)."
- **RSB-36.** **Requires:** long lines scroll per hunk with a sticky gutter; no
  page horizontal scroll. **Spec:** Diff Display is silent. **Proposed:** "Long
  lines scroll horizontally within their hunk; the line numbers stay visible."
- **RSB-38.** **Requires:** two diffs abreast from a 1152 px container (1280
  with the list pinned), as built. **Spec:** says only "Unified Diff View: all
  modified files displayed sequentially". **Proposed:** "When the column is wide
  (maximized), files go two abreast; each column keeps at least 80 code
  columns."
- **RSB §9.** **Requires:** a place for `CodeReviewPanel`, `MemoryBrowser` and
  `SemanticSearchPanel` (story-only today). **Spec:** silent. **Proposed:**
  state their placement or mark them retired.

  **Done (2026-11-24):** all three were removed (review findings are the changes sidebar's; no spec places the other two).

### Human Feedback System

- **FB-20, FB-21.** **Requires:** what remains in the feed after a question is
  answered or withdrawn. **Spec:** § Human Feedback System still describes a
  pending "FEEDBACK REQUEST" card — contradicts TDP-AREQ22, which superseded it;
  TDP-AREQ22 is silent on answered rows. **Proposed (TDP-AREQ22):** "An answered
  question leaves one feed row authored by the user: the title and the answer
  (choice label, text, Approved/Rejected, Acknowledged, or a one-line summary of
  a custom form's JSON). A withdrawn or expired question leaves a one-line
  system row." Retire the PRD's pending card text.
- **FB-24.** **Requires:** one question accent (amber) on all surfaces and a
  decision on the legacy `FeedbackRequestCard`, `FeedbackBadge` and
  `FeedbackInbox`. **Spec:** the session card's "Needs Follow-up" badge in
  `bg-brand-light`/cyan — contradicts the amber questions. **Proposed:** amber
  everywhere; mark the retired components.

  **Done (2026-11-24):** `FeedbackRequestCard`, the task-details `FeedbackBadge` and `FeedbackInbox` were removed (question rows and the status bar's inbox replace them).

### Dashboard

- **DASH-13.** **Requires:** the progress bar opens the Task Progress Viewer
  anchored below it. **Spec:** § Task Feed Cards says only "opens
  TaskProgressViewer". **Proposed:** "…anchored below the bar like the pie's
  popup (TDP-AREQ19), never a modal".
- **DASH-24.** **Requires:** keyboard selection in `--border-active` only, no
  hard-coded glow. **Spec:** § Task Feed Cards ("blue border ONLY when selected
  via keyboard"). **Proposed:** "The keyboard-selected card has a 2 px ring in
  --border-active; no glow in the light theme."
- **DASH-61.** **Requires:** ←/→ across grid columns. **Spec:** § Task Feed
  Cards names only ↑↓. **Proposed:** "↑↓ move by row order, ←→ move across the
  grid's columns."
- **DASH-12, DASH-57.** **Requires:** phase colours distinct from the input
  states. **Spec:** § Phase-Specific Content and § Task Feed Cards are silent.
  **Proposed:** "Phase badges and panel titles use colours distinct from the
  input states: amber and cyan are reserved for blocked and feedback." (See the
  accent-role item under Design-System.md.)
- **DASH-8.** **Requires:** a filtered-to-nothing state distinct from the empty
  state. **Spec:** § Filter Bar is silent. **Proposed:** "No sessions match
  these filters" with Clear filters.

### Empty states, errors and other pages

- **HOME-23..HOME-27, DASH-27..DASH-29.** **Requires:** loading, empty, error,
  not-found, mock and deployment-note states for home and the dashboard.
  **Spec:** § Empty States and Errors is two generic lines ("helpful guidance").
  **Proposed:** "A load error names what failed in a sentence, keeps the
  technical detail secondary, offers Retry, keeps the last good list, and never
  shows an empty state for data it could not read; loading shows skeletons in
  the final shape; the empty state names the first action; a missing
  conversation shows a heading, a sentence and New Conversation."
- **ARENA-5.** **Requires:** arena answers as rendered markdown at a 60–75 ch
  measure. **Spec:** § Chat/Research Arena page is silent. **Proposed:** "Each
  response pane renders the model's markdown with the app's code-block style;
  panes cap at ~75 ch and stack below ~1024 px of content."
- **ARENA-8.** **Requires:** the winner marked after the reveal, with the model
  mark. **Spec:** § Reveal panel is silent. **Proposed:** "After the vote each
  pane shows the model mark and name, provider and signed ELO delta with an
  arrow; the preferred pane is outlined."
- **ARENA-29.** **Requires:** leaderboard loading and error states. **Spec:** §
  Leaderboard pages is silent. **Proposed:** "Loading shows skeleton rows; an
  error shows a banner with Retry; the filters stay."
- **VIEW-40..VIEW-44.** **Requires:** a WebUI host for the desktop
  (computer-use) session viewer, used by no page today. **Spec:** silent.
  **Proposed:** name its host (a centre view for computer-use sessions, or a
  sidebar tab).
  **Done (2026-11-24):** retired; the story-only viewer and its ViewModel were removed.
- **TOP-36.** **Requires:** no upper-right account menu (`AccountMenu`,
  `NotificationPanel`, `GlobalSearchPanel` are not mounted). **Spec:** § Account
  Menu ("appears in the upper-right corner of the header") — contradicts the
  Header model, which has no such slot. **Proposed:** "The account menu's
  entries are in the hamburger menu (TDP-AREQ8); there is no upper-right account
  menu", or give it a slot.
  **Done (2026-11-24):** `NotificationPanel` and `GlobalSearchPanel` were removed; `AccountMenu` was removed on 2026-11-26 (no route mounted it); its entries are to be built into the hamburger menu (TOP-36).
- **TOP-21.** **Requires:** the Manager chevron a ≥ 24 px target, its popover
  without a coloured border. **Spec:** § Keyboard Shortcuts Footer (Ctrl+M
  popup) is silent. **Proposed:** "The Manager chevron is a ≥ 24 px target; its
  popover uses the shared popup surface."
- **SET-75, SET-76.** **Requires:** the executor summary in the top bar (trigger
  text, popup rows per OS and server). **Spec:** silent here and in
  Self-Hosted-Fleet.md. **Proposed:** "The navbar's executor summary shows
  available/total executors with a status glyph and opens a popup with per-OS
  and per-server counts."

### Settings page

- **SET-50..SET-58.** **Requires:** the Settings page as a whole (eight tabs,
  order, contents, deep-linkable tab). **Spec:** no Settings section, only
  scattered mentions. **Proposed:** "### Settings page (`/settings`): one tabbed
  page: General (theme incl. System, default IDE, activity lines), Voice,
  Keyboard Shortcuts, Agent Settings, Active Agents, Extras (default Extras +
  default editors), Telemetry (exporter health, test export), Public Badge. The
  selected tab is in the URL (`?tab=<id>`)."
- **SET-22.** **Requires:** every preference declares a save model (today
  General and Agent Settings persist nothing). **Spec:** silent. **Proposed:**
  "Every Settings control persists its value through the REST preferences API.
  Controls that apply immediately show 'Saved' for 2 s after the server accepts
  and revert with an inline error when it refuses; multi-field forms have one
  Save button, disabled until dirty, and ask before discarding unsaved edits."
- **SET-51.** **Requires:** Theme offers System and applies immediately.
  **Spec:** silent here and in Design-System.md. **Proposed:** "Theme: Dark,
  Light, or System (follows `prefers-color-scheme`); the choice applies at once
  and is kept per browser."
- **SET-53.** **Requires:** one key cap per key with platform modifiers;
  customizability stated. **Spec:** Keyboard shortcuts is silent. **Proposed:**
  "The tab lists every global shortcut from the shortcut registry, one key cap
  per key with the platform's modifier (⌘ on macOS, Ctrl elsewhere), read-only
  until customization is specified."
- **SET-55.** **Requires:** Active Agents toggles persist and drive the draft
  card's agent list. **Spec:** silent. **Proposed:** "Active Agents lists the
  configured agents with their default model and a switch; a disabled agent is
  hidden from the model picker and the launch dialog."

### Sign-in gate and portal

- **AUTH-1, AUTH-34.** **Requires:** every auth-step page uses SignInShell (the
  device page does not; invite and verify-email are not mentioned). **Spec:**
  WSIGN-AREQ2 names only some pages. **Proposed:** "Every auth-step page
  (password, passkey, device, invitation accept, email verification, reset
  password) uses SignInShell."
- **AUTH-22.** **Requires:** the both-factors passkey step says "Step 2 of 2".
  **Spec:** WSIGN-AREQ2 is silent. **Proposed:** "In password+passkey mode the
  passkey step says it is the second of two steps."
- **AUTH-63, AUTH-64.** **Requires:** a Forbidden (403) page and a "Not
  available on this server" page. **Spec:** § Sign-in gate specifies only 401
  (also Self-Hosted-Fleet M14). **Proposed:** "A signed-in user without the role
  for an area sees a page naming the area, who can grant access, and a link
  home; a non-hosted server shows 'Not available on this server' with a link
  home. Neither renders a blank page or raw JSON."
- **PORT-4.** Superseded (2026-11-24): the portal and admin areas render in
  the app frame with a horizontally scrolling section tab row, so there is no
  left nav to collapse into a drawer.

## [WebUI-Task-Details-Page.md](../../WebUI-Task-Details-Page.md)

### Header model and top bar (TDP-AREQ8, 9, 18, 19)

- **WUI (anchor).** **Requires:** working links to the Header model. **Spec:**
  the heading is now "Header model (shared by TDP-AREQ2, 5, 6, 8, 9, 18)", which
  breaks `#header-model-shared-by-tdp-areq2-5-6-8-9` links in other specs.
  **Proposed:** add `<a id="header-model-shared-by-tdp-areq2-5-6-8-9"></a>`
  above the heading.
- **HOME-3.** **Requires:** Share on the home and conversation pages, or not.
  **Spec:** the Header model marks Share "every page"; the home top bar has
  none. **Proposed:** the implementation adds it, or "Shown on" becomes "a
  branch or a session" (operator decides).
- **HOME-4, HOME-5, HOME-6.** **Requires:** the conversation page's own top-bar
  items (origin chip, live fork link, Settle/Reopen). **Spec:** absent from the
  Header model's slot table. **Proposed:** add a slot "conversation actions
  (Settle/Reopen) and the origin chip, Manager conversation pages only" after
  the title.
- **TOP-1.** **Requires:** a 54 px bar (10 px edge + 44 px row) on every page.
  **Spec:** TDP-AREQ18 and the Header model give no height. **Proposed:** "The
  top bar is one 44 px row under a 10 px top edge (the strip's room), the same
  on every page of the shell."
- **TOP-4, TOP-22.** **Requires:** bar icon buttons 28 px with 16 px glyphs,
  crumb buttons 24 px with 14 px glyphs. **Spec:** TDP-AREQ18 says only "the
  same size, shape and hover style". **Proposed:** add the two sizes.
- **TOP-18.** **Requires:** the title is not a dropdown. **Spec:** TDP-AREQ18
  states it as a default ("operator may revise") but the title still opens the
  SessionGraph dropdown. **Proposed:** state the check ("the title has no
  `aria-haspopup`") and whether `SessionBreadcrumbs`' dropdown is retired.
- **TOP-14.** **Requires:** the [Milestones | Sessions] switch as a segmented
  control with ≥ 24 px segments and 12 px text. **Spec:** TDP-AREQ19 is silent.
  **Proposed:** add.
- **TOP-37..TOP-40.** **Requires:** per-width visibility of the bar's slots (<
  640, 900, 1280, 1600+). **Spec:** TDP-AREQ9 tests non-overlap but gives no
  drop order. **Proposed:** "Below 640 px the workspace name collapses to its
  icon and Open in IDE folds into Share; the title keeps at least 120 px at 900
  px."

### Timeline strip and seek (TDP-AREQ7, TDP-AREQ15)

- **TOP-29, TOP-30.** **Requires:** the strip drawn 1–2 px at rest. **Spec:**
  TDP-AREQ7 Design — contradicts: "6 px strip". **Proposed:** "drawn 1–2 px at
  rest, up to 4 px on hover, in a 10 px edge with a ≥ 16 px hit area".
- **TOP-29.** **Requires:** the live "now" marker never animates infinitely
  (the brief asks for a static marker). **Spec:** TDP-AREQ15 covers infinite
  animation only "while the terminal is shown", and
  [PLB-AREQ9](../../WebUI-Task-Page-Load-Budget.md#plb-areq9-no-infinite-animation-runs-on-an-idle-page)
  already caps `.animate-pulse`/`.animate-ping` at three cycles, so a pulse of
  up to three cycles is allowed by the spec: the brief is **stricter** than
  the spec. **Proposed:** either keep PLB-AREQ9's three-cycle pulse for the
  marker (align the brief), or amend TDP-AREQ7: "The strip's live marker is
  static (a filled dot), on every view." Operator to decide.
- **TOP-31.** **Requires:** the strip popup opens downward, 256 px wide.
  **Spec:** TDP-AREQ7 says "anchored at the pointer" only. **Proposed:** add
  direction and width.
- **VIEW-11.** **Requires:** the seek preview's pill and "Back to live" not over
  the grid's first row. **Spec:** TDP-AREQ7 describes behaviour only.
  **Proposed:** state their placement.
- **FEED-48.** **Requires:** a row selected from elsewhere (`?at=`, LLM's
  GUI button, the strip) outlined distinctly from focus, for a stated time.
  **Spec:** TDP-AREQ7 and LTV-AREQ7 are silent. **Proposed:** "The row a link or
  another view lands on is marked with the seek outline (not the focus ring)
  until the next interaction or for 3 s."
- **VIEW-7.** **Requires:** a focus cue on the terminal pane (keys go to the
  agent). **Spec:** TDP-AREQ4 and TDP-AREQ11 are silent. **Proposed:** add.

### Questions (TDP-AREQ17, TDP-AREQ22)

- **FB-8, HOME-21.** **Requires:** questions on the home / Manager conversation
  page. **Spec:** in WebUI-PRD.md § Feedback Request UI but not in
  WHOME-AREQ1..9 or TDP-AREQ17 (`HomePageView` has no strip). **Proposed
  (TDP-AREQ17):** "The question strip of TDP-AREQ22 sits at the top of the
  conversation's centre column, as on a session's page."
- **FB-10.** **Requires:** action labels as verbs (the UI shows "Acknowledged";
  Agent-Feedback.md says "Acknowledge"). **Spec:** TDP-AREQ22 is silent.
  **Proposed:** "Action labels are verbs: Submit, Approve, Reject, Acknowledge."
- **FB-23.** **Requires:** no user-facing "feedback" wording (the status bar
  says "Feedback requested"). **Spec:** TDP-AREQ21/22 are silent. **Proposed:**
  "No user-facing text says 'feedback'; the status bar and inbox say 'Question
  from <asker>'."
- **FB-28.** **Requires:** the open form's actions stay visible. **Spec:**
  TDP-AREQ22 is silent. **Proposed:** "When the open form scrolls, its actions
  stay visible at its bottom edge."
- **FB-30.** **Requires:** at narrow centre widths the asker shrinks before the
  title. **Spec:** TDP-AREQ22 is silent. **Proposed:** add.

### Activity feed (TDP-AREQ23, 25)

- **FEED-10..FEED-14.** **Requires:** the model as an avatar-like mark at the
  event's top-right that adds 0 px, shown on the first event of an author run
  and on a model change; no row whose only content is the model name. **Spec:**
  TDP-AREQ23 ("each operator and agent message starts with a leading avatar";
  "the logo of its model's family") and WebUI-PRD.md § Activity Card Types ("a
  leading sender avatar and name") — contradicts. **Proposed (TDP-AREQ23
  amendment, operator 2026-11-21):** "**Model mark.** The model is not a row or
  a name of its own: it is an avatar-like mark (the model family glyph, 16–20
  px) at the event's top-right, inside the first line's box, on the first event
  of a run by the same author and model and whenever the model changes; its
  tooltip gives the friendly name, provider and full id. Human authors show a
  person mark in the same place."
- **FEED-11, CARD-12.** **Requires:** one provider glyph set (Anthropic, OpenAI,
  Google, xAI, Meta, Mistral, DeepSeek, Qwen) with a neutral monogram fallback,
  also used by the card's model chip (no such assets exist in
  `webui/*/src/assets/icons`). **Spec:** TDP-AREQ23, the model names note under
  TDP-AREQ24 and TDP-AREQ24's chip are silent. **Proposed:** "The marks come
  from one glyph set keyed by the model family of the shared name mapping, with
  a neutral monogram for an unknown family; one optical size and stroke, legible
  at 16 px in both themes; the model chip carries the same mark."
- **FEED-11, VIEW-22 (provider logos).** **Requires:** a provider/model mark
  that works whether or not brand artwork is allowed. **Spec:** TDP-AREQ23
  asks for "the logo of its model's family", while
  [Account-Limits-Dashboard.md § WebUI dashboard](../../Account-Limits-Dashboard.md#webui-dashboard)
  (AL44) forbids "a provider's logo or other brand artwork" and uses monogram
  badges — the two specs contradict each other. **Proposed:** decide logos vs
  glyphs/monograms once for every surface (open question for the operator);
  until then the feed's model mark is designed with two interchangeable
  variants, a plain glyph/monogram (default, AL44-safe) and a logo slot
  ([activity-feed-gui.md](activity-feed-gui.md) FST-7).
- **FEED-1..FEED-9.** **Requires:** author roles with colour coding, always
  paired with a non-colour cue, distinct from status hues. **Spec:** TDP-AREQ23
  and [Multi-Participant-Sessions.md](../../Multi-Participant-Sessions.md) have
  no colour rule. **Proposed:** "**Authors.** Every feed row belongs to one
  author role: you, another operator, the agent, a sub-agent, or the system.
  Each role has an author colour token (both themes), never a status hue, always
  paired with a label, mark or rail. Other operators get a stable colour from a
  hash of their account id over ≥ 8 hues; two operators of one session never
  share a hue while one is free."
- **FEED-58..FEED-62.** **Requires:** vertical economy budgets. **Spec:**
  TDP-AREQ23 and Activity-Feed-Presentation.md are silent. **Proposed
  (TDP-AREQ23 amendment):** "**Vertical economy.** A one-line event takes ≤ 28
  px at 1280; an agent message adds no row over its text; the three reference
  recordings at default verbosity are at most 65 % of their 2026-11-21 heights
  (3148, 3850, 1580 px)."
- **FEED-63.** **Requires:** feed prose at a 45–75 ch measure. **Spec:**
  TDP-AREQ23 is silent (only the new WebUI-Design-Brief.md has the rule).
  **Proposed:** "Prose rows are set at 45–75 characters per line; code, commands
  and diffs may take the full column."
- **FEED-55..FEED-57.** **Requires:** the feed's empty, loading and load-error
  states. **Spec:** TDP-AREQ23 and WebUI-PRD.md § Task Details Page are silent.
  **Proposed:** "Empty: one quiet line with the session's state. Loading:
  skeleton rows in the feed's row form. Error: an inline banner with the reason
  and Retry."
- **FEED-53, FEED-54.** **Requires:** the list of sticky elements in the feed
  column (question rows, Jump to latest, the card) and nothing else sticky.
  **Spec:** TDP-AREQ22/23/25 are silent. **Proposed:** add the list.

### Instructions Card (TDP-AREQ3, TDP-AREQ24)

- **CARD-10, CARD-14.** **Requires:** at least `[ model | spend ◔ ]` visible at
  1280 with both sidebars open, and one consistent drop order. **Spec:**
  TDP-AREQ24 — contradicts the code and the brief: it drops halts below 680 px
  and the group below 540 px (the 492 px card at 1280 loses the group); the code
  drops changes < 960, halts < 740, rate < 600, group < 540, and at 1920 the
  group overlaps Attach and Record. **Proposed:** "The row fits at least `[
model | spend ◔ ]` from a 440 px card"; state the order only (changes, halts,
  rate, group) and "never wraps, clips or overlaps", thresholds as defaults
  measured by the Playwright test.
- **CARD-8.** **Requires:** the verbosity control in the row inventory.
  **Spec:** TDP-AREQ24 omits it (AFP-AREQ4 allows "the view switch's row").
  **Proposed:** "In GUI the view switch is followed by the verbosity knob
  (AFP-AREQ4), which moves into a menu before the indicator group is dropped."
- **CARD-3.** **Requires:** a height budget at rest (≤ 104 px; today 123 px) and
  growth to 40 % of the viewport. **Spec:** TDP-AREQ24 and WebUI-PRD.md §
  Instructions Card are silent. **Proposed:** add both numbers.
- **CARD-15, POP-40.** **Requires:** a clear rule per chip. **Spec:** TDP-AREQ24
  says "Every popup and the dialog are anchored to their chip", but halts
  navigates to Analytics, changes opens the Snapshot Browser modal, and the
  model dialog is a fixed `aria-modal` dialog. **Proposed:** "Halts prevented
  opens the session's analytics; changes recorded opens the recorded-changes
  browser; each chip's tooltip says which"; decide anchored panel vs centred
  modal for the model dialog.
- **CARD-7.** **Requires:** LLM disabled with its reason (never hidden) when
  the session has no traffic. **Spec:** TDP-AREQ24 is silent
  (LLM-Traffic-Sources.md gives the reasons). **Proposed:** state the view
  switch's behaviour.
- **CARD-23.** **Requires:** Go becomes Stop while the agent works
  (danger/neutral style, not brand primary) with a stated label size. **Spec:**
  TDP-AREQ24 is silent; WebUI-PRD.md § Task Entry Card says only "GO/STOP".
  **Proposed:** add.
- **CARD-34, CARD-35.** **Requires:** disabled (session ended, view only) and
  blocked (agent waits on a question) states, each with a visible reason.
  **Spec:** TDP-AREQ24 and WebUI-PRD.md § Instructions Card are silent.
  **Proposed:** add both states.
- **CARD-39.** **Requires:** reference stories that show the page's bottom row.
  **Spec:** TDP-AREQ3 makes Storybook the reference, but the standalone
  InstructionsCard stories render the older card (ModelsDropdown, percentage
  ring). **Proposed:** point the reference at the page's bottom row or new
  `task-details-instructionscard--page-bottom-row-*` stories.

### Status bar (TDP-AREQ21)

- **STAT-3.** **Requires:** the status bar carries none of the session handle
  chip, upgrade badges, inline InboxItemStrip or session `<select>` (portaled in
  from 1536 px today). **Spec:** "Not in it" omits the warmth/explanation strip.
  **Proposed:** add "the session handle, the upgrade state, the inbox item's
  warmth and explanation (they are in the strip under the header,
  Inbox-Prioritization.md § Navigation)".
- **STAT-5, STAT-29.** **Requires:** keys mono 600, labels in the UI sans.
  **Spec:** TDP-AREQ21 gives only the 12 px base size; WebUI-PRD.md § Keyboard
  Shortcuts Footer ("Monospace text") contradicts. **Proposed:** "Keys in
  monospace, labels in the UI font, both 12 px."
- **STAT-6, STAT-7, STAT-27.** **Requires:** hint hit areas ≥ 24 px tall, one
  disabled style for every hint (not `opacity-40` for one, `text-muted` for
  others), the bell aligned with the left sidebar toggle. **Spec:** silent.
  **Proposed:** "A disabled hint is muted, legible, without hover; every hint
  uses the same disabled style." "The status bar's side padding equals the top
  bar's."
- **STAT-9.** **Requires:** the bell's count ≥ 11 px, inside the button's box.
  **Spec:** says only "never overlaps a neighbour". **Proposed:** add the size.
- **STAT-19, STAT-20.** **Requires:** the All shortcuts panel anchored above its
  hint, 352 px, keycaps, grouped. **Spec:** says only "opens the list of every
  shortcut". **Proposed:** add.
- **STAT-36.** **Requires (optional):** a brief pressed flash on a hint when its
  key is used. **Spec:** silent. **Proposed:** operator decision.

## [Activity-Feed-Presentation.md](../../Activity-Feed-Presentation.md)

- **FEED-21.** **Requires:** the thought stub's expand hint on the same line.
  **Spec:** AFP-AREQ5 says "thinking as a one-line stub"; the implementation
  adds a result line and a show-all line. **Proposed (AFP-AREQ5 Adopted):** "a
  one-line stub whose expand hint (`+N lines`) is on the same line".
- **FEED-23.** **Requires:** one row grammar per kind. **Spec:** silent (a
  command renders as a RanCard box and as a compact `● Bash(…)` row in the same
  feed). **Proposed (new AFP rule):** "Each event kind has one row form per
  verbosity level; the same kind never renders in two forms in one feed."
- **FEED-44.** **Requires:** the verbosity control is not a native `<select>`.
  **Spec:** AFP-AREQ4 is silent on its form. **Proposed:** "The knob is a
  compact menu button or segmented control in the WebUI's own style showing the
  level's name."

## [Agent-Feedback.md](../../Agent-Feedback.md)

- **FEED-33.** **Requires:** open requests (questions, approvals,
  sudo/domain/login requests, budget pauses) are the most prominent feed row,
  labelled like the question rows ("Question", "Approval needed"). **Spec:** §
  WebUI presentation and TDP-AREQ22 cover only the top rows. **Proposed:** "An
  open request inline in the feed uses the label and warning hue of its question
  row (TDP-AREQ22) and collapses to `Answered: <choice>` once answered."
- **FB-15.** **Requires:** form states for submitting, and for withdrawn or
  expired while open. **Spec:** § WebUI presentation is silent. **Proposed:**
  "While an answer is in flight the form's controls are read-only and its action
  shows progress; a request withdrawn or expired while open says so in the form,
  keeps the user's input for copying, and offers Close."
- **FB-38, FB-44, FB-55.** **Requires:** question accent tokens and a themed
  `custom_form` frame (no white frame in dark, no dark form in light). **Spec:**
  § The feedback kit says the kit switches themes, not the frame. **Proposed:**
  "The form and the frame follow the page's theme; the frame's background is the
  kit's surface for that theme before the content loads."

## [Task-Details-Review-Sidebar.md](../../Task-Details-Review-Sidebar.md)

- **RSB-3.** **Requires:** the tab bar never wraps (at 900 the sidebar is
  ~220–260 px). **Spec:** RS-AREQ19 requires one row at the default width only.
  **Proposed:** "At every width the tab bar is one row; where the five titles do
  not fit, the tabs show short titles (Reqs, Specs, Impl., Tests, Code) whose
  full titles are their tooltips and accessible names (default; operator may
  revise)."
- **RSB-16.** **Requires:** inline AREQ edit saves on Enter, Shift+Enter inserts
  a line break, as built. **Spec:** RS-AREQ11 — contradicts: "saved on blur or
  Ctrl/⌘+Enter". **Proposed:** "saved on blur or Enter (Shift+Enter inserts a
  line break), Escape reverts", or change the code (operator decides).
- **RSB-17.** **Requires:** AREQ actions show a busy label and an in-card error;
  Reject's reason resolved. **Spec:** RS-AREQ11 is silent on busy/error; it says
  Reject "takes an optional reason" but the card's Reject is one click.
  **Proposed:** "While an action runs its buttons are disabled and the clicked
  one names the action in progress; a failure is one line inside the card." Add
  a reason popover (one-line input, Reject / Cancel), or amend to "Reject is one
  click; a reason can be sent as a Comment".
- **RSB-19.** **Requires:** agent-added AREQs (FM-AREQ50) carry an `agent-added`
  badge. **Spec:** RS-AREQ9 says "with their own badge" without naming it.
  **Proposed:** "…follow them, each with an `agent-added` badge."
- **RSB-50, RSB-51.** **Requires:** a skeleton while loading and a failed
  refresh that keeps the data with Retry. **Spec:** no loading/error states
  (TDP-AREQ12 covers only the sessions sidebar). **Proposed (new RS-AREQ):**
  "The changes sidebar never silently empties: a failed read keeps the last good
  data and shows a one-line notice with Retry; before the first read each tab
  shows a skeleton of its content."

## [WebUI-Task-Page-Load-Budget.md](../../WebUI-Task-Page-Load-Budget.md)

- **TDP-4..TDP-8.** **Requires:** a visual form for page loading, stale, error
  and not-found states (skeletons at real geometry, no full-page spinner, no
  layout jump). **Spec:** PLB-AREQ2/7 and TDP-AREQ1/12 state behaviour only;
  PLB-AREQ7 lists the visible Retry as outstanding. **Proposed (PLB-AREQ2):**
  "Each stage shows a skeleton at its final geometry until its data arrives; no
  column changes width when data arrives."

## [WebUI-Terminal-Size.md](../../WebUI-Terminal-Size.md)

- **VIEW-3.** **Requires:** the pane says when the session's grid and the
  viewer's differ. **Spec:** TSIZE-AREQ1 describes the drawing, not telling the
  viewer. **Proposed:** "When the shared grid differs from the viewer's own, the
  pane says so (`Session 120 × 40, this view 61 × 38`) on hover or briefly after
  a change."
- **VIEW-4, VIEW-58.** **Requires:** a themed terminal background and
  light-theme look (`TerminalPanel.tsx` hard-codes `#0b0f14`). **Spec:** silent
  here and in TDP-AREQ23. **Proposed:** "The terminal panel's colours come from
  theme tokens: its background is the page background (or `--surface-inset`) and
  its ANSI palette is defined per theme."
- **VIEW-5, VIEW-6.** **Requires:** ANSI palette contrast per theme and a
  non-blinking visible cursor. **Spec:** TSIZE-AREQ8 requires no blink; the 16
  colours' contrast is specified nowhere. **Proposed:** add a contrast target
  for the palette.

## [LLM-Traffic-Visualizer.md](../../LLM-Traffic-Visualizer.md)

- **VIEW-46.** **Requires:** LLM's default stacked split (≥ 12 list rows and
  ≥ 300 px of detail at 1280) and a persisted splitter. **Spec:** LTV-AREQ1 is
  silent. **Proposed:** add both.
- **VIEW-47.** **Requires:** the filter box aligned with the sidebars' filter
  boxes. **Spec:** LTV-AREQ3 asks for the same language, not geometry.
  **Proposed:** "…and the same box: height, radius and top edge as the sidebars'
  filter boxes."
- **VIEW-22.** **Requires (optional):** the model column may carry the model
  mark. **Spec:** LTV-AREQ2 says "model, short name". **Proposed:** no change
  required.

## [Inbox-Prioritization.md](../../Inbox-Prioritization.md)

- **STAT-10.** **Requires:** urgency tones from status tokens, ≥ 3:1 in light,
  with a non-colour cue. **Spec:** § Navigation says only "keeps its counter and
  the two urgency levels". **Proposed:** "The two urgency levels differ by
  colour and by glyph (filled vs outline bell); both meet 3:1 in both themes."
- **STAT-14, STAT-15.** **Requires:** the waiting-items list geometry (upward,
  448 px, ≤ the room above, rows ≥ 44 px, row content). **Spec:** § Navigation
  and TDP-AREQ21 say only "lists the waiting items in a dropdown". **Proposed:**
  add a "The bell's list" paragraph.
- **STAT-22.** **Requires:** one placement for the explanation strip. **Spec:**
  "under the header", while the implementation has an inline status-bar variant.
  **Proposed:** reconcile which is current.

## [Design-System.md](../Design-System.md)

### Typography and size scale

- **WUI-HF-2, POP-6, DASH-50.** **Requires:** minimum text size per role (prose
  14, dense UI and popup items 13, labels/metadata/chips 11, status bar 12, code
  13, tooltips 12, nothing < 10 px; dashboard cards ≥ 11, controls ≥ 12).
  **Spec:** § Size Scale — contradicts with `text-[9px]` "Micro" for timestamps
  and the dashboard footer; WebUI-PRD.md § Adaptive Card Sizing has 10 px
  compact metadata. **Proposed:** "Size scale by role: prose 14 px (min 13),
  dense UI and popup items 13 px (min 12), metadata, labels, chips and keycaps
  11 px, status-bar hints 12 px, code 13 px (min 12), tooltips 12 px. No text
  below 10 px; 10 px only for uppercase 600-weight tags." Drop the Micro line;
  rename the § Products row "WebUI Dashboard" to "WebUI".
- **PORT-100, TOP-8, TOP-11.** **Requires:** headings, nav, menu entries
  (hamburger, workspace switcher) and buttons in the UI sans; mono only for
  code-like values. **Spec:** § Typography and TDP-AREQ8 are silent.
  **Proposed:** "JetBrains Mono is for code, identifiers, keys, commands and
  numbers in dense tables; headings, labels, nav items, menu entries and buttons
  are Manrope."
- **WUI (headline font).** **Requires:** the fonts in use documented. **Spec:**
  § Typography lists Manrope; app.css also declares `--font-headline: 'Space
Grotesk'`. **Proposed:** "Headline font: none in the app (Space Grotesk is for
  marketing surfaces)", or document it.

### Colour roles and tokens

- **FEED-3, TDP-33, DASH-12, DASH-57.** **Requires:** exclusive accent roles
  (brand = selection/primary, amber = questions, author hues separate from
  status hues; `self` is orange today, the hue of `--status-active`). **Spec:**
  § Status reserves no author hues; the old WebUI-Design-Brief colour line
  ("cyan=feedback") conflicts with amber questions. **Proposed:** "Author
  colours (`--author-*`) are a separate token family and never reuse a status
  hue", and list the page-wide accent roles with amber for questions.
- **ARENA-25.** **Requires:** provider colours as tokens (`--provider-anthropic`
  …). **Spec:** silent (ArenaMode.md says "brand colors" only). **Proposed:**
  "One provider hue token per supported provider, ≥ 3:1 on both themes'
  surfaces, used for provider dots and badges."
- **RSB-34, RSB-65.** **Requires:** diff tints, word-diff tints and gutter
  colour as theme tokens. **Spec:** no diff token family. **Proposed (Semantic
  Color Tokens):** "Diff: `--diff-add-bg`, `--diff-del-bg`, `--diff-add-word`,
  `--diff-del-word`, `--diff-rail-add`, `--diff-rail-del`, `--diff-gutter-text`,
  defined per theme."

### Borders, controls and components

- **WUI-HF-5, POP-2, SET-10..SET-24 (boundary).** **Requires:** control and
  popup boundaries ≥ 3:1 (popups: border ≥ 3:1, or fill ≥ 1.4:1 plus shadow);
  section dividers exempt. **Spec:** § Borders has no contrast rule
  (`--border-interactive` 1.20:1 dark, 1.47:1 light); WebUI-PRD.md WUI-AREQ2
  asks only for "more contrast than the section borders" (met at 1.87:1).
  **Proposed:** "`--border-interactive`, `--border-input` and `--border-popup`
  reach 3:1 against the surface outside them (WCAG 1.4.11), or a popup's fill
  differs ≥ 1.4:1 with the shadow; `--border-subtle`/`--border-default` are
  decorative dividers and stay low-contrast."
- **SET-10..SET-24.** **Requires:** one shared form-control spec (heights
  36/32/40 px, one radius, input surface token, label/helper/error layout, focus
  ring ≥ 3:1, switch/checkbox/segmented anatomy, four button kinds). **Spec:** §
  Component Patterns covers buttons and cards loosely. **Proposed:** add "###
  Form controls" with these numbers and the tokens `--surface-input` and
  `--border-input`.
- **SET-6, SET-8, SET-30, SET-31, SET-34, SET-35.** **Requires:** shared table,
  tab, badge, empty-state and banner anatomy. **Spec:** silent. **Proposed:**
  add "### Tables", "### Tabs", "### Badges", "### Empty states", "### Banners"
  with the numbers of settings.md §2.1–§2.3.
- **POP-3, POP-4, POP-5, POP-7.** **Requires:** one radius, z-index, padding and
  width scale for popups and modals. **Spec:** § Cards & Surfaces and WUI-AREQ2
  are silent. **Proposed:** a "Popups and modals" subsection: radius 8/12, z
  50/60/70/80, menu padding 4 px with 6 × 12 rows, widths 160/256/320/448/640,
  modals sm/md/lg/xl 448/672/896/1024.
- **FEED-35, FEED-36, ARENA-23, ARENA-41.** **Requires:** no emoji as UI icons
  (today `🔮`, `🤖`, `📡`, `🎯`, `💭`, `✏️`, `📖`, `🗑️`; arena medals and picker
  icons). **Spec:** silent here, in WebUI-Design-Brief.md, ArenaMode.md §
  Leaderboards and WebUI-PRD.md § Arena mode in model picker. **Proposed:**
  "Icons are from the WebUI's icon set; emoji are never used as UI icons. Rank
  medals show the rank number."

### Accessibility and motion

- **WUI-HF-7, FB-47.** **Requires:** targets ≥ 24 × 24 px (WCAG 2.2 2.5.8),
  primary controls ≥ 28 px (pager and Retry included). **Spec:** § Accessibility
  is silent. **Proposed:** "Pointer targets are at least 24 × 24 px or spaced so
  a 24 px circle around them touches no other target; primary controls and bar
  icon buttons are at least 28 px."
- **WUI-HF-11, WUI-HF-12.** **Requires:** popup motion 100–150 ms, maximize ≤
  150 ms, everything static under reduced motion (no
  `animate-ping`/`animate-pulse`). **Spec:** § Accessibility says only
  "animations disabled under reduced motion". **Proposed:** "UI transitions last
  100–150 ms (popups) and at most 200 ms (colour/height); under
  `prefers-reduced-motion: reduce` they are instant and indicators are static."
- **TDP-41.** **Requires:** theme-independent geometry. **Spec:** silent.
  **Proposed:** "Switching theme changes colours only; every element keeps its
  box."

## [Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md)

- **WUI-HF-4, SET-11, SET-121.** **Requires:** `--text-muted` ≥ 4.5:1 on every
  surface it sits on, in both themes. **Spec:** this file and
  Theme-Light-Figma.md § Text list values without targets, and the values fail —
  contradicts: dark #475c85 (2.6–3.0:1, 2.59:1 on the chrome), light #7c7c7c
  (4.2:1 on white, 3.76–3.8:1 on the card / #f3f3f3). **Proposed:** "Every
  `--text-*` token used for information is ≥ 4.5:1 on `--surface-page`,
  `--surface-card`, `--surface-section`, `--surface-popup` and
  `--surface-hover`; `--text-ghost` is for decorative or disabled text only."
- **SET-11 (border).** **Requires:** the file matches the shipped tokens.
  **Spec:** lists `--border-default` #2d3a54 while app.css has #151c2c (1.2:1).
  **Proposed:** reconcile the value (see the boundary item under
  Design-System.md).

## [Theme-Light-Figma.md](../Theme-Light-Figma.md)

- **SET-20, SET-124.** **Requires:** light brand fill and brand text ≥ 4.5:1.
  **Spec:** contradicts: `--brand-primary` #2881ff fails as text on white and
  under a white label (3.7:1). **Proposed:** "Light brand fill and brand text ≥
  4.5:1 against white (for example #2563eb), or primary-button labels use
  black."
- **SET-32.** **Requires:** status tokens legible as text. **Spec:**
  contradicts: `--status-success` #16a34a (3.3:1) and `--status-warning` #ca8a04
  (2.9:1) fail. **Proposed:** "Status tokens used as text are ≥ 4.5:1 on white;
  for dots/fills ≥ 3:1."
- Muted text: see WUI-HF-4 under Theme-Dark-NeonCyan.md.

## [ArenaMode.md](../../ArenaMode.md)

- **ARENA-7, ARENA-81.** **Requires:** vote shortcuts 1–4 and a vote row that
  stays visible while answers scroll. **Spec:** § Voting flow is silent.
  **Proposed:** "The vote row stays visible while the panes scroll; keys 1–4
  cast A/B/Tie/Both bad."

## [Account-Limits-Dashboard.md](../../Account-Limits-Dashboard.md)

- **SET-80..SET-89.** **Requires:** a Storybook story set (populated, loading,
  error, sign-in, empty, local fallback, refreshing, row expanded, by provider).
  **Spec:** § WebUI dashboard lists tests, not stories. **Proposed:** "Stories:
  `Pages/Portal Account Limits` renders `AccountLimitsDashboard` in the portal
  shell from a stand-in model for each data state, both themes."
- **SET-86.** **Requires:** the error banner at ≥ 13 px and a copyable sign-in
  command. **Spec:** § WebUI dashboard is silent. **Proposed:** "The read error
  is an error banner (icon, 13–14 px text); the sign-in notice's command has a
  copy button."
- **SET-103.** **Requires:** collapsed rows ≤ 44 px, 12 accounts above the fold
  at 1000 px. **Spec:** AL-WEBUI-DENSE says "compact" without a number.
  **Proposed:** "A collapsed row is at most 44 px tall."

## [Communication-Channels.md](../../Communication-Channels.md)

- **SET-70..SET-74.** **Requires:** notification channel settings (add menu,
  table, test result, enable switch). **Spec:** no WebUI settings section (the
  component is not routed). **Proposed:** "### WebUI channel settings": where
  (Settings → Channels or the workspace settings page), the table columns, the
  Test action and its result banner, enable/disable per channel.

## [Configuration.md](../../Configuration.md)

- **PORT-40..PORT-45.** **Requires:** the configuration panel (search, sections,
  source badges, inline edit, reset to default, admin-enforced lock). **Spec:**
  no WebUI section (the code says "Feature 13"). **Proposed:** add "### WebUI
  configuration panel" describing the searchable key table, value sources,
  inline edit validation and reset, and its route.

  **Done (2026-11-24):** the unrouted `ConfigurationPanel` was removed; PORT-40..45 are retired until a spec gives it a page.

## [Credential-Automation.md](../../Credential-Automation.md)

- **PORT-25, PORT-30..PORT-33.** **Requires:** a decision on
  `BrowserProfileManager` (exported, not routed) while the Browser Sessions &
  Profiles tab lives in `CredentialsManager`. **Spec:** § Credentials & Sessions
  page is silent. **Proposed:** state whether the profile manager is that tab's
  content, and its add/check/login/delete flow.

  **Done (2026-11-24):** the standalone `BrowserProfileManager` was removed; the profiles are CredentialsManager's Browser Sessions tab.

## [Self-Hosted-Fleet.md](../../Self-Hosted-Fleet.md)

- **PORT-50..PORT-54.** **Requires:** the admin fleet dashboard (topology, sync
  banner, host cards; "Feature 10", not routed). **Spec:** no spec found (here
  or Multi-OS-Testing.md). **Proposed:** "The admin fleet view shows the sync
  state, health counts, the leader host and follower hosts with OS, role,
  current task, last seen and status", and name its route.

## [Plugin-Framework.md](../../Plugin-Framework.md)

- **DASH-40.** **Requires:** a plugin panel in a narrow box scrolls inside its
  box and never overflows the grid. **Spec:** § Panel placement hint (span) is
  silent. **Proposed:** as stated.

## [Platform-Commercial.md](../../../platform/specs/Platform-Commercial.md)

- **AUTH-61.** **Requires:** an upgrade CTA's look (size, padding, copy).
  **Spec:** § feature slots is silent (WebUI-PRD.md § Portal navigation has the
  gating rule). **Proposed:** "UpgradeCTA is a card ≤ 560 px wide inside the
  page shell with the feature named and one 'Learn more' action."
- **PORT-15.** **Requires:** closing the API-key-created dialog without copying
  asks inside the dialog (no `window.confirm`). **Spec:** §3.8 is silent.
  **Proposed:** "The created key is shown once with Copy; dismissing before
  copying asks for confirmation inside the dialog."

## [Platform-Login-and-Credential-Sync.md](../../Platform-Login-and-Credential-Sync.md)

- **AUTH-31.** **Requires:** device code anatomy (mono 20–24 px, one-time-code
  autocomplete) and a copyable fingerprint. **Spec:** the `ah login` device flow
  covers the API only. **Proposed:** "The device approval page shows the user
  code large in monospace for comparison, the requesting device's name and key
  fingerprint (copyable), and Approve/Deny."

## [Workspace-Index.md](../../Workspace-Index.md)

- **WSI-13.** **Requires:** the page's count agrees with the switcher's for the
  same `revision`, and a `truncated` listing says so (`first 500 of 1002`, a
  notice to narrow the filter). **Spec:** the list answers carry `truncated`
  (REST-Service/API.md → Workspaces), but WSIX-AREQ4 is silent on how the page
  shows it and on its count. **Proposed:** "The page shows how many items the
  filter admits of how many were listed; when the listing is truncated it says
  so and how many the index holds (from the summary), and asks to narrow the
  filter."
- **WSI-12, WSI-35, WSI-42..WSI-45.** **Requires:** the page's own loading,
  no-match, nothing-listed, not-hosted and item-error states (no `0 of 0`, the
  workspace named by its name, Reset filter, Retry). **Spec:** WSIX-AREQ2
  covers the selector's unknown counts only; WSIX-AREQ4 has no page states.
  **Proposed:** "While a listing loads the page shows card skeletons and no
  count; a workspace the server does not host shows one notice naming it, with
  the filter and sort disabled; a filter that admits nothing offers Reset; an
  item that cannot be read says so with Retry."
- **WSI-26.** **Requires:** one tone per status, with `proposed`, `approved`
  and `planned` distinguishable and `open` not in the error tone. **Spec:**
  WSIX-AREQ5/WSIX-AREQ6 define the statuses, not their presentation.
  **Proposed:** a tone table: `proposed` warning, `approved` neutral-info,
  `planned` active, `implemented` success, terminal stages neutral; `filed`
  neutral, `provisional` warning, `open` info, `in_progress` active,
  `nonconforming` warning outline.
- **WSI-46.** **Requires:** `legacyMarkdown` and `uncarded` shown as one line at
  the end of their tab. **Spec:** WSIX-AREQ5/WSIX-AREQ6 report them "so the
  gap is visible instead of silent" but name no surface that shows them.
  **Proposed:** "The issues tab ends with the number of legacy Markdown issue
  files not listed, the AREQs tab with the number of AREQ headings not at the
  card level, when either is non-zero."
- **WSI-17 (contradiction).** **Requires:** a `nonconforming` card shows its
  `:status:` text. **Spec:** WSIX-AREQ5 lists such a file "with its full
  `:status:` text", but WSIX-AREQ4's card carries only status, title, `:area:`
  and `:recorded:`. **Proposed:** add "and, for a nonconforming issue, its
  `:status:` text" to WSIX-AREQ4's card.
- **WSI-34.** **Requires:** the AREQ's spec section collapsed by default so the
  card's text is not read twice. **Spec:** WSIX-AREQ4 lists the section among
  the contents without saying how. **Proposed:** "The spec section the card sits
  in is a disclosure, closed at first."
- **WSI-49, WSI-50.** **Requires:** the counters in aligned columns across
  rows, and their meaning readable without hovering (a quiet `Issues` / `AREQs`
  caption, or glyphs a first-time reader names). **Spec:** WSIX-AREQ1 gives a
  glyph, an accessible name and a tooltip only. **Proposed:** "The counters of
  all rows align in two columns, which the popup names once."
- **WSI-7.** **Requires:** the centre toolbar in two rows whose filter box
  aligns with the left sidebar's filter box. **Spec:** RS-AREQ19 and
  WHOME-AREQ9 align the two sidebars' boxes; WSIX-AREQ4 does not place the
  centre's. **Proposed:** "The centre's tabs and filter box sit in the rows of
  the sidebars' header blocks, the filter boxes on one line."
- **WSI-4 (contradiction).** **Requires:** the global search is the task page's
  control. **Spec:** WSIX-AREQ4 says it completes the Manager conversations and
  the sessions here (as on the home page), while the shared control's
  placeholder reads "Search specs, tasks, sessions…" on every page.
  **Proposed:** decide whether the placeholder names what the page's search
  completes or the shared control's full scope, and state it in TDP-AREQ20.

## No spec owns this

- **TDP-37.** **Requires:** Escape layering (lightbox → popup → open form →
  nothing). **Spec:** specified nowhere. **Proposed:** a shell-wide rule, likely
  in WebUI-PRD.md beside the popup keyboard contract (POP-15..POP-17).
- **POP-25.** **Requires:** one tooltip mechanism (12 px, 320 px max, 400–500 ms
  delay); the bars use native `title`. **Spec:** none. **Proposed:** "Icon
  buttons and truncated text show the shared tooltip, not the browser's native
  title."
- **HOME-29.** **Requires:** placeholder copy for the no-changes sidebar (today
  it names an internal track). **Spec:** none. **Proposed:** owner to choose
  (WHOME-AREQ3 or RS-AREQ19).
- **SET-56.** **Requires:** the Extras settings spec the code cites
  (`specs/Extras.md`, EX5/D9/EX16), which does not exist. **Spec:** missing
  file. **Proposed:** create `specs/Extras.md` or point the code at
  [Extensions-Marketplace-WebUI.md](../../Extensions-Marketplace-WebUI.md), and
  decide "Extras" vs "Extensions" as the user-facing word.
- **PORT (scope).** **Requires:** a brief for the Electron tray icon stories.
  **Spec:** no WebUI brief covers them; README.md's brief list omits them.
  **Proposed:** list the tray icon under the Electron app's design brief.

## Implementation gaps (no spec change)

The briefs also found gaps the specs already cover; they are for implementers,
not for the spec update.

- **FEED-15.** Model attribution differs per event in `claude_code_all_events`
  ("Fable 5.1" messages, "Sonnet 4.5" tool cards and chip); TDP-AREQ24 is clear.
- **VIEW-27.** Recorded fixtures lack the parsed
  `conversation`/`responseContent` (LLM-Traffic-Visualizer.md § Server support);
  the Turn tab shows "The request has no parsable body" on
  `pages-taskdetails--recorded-codex-raw-llm` and
  `components-llmtraffic-rawllmview--wide-1100`.
- **LSB-35.** The sidebar pie opens TaskProgressViewer unanchored; TDP-AREQ19
  says anchored.
- **AUTH-40, AUTH-52.** The invite page ignores organization, inviter and role;
  email verification errors lack "Resend" (Platform-Commercial §1.4–1.5).
- **PORT-61, PORT-62, PORT-64.** Capability-approval modal and catalog skeleton
  cards (Extensions-Marketplace-WebUI.md § Install + Enable, § Browse) are not
  built.
- **ARENA-9.** Battle History is specified but not built.
- **WSI-16.** Cards print org inline markup raw (`=crates/…=`) in the `:area:`
  line; WSIX-AREQ4 says the card shows `:area:`.
- **WSI-28, WSI-29.** A deep-linked item (`?item=`) is not scrolled into view
  (`pages-workspace-index--areqs`), and the listbox's keyboard focus has no
  visible ring; WSIX-AREQ4 specifies the URL selection and the keyboard.
- **WSI-13 (fixtures).** The generated summary (809 live of 1002 issues, 430
  outstanding AREQs) disagrees with the 60-issue and 80-AREQ listing sample the
  page stories show, which is not marked `truncated`.
- **WSI-47.** `pages-workspace-index--not-hosted` shows `agent-harbor` in the
  crumb for `ws-client-projects`, and the raw error string.
- **RS-AREQ15..RS-AREQ17.** Summary ⇄ Diff toggle, origin badge, staged
  `require-approval` cards and the milestone selector are not built, so no story
  shows them; note for the spec's status lines.

## Summary

| Spec file                             | Items   | Contradictions |
| ------------------------------------- | ------- | -------------- |
| WebUI-PRD.md                          | 65      | 11             |
| WebUI-Task-Details-Page.md            | 41      | 5              |
| Activity-Feed-Presentation.md         | 3       | 0              |
| Agent-Feedback.md                     | 3       | 0              |
| Task-Details-Review-Sidebar.md        | 5       | 1              |
| WebUI-Task-Page-Load-Budget.md        | 1       | 0              |
| WebUI-Terminal-Size.md                | 3       | 0              |
| LLM-Traffic-Visualizer.md             | 3       | 0              |
| Inbox-Prioritization.md               | 3       | 0              |
| Design-System.md                      | 14      | 1              |
| Theme-Dark-NeonCyan.md                | 2       | 1              |
| Theme-Light-Figma.md                  | 2       | 2              |
| ArenaMode.md                          | 1       | 0              |
| Account-Limits-Dashboard.md           | 3       | 0              |
| Communication-Channels.md             | 1       | 0              |
| Configuration.md                      | 1       | 0              |
| Credential-Automation.md              | 1       | 0              |
| Self-Hosted-Fleet.md                  | 1       | 0              |
| Plugin-Framework.md                   | 1       | 0              |
| Platform-Commercial.md                | 2       | 0              |
| Platform-Login-and-Credential-Sync.md | 1       | 0              |
| Workspace-Index.md                    | 9       | 2              |
| No spec owns this                     | 5       | 0              |
| Implementation gaps (no spec change)  | 11      | n/a            |
| **Total (spec items)**                | **171** | **23**         |
