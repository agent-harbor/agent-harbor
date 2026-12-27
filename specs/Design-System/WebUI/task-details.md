<!-- cspell:words cardless lightbox recognisable taskdetails -->

# Task Details: the page as a whole (brief)

Requirement prefix: **TDP** (numbered `TDP-1`, `TDP-2`, …; not to be confused
with the spec's `TDP-AREQnn`). Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) and the format of
[README.md](README.md). This brief owns the **page-level** requirements of
the 44 `Pages/TaskDetails` stories (and the 6 `Pages/TaskDetails/Questions`
stories as pages): how the three columns, the top bar, the feed, the card and
the status bar share space, alignment, rhythm, type and colour, and the
page's loading and failure states. It owns the review groups **`shell`** and
**`themes`**. The TUI's manager window mirrors this page
([TUI-PRD.md → TWK-AREQ4, TWK-AREQ5](../../TUI-PRD.md#twk-areq5)); this brief
does not judge it. The surfaces themselves are judged by their own briefs:

| Region                                  | Brief                                        |
| --------------------------------------- | -------------------------------------------- |
| Top bar, activity strip, top-bar popups | [top-bar.md](top-bar.md)                     |
| Left tree sidebar, card-grid reflow     | [left-sidebar.md](left-sidebar.md)           |
| Changes sidebar (five tabs, diff)       | [right-sidebar.md](right-sidebar.md)         |
| GUI feed                                | [activity-feed.md](activity-feed.md)         |
| Instructions Card, indicator popups     | [instruction-card.md](instruction-card.md)   |
| TUI and LLM views                       | [center-views.md](center-views.md)           |
| Status bar and inbox                    | [status-bar.md](status-bar.md)               |
| Questions, forms, lightbox              | [feedback.md](feedback.md)                   |
| Model dialog, other modals              | [modals-and-popups.md](modals-and-popups.md) |

Spec: [WebUI-Task-Details-Page.md](../../WebUI-Task-Details-Page.md)
(header model, TDP-AREQ1–25),
[WebUI-Task-Page-Load-Budget.md](../../WebUI-Task-Page-Load-Budget.md)
(PLB-AREQ1–10), [WebUI-PRD.md → WHOME-AREQ3](../../WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it)
and [WHOME-AREQ7](../../WebUI-PRD.md#whome-areq7-the-home-page-is-the-task-details-pages-shell-views-and-viewmodels-with-one-definition).
Code: `pages/task-details/TaskDetailsPageView.tsx`,
`components/task-details/TaskDetailsShell.tsx`, `components/layout/AppFrame`.
Stories: `src/stories/pages/TaskDetails.stories.tsx`,
`TaskDetailsQuestions.stories.tsx`.

## 1. Purpose and top workflows

The page where a developer supervises one session among many. In order of
frequency:

1. **Watch** what the agent is doing (GUI feed; TUI terminal; LLM
   traffic) and see at a glance whether it is running, waiting or failing.
2. **Steer**: type an instruction in the card, switch model, look at spend
   and context.
3. **Answer** the session's questions at the top of the centre column.
4. **Review** what changed: AREQs to approve, spec changes, tests, code diff,
   in the right sidebar, maximized when reviewing code.
5. **Move on**: Next in inbox (`Alt+]`) to the next item, instantly
   ([TDP-AREQ1](../../WebUI-Task-Details-Page.md#tdp-areq1-next-is-a-visibility-swap));
   or another session from the tree.
6. **Survey** the branches by maximizing the left sidebar into cards.

The page must feel like one calm, professional tool (VS Code / Linear / Zed
class), with a slight power-user bias: dense but legible, every region
recognisable without borders shouting.

## 2. Elements and states

### 2.1 Composition

Measured on `pages-taskdetails--default` (viewport height 1000):

| Region                                  | Size today                                     |
| --------------------------------------- | ---------------------------------------------- |
| Top bar (activity strip + row + border) | 55 px high (strip 10 px, row 44 px)            |
| Left sidebar                            | 288 px at every width                          |
| Column gutters (resize handles)         | 4 px                                           |
| Centre column                           | 352 / 492 / 652 / 812 px at 900/1280/1600/1920 |
| Right sidebar                           | the same as the centre (an equal split)        |
| Question strip (2 rows)                 | 69 px                                          |
| Instructions Card (GUI)                 | 122 px (input 54 px, bottom row 43 px)         |
| Status bar                              | 31 px                                          |
| Feed viewport (GUI, 2 questions)        | 721 px (72 % of the height)                    |

- **TDP-1** Three columns under one top bar and above one status bar; the
  top bar and status bar span the full width and never scroll; each column
  scrolls on its own
  ([Header model](../../WebUI-Task-Details-Page.md#header-model-shared-by-tdp-areq2-5-6-8-9)).
- **TDP-2** The centre column, top to bottom: question strip (when any) →
  the view (GUI feed, TUI terminal or LLM) → Instructions Card (full in
  GUI, its bottom row only under TUI,
  [TDP-AREQ4](../../WebUI-Task-Details-Page.md#tdp-areq4-under-the-terminal-the-instructions-card-is-only-its-bottom-row)).
  Switching the view changes only that middle region
  ([TDP-AREQ16](../../WebUI-Task-Details-Page.md#tdp-areq16-switching-the-center-view-leaves-the-sidebars-alone)):
  in a capture pair GUI/TUI, the sidebars, strip and status bar are
  pixel-identical.
- **TDP-3** The home, Manager conversation and task pages render this shell
  with identical geometry for the shared parts (WHOME-AREQ7; `shell` group).

### 2.2 Page-level states

- **TDP-4 Loading** (shell first,
  [PLB-AREQ2](../../WebUI-Task-Page-Load-Budget.md#plb-areq2-shell-first-then-the-terminal-then-the-sidebars-nothing-waits-on-the-slowest-request)):
  the top bar, the column frames and the status bar paint at once; each
  region shows its own skeleton at its real geometry (rows of the real
  height), never a full-page spinner and never a layout jump when data
  arrives (no column changes width; content does not shift by more than
  the skeleton's own rows). No story today.
- **TDP-5 A region fails, the page stays**
  ([PLB-AREQ7](../../WebUI-Task-Page-Load-Budget.md#plb-areq7-origin-relayed-panels-never-hold-the-page-and-fail-fast)):
  a relayed panel that does not answer says, in its own region, "The machine
  running this session is not answering." with a visible **Retry** button
  (the spec lists the button as outstanding); the other regions are
  unaffected. No story today.
- **TDP-6 Stale sessions list**
  ([TDP-AREQ12](../../WebUI-Task-Details-Page.md#tdp-areq12-the-sessions-sidebar-never-silently-empties)):
  after a failed refresh the last good list stays with a one-line stale
  notice and Retry, except where TDP-AREQ12 says
  otherwise (a refusal removes the refused sessions; a `401` on a server that
  requires sign-in leads to sign-in). No story.
- **TDP-7 Page error** (TDP-AREQ1 failure isolation): "This page could not be
  shown" with **Try again**, inside the shell (top bar and status bar stay);
  a centred empty-state composition, not a raw stack. No story.
- **TDP-8 Session not found / no access**: an empty state inside the shell
  with a way back (the tree, Next in inbox). No story.
- **TDP-9 Streaming** (`streaming-feed`): new rows append without moving
  the other regions; the feed follows only at the bottom
  ([TDP-AREQ25](../../WebUI-Task-Details-Page.md#tdp-areq25-the-feed-follows-new-content-only-while-it-is-at-the-bottom)).
- **TDP-10 Next in inbox**: the next item replaces the shown one within one
  frame; column widths, sidebar open/closed states and the right sidebar's
  tab are unchanged (TDP-AREQ1, TDP-AREQ16).

### 2.3 Sidebar layout states

- **TDP-11** Collapsed (`left-collapsed`, `right-collapsed`, `center-only`):
  the collapsed side leaves no strip, border or empty gutter; its toggle in
  the top bar shows the off state; the centre takes the space and its
  content measure stays capped (prose does not run to 1500 px).
- **TDP-12** Maximized (`left-wide`; `code-wide`, `code-wide-diff-only`,
  `review-tests-wide`): the maximized sidebar fills the width beside the other
  toggle; the centre is hidden, not squeezed to a sliver; the toggle shows
  the maximized state; the URL does not change
  ([WHOME-AREQ3](../../WebUI-PRD.md#whome-areq3-widening-a-sidebar-reflows-it-a-double-click-on-its-toggle-maximizes-it)).
- **TDP-13** A terminal in the centre is never covered or clipped when a
  sidebar opens
  ([TDP-AREQ10](../../WebUI-Task-Details-Page.md#tdp-areq10-opening-a-sidebar-resizes-the-terminal-and-hides-none-of-it)):
  the terminal's box lies inside the centre column in every capture.

### 2.4 Header-driven states that change the page

- **TDP-14** Agents: `one-agent`, `two-agents`, `three-agents`,
  `many-agents` (4), `six-agents`: the top bar's agent group grows without
  moving the title's left edge or the search box; nothing else on the page
  changes ([TDP-AREQ9](../../WebUI-Task-Details-Page.md#tdp-areq9-header-controls-never-overlap)).
- **TDP-15** Popups opened from the page (`pie-popup`,
  `pie-popup-clipboard-refuses`, `model-dialog`,
  `model-dialog-agent-switch`, `model-switch-fails`, `multi-model-spend`):
  each stands out from the page
  ([WUI-AREQ2](../../WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page)),
  is anchored to its trigger, and dims or leaves the page as the
  `popups` group decides; the page behind does not reflow.
- **TDP-16** `model-not-listed`: the model shows as plain text in the card's
  indicator group, visibly not a button (no hover, no chevron).

## 3. Layout and density

### 3.1 Proportions per size (defaults; the user's resized widths win)

| Width | Default (L / C / R)                                                                                                                                                                              |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1920  | L 288; C and R an even split ([RS-AREQ19](../../Task-Details-Review-Sidebar.md#rs-areq19-the-tab-bar-fits-one-row-and-the-filter-box-sits-below-it), ≈ 812 each). Prose in C capped at 75 ch.    |
| 1600  | L 288; C and R an even split (≈ 652 each).                                                                                                                                                       |
| 1280  | L 264–288; C and R an even split (≈ 492 each); the card's indicator group shows at that width (CARD-10 in [instruction-card.md](instruction-card.md)).                                           |
| 900   | L 288; the right sidebar opens collapsed (toggle visible). Opened, it takes what the centre leaves above its 360 px minimum (≈ 244), down to its own minimum; below that it overlays the centre. |
| ≤ 600 | One column; sidebars behind their toggles; the title still visible (second row or truncated).                                                                                                    |

The two gutters take 4 px each (TDP-24).

- **TDP-17** The defaults of the table hold: at each size the right
  sidebar's tab bar is one row (RS-AREQ19) and the search placeholder is
  not clipped.
- **TDP-18** No region is narrower than its own minimum: left 240 px, centre
  360 px, right 220 px; below that a region collapses to its toggle (the
  right sidebar overlays the centre, as at 900) rather than wrapping its
  chrome.
- **TDP-19** At every size the top bar keeps one row, the status bar one
  line, the right sidebar's tab bar one row, and the card's bottom row one
  line (each surface's brief says how it sheds content).

### 3.2 Alignment lines

- **TDP-20** The three columns start exactly at the top bar's bottom edge and
  end exactly at the status bar's top edge (no 1–2 px seams or overlaps).
- **TDP-21** The two sidebars' filter boxes share their top edge and height
  ([WHOME-AREQ9](../../WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help);
  current: left y = 106 h = 34, right y = 105 h = 36 — fails by 1–2 px).
- **TDP-22** Content insets: the two sidebars share one horizontal inset
  (8 px today, holds); the centre's strip, feed rows and card share one inset
  (12 px today, holds). The left edges of the feed's text and the card's
  input text line up.
- **TDP-23** The card's bottom row, the left sidebar's last visible row and
  the right sidebar's content all end on the status bar's top edge; the card's
  top border lines up with nothing it should not (no near-miss of 1–4 px with
  a sidebar row line).
- **TDP-24** Gutters: the two column gutters are equal (4 px today) and look
  the same in both themes; the resize hit area is ≥ 8 px wide even if the
  visible line is 1 px.

### 3.3 Vertical economy

- **TDP-25** Chrome budget at 1000 px height: top bar + status bar + card ≤
  210 px in GUI (today 208, holds), ≤ 130 px under TUI (top bar + bottom row +
  status bar; today 129, holds). The question strip adds ≤ 108 px (three
  rows) or ≤ 132 px with its pager.
- **TDP-26** The centre's viewing area (feed, terminal or LLM) is ≥ 70 %
  of the viewport height with up to two questions (today 72 %, holds) and ≥
  60 % with a paged strip.
- **TDP-27** The feed meets [activity-feed.md](activity-feed.md)'s px-per-event
  budget on the three reference recordings (`recorded-codex-gui`,
  `recorded-claude-code-gui`, `recorded-feed-coverage-gui`); the page-level
  check is that ≥ 12 events are visible at once at 1600×1000 on
  `recorded-feed-coverage-gui` once the feed style is chosen.

## 4. Typography (across regions)

- **TDP-28** One type scale on the page: the same role has the same size,
  weight and colour in every region. Section headers in the two sidebars
  share one style (current: left "CONVERSATIONS" 11 px muted, right "NEEDS
  YOUR APPROVAL" ≈ 13 px bold secondary — fails).
- **TDP-29** No text below 11 px anywhere on the page (current: the card's
  bottom row is 10 px, the composer placeholder 11 px mono, the question
  chip 10 px — the 10 px ones fail).
- **TDP-30** Prose roles (feed messages, AREQ text, question text) are 14–16
  px with line height ≥ 1.45 and a 45–75 ch measure; UI labels 12–13 px;
  metadata 11–12 px; code 12–13 px mono.
- **TDP-31** Mono is for code, paths, identifiers and the terminal only; the
  sidebar's session titles in mono beside sans conversation titles is a
  [left-sidebar.md](left-sidebar.md) decision, but the page must not mix
  three families or more than two mono sizes in one viewport.

## 5. Colour and contrast (across regions)

- **TDP-32** One calm background for the four regions
  ([TDP-AREQ23](../../WebUI-Task-Details-Page.md#tdp-areq23-the-central-column-is-a-cardless-activity-feed-on-one-background)),
  separated by one 1 px border token that is visible (≥ 1.15:1) but quiet
  (≤ 1.6:1); tonal separation of a whole region is allowed only if the
  master brief adopts it for every page.
- **TDP-33** Accent roles are page-wide and exclusive: brand (cyan dark /
  blue light) for selection, focus and primary actions; amber for questions;
  the semantic status tokens for states (`--status-active` running,
  `--status-waiting` waiting, `--status-warning` stuck, `--status-error`
  errors; Design-System.md → Status). No region
  uses an accent for another meaning (e.g. the title painted in brand cyan
  competes with the selected tab and the primary button).
- **TDP-34** All text ≥ 4.5:1 and UI boundaries ≥ 3:1 in both themes (dark
  `--text-muted` #475c85 is 2.6:1 on the shell background and is used across
  the page — the master brief's token fix is checked here on the whole
  page).
- **TDP-35** Quiet scrollbars: every scroll area of the page uses the shared
  style; no visible thumb while the pointer is outside the area (TDP-AREQ23).

## 6. Interaction states (page level)

- **TDP-36** Landmarks: `header`, the two `aside`s, `main` (centre),
  `footer`/status; the focus order is top bar → left → centre (strip, view,
  card) → right → status bar; a visible focus ring everywhere
  (3 px `--focus-ring-width`, 6 px in large-screen mode, ≥ 3:1).
- **TDP-37** `Escape` peels one layer: lightbox → popup/menu → open question
  form → a sidebar shown as a narrow-width overlay (TOP-69 in
  [top-bar.md](top-bar.md); closing it leaves the saved open/closed choice
  as it was) → nothing; it never collapses a sidebar or switches the view.
- **TDP-38** Page shortcuts (priority keys, `Ctrl+K`) do not fire while
  typing in an input or the terminal. Next and Prev in the inbox
  (`Alt+]`, `Alt+[`) are the exception: they work from a focused input or
  text area (STAT-36 in [status-bar.md](status-bar.md), TDP-AREQ21).
- **TDP-39** Sidebar toggle, maximize and restore animate width ≤ 150 ms
  (WHOME-AREQ3), instantly with motion off (Design-System.md § Motion); no infinite
  animation on an idle page or under the terminal
  ([PLB-AREQ9](../../WebUI-Task-Page-Load-Budget.md#plb-areq9-no-infinite-animation-runs-on-an-idle-page),
  [TDP-AREQ15](../../WebUI-Task-Details-Page.md#tdp-areq15-no-infinite-animation-runs-while-the-terminal-is-shown)).
- **TDP-40** Resize handles: `col-resize` cursor, a visible line on hover and
  while dragging, keyboard-resizable when focused (←/→ by 16 px).

## 7. Themes (owner of the `themes` group)

- **TDP-41** Geometry is theme-independent: the bounding boxes of the shell
  slots (`task-details-header`, the three panels, `instructions-card`, the
  status bar) are identical in dark and light for the same story and size.
- **TDP-42** Every region is token-driven: no Tailwind palette literal that
  renders the same in both themes (a dark island on light or a white island on
  dark). Allowed exceptions, each deliberate and consistent: the TUI
  terminal pane, the lightbox backdrop, media content. Current failures seen
  in light: the open question form (`bg-gray-900`), the question chips
  (`amber-300`), the home banners.
- **TDP-43** Dark (NeonCyan): no glow, grid or neon effect inside the page
  (they belong to marketing surfaces); cyan is rare enough to mean
  "selected / primary".
- **TDP-44** Light (Figma): white page, `#f3f3f3`-class card fills only where
  the master brief allows tonal separation; brand blue text ≥ 4.5:1 (#2881ff
  on white is 3.7:1 — use it for large text, icons and boundaries only, or
  darken the token for text).

## 8. Anti-patterns that fail the review

- The centre column squeezed below 480 px at 1280 or 360 px at 900 by
  default; a sidebar's chrome (tab bar, search) wrapping or clipping.
- A region that waits for another to load; a full-page spinner; a layout
  jump when a sidebar's data arrives.
- Filter boxes, section headers or row baselines that almost line up.
- Two regions using different sizes or weights for the same role.
- A collapsed sidebar leaving an empty gutter; a maximized sidebar leaving a
  sliver of centre.
- Dark islands in light theme other than the terminal, the lightbox and
  media.
- Accent colours reused for other meanings across regions.
- Anything that moves when a question opens, the view switches or Next is
  pressed, other than the content that changed.

## 9. Review groups and captures

### 9.1 The `shell` group (owned here)

One reviewer sees, side by side, at **1280 and 1600** (and 900, 1920 for the
first two rows), dark and light:

| Story id                                    | Why                                        |
| ------------------------------------------- | ------------------------------------------ |
| `pages-taskdetails--default`                | the reference task page                    |
| `pages-home--conversation`                  | the Manager conversation page (same shell) |
| `pages-home--new-conversation`              | the start page                             |
| `pages-taskdetails--terminal-view`          | the card reduced to its bottom row         |
| `pages-taskdetails--recorded-codex-raw-llm` | the third centre view                      |
| `pages-taskdetails--left-wide`              | the left sidebar maximized                 |
| `pages-taskdetails--code-wide`              | the right sidebar maximized                |
| `pages-taskdetails--center-only`            | both sidebars collapsed                    |
| `pages-dashboard--default`                  | the dashboard page beside the shell        |

Checks: TDP-1–3, 11–12, 17–24, 28, 32, 41; the shared top bar and status bar
identical across the pages.

### 9.2 The `themes` group (owned here)

Each story below in dark and light side by side, at 1600: `pages-taskdetails--default`,
`--terminal-view`, `--recorded-claude-code-gui`, `--recorded-codex-raw-llm`,
`--review-code`, `--review-areqs`, `--pie-popup`, `--model-dialog`,
`--feedback-custom-form`, `pages-taskdetails-questions--question-plot-form`,
`pages-home--conversation`, `pages-home--server-error`. Checks: TDP-34,
41–44 and each surface brief's section 7.

### 9.3 Every `Pages/TaskDetails` story (page-level checks)

Sizes: **A** = 900, 1280, 1600, 1920; **B** = 1280, 1600; **C** = 1600.
All in dark and light.

| Story id (`pages-taskdetails--…`) | What the page must show                                             | Sizes |
| --------------------------------- | ------------------------------------------------------------------- | ----- |
| `default`                         | the reference: three columns, two questions, the feed at the bottom | A     |
| `pie-popup`                       | the progress popup anchored under the pie; page unchanged behind    | B     |
| `pie-popup-clipboard-refuses`     | "Copy failed" in the popup, legible                                 | C     |
| `model-dialog`                    | the model dialog over the page                                      | B     |
| `model-dialog-agent-switch`       | the stop-and-resume confirmation                                    | C     |
| `model-switch-fails`              | the dialog stays open with the reason                               | C     |
| `multi-model-spend`               | the spend popup with several models                                 | C     |
| `model-not-listed`                | the model as plain text in the card (TDP-16)                        | B     |
| `feedback-custom-form`            | an agent form open over the feed; nothing else moved                | B     |
| `feedback-mockups`                | two mockups in the open form; primary action reachable              | B     |
| `feedback-screenshots`            | screenshots in the open form                                        | C     |
| `feedback-answer-fails`           | the error on the row and in the form, Retry                         | B     |
| `streaming-feed`                  | rows appending; other regions still (two captures 2 s apart)        | C     |
| `terminal-view`                   | terminal in the centre, card bottom row only (TDP-2, 13)            | A     |
| `left-collapsed`                  | no left gutter; centre wider; toggle off                            | B     |
| `left-wide`                       | left sidebar maximized to cards (TDP-12)                            | A     |
| `right-collapsed`                 | no right gutter; centre measure capped                              | B     |
| `center-only`                     | both collapsed; centre measure capped (TDP-11)                      | A     |
| `many-agents`                     | four agents in the top bar; title and search unmoved                | B     |
| `one-agent`                       | one agent avatar                                                    | C     |
| `two-agents`                      | two, the Manager chevron                                            | C     |
| `three-agents`                    | three, slightly overlapping                                         | C     |
| `six-agents`                      | three avatars, "+2", the Manager                                    | B     |
| `narrow`                          | phone width: one column, title visible (TDP-17 last row)            | 390   |
| `code-wide`                       | right sidebar maximized on Code with the pinned file list           | A     |
| `code-wide-diff-only`             | maximized Code without the list                                     | B     |
| `review-areqs`                    | right sidebar on AREQs                                              | B     |
| `review-spec-changes`             | right sidebar on Specs                                              | B     |
| `review-tests`                    | right sidebar on Tests                                              | B     |
| `review-implementation-details`   | right sidebar on Implementation Details                             | B     |
| `review-code`                     | right sidebar on Code, diff at sidebar width                        | B     |
| `review-tests-wide`               | Tests maximized, milestones in columns of cards                     | A     |
| `recorded-codex-gui`              | feed over the Codex recording                                       | A     |
| `recorded-claude-code-gui`        | feed over the Claude Code recording                                 | A     |
| `recorded-feed-coverage-gui`      | feed over the coverage recording (TDP-27)                           | A     |
| `recorded-feed-runs-gui`          | feed with long runs                                                 | B     |
| `recorded-codex-tui`              | terminal replay                                                     | B     |
| `recorded-claude-code-tui`        | terminal replay                                                     | C     |
| `recorded-feed-coverage-tui`      | terminal replay                                                     | C     |
| `recorded-feed-runs-tui`          | terminal replay                                                     | C     |
| `recorded-codex-raw-llm`          | LLM view, newest exchange selected                                  | B     |
| `recorded-claude-code-raw-llm`    | LLM view                                                            | C     |
| `recorded-feed-coverage-raw-llm`  | LLM view                                                            | C     |
| `recorded-feed-runs-raw-llm`      | LLM view                                                            | C     |

`Pages/TaskDetails/Questions` (`pages-taskdetails-questions--…`):
`twelve-questions`, `twelve-questions-seventh-open`, `question-plot-form`,
`question-layout-variants`, `question-migration-confirmation`,
`question-video-notice` — sizes B, both themes; page-level checks TDP-2, 25,
26 (the strip's share of the height) and that the feed, the card and the
sidebars are pixel-identical to `default` apart from the strip and the
overlay. Their surface checks are [feedback.md](feedback.md)'s.

The `narrow` story sets Storybook's `mobile1` viewport; the capture tool
renders it at 390×844 (an exception to the named sizes).

### 9.4 Stories that do not exist yet (names proposed)

The lead's older names map to current ids: `default-left-maximized` →
`left-wide`; `default-right-maximized` / `files-wide` → `code-wide`;
`files-wide-diff-only` → `code-wide-diff-only`; `one-agent-pill` …
`six-agents-pill` → `one-agent` … `six-agents`; `default-strip-hover` →
`shell-top-bar--strip-popup-moment`; `default-inbox-open` →
`pages-taskdetails--inbox-list-open`; `search-open` →
`shell-top-bar--search-completions`. These have no current story:

- `pages-taskdetails--default-top` — the feed scrolled to its top, the
  STARTED event first (header model's starting-point event).
- `pages-taskdetails--loading` — every read pending: shell and skeletons
  (TDP-4, PLB-AREQ2).
- `pages-taskdetails--sidebars-loading` — the centre loaded, both sidebars
  pending (PLB-AREQ2 stage 3).
- `pages-taskdetails--relayed-panel-fails` — the Code tab's read answers 503
  `origin_no_answer` (TDP-5).
- `pages-taskdetails--sessions-stale` — the tree's read refused after a good
  one (TDP-6).
- `pages-taskdetails--page-error` — "This page could not be shown" / Try
  again (TDP-7).
- `pages-taskdetails--session-not-found` (TDP-8).
- `pages-taskdetails--resizing` — a column gutter hovered and dragged
  (TDP-24, 40).
- `pages-taskdetails--manager-conversation` — the task page serving a
  Manager conversation (TDP-AREQ17), to put beside `pages-home--conversation`.

**Target:** ≥ 8/10 for `shell` and `themes`, and for `states-task-details`
(the 9.4 states once their stories exist). **Stop criteria:** TDP-17–24 and
TDP-41 pass by measurement (bounding boxes from the capture tool, ±0 px for
alignment lines, ±1 px for theme geometry); TDP-28–29 and 34 pass on every
capture; no anti-pattern of section 8 remains; the reviewer's remaining
notes are minor or subjective. Escalate to the operator after four rounds
below 8, with the 1280 and 900 captures, since the proportions of 3.1 are a
default the operator may revise.
