<!-- cspell:words keycaps -->
<!-- cspell:ignoreRegExp /[a-z0-9]+(-[a-z0-9]+)*--[a-z0-9-]+/g -->

# Status bar — design brief (prefix `STAT`)

Inherits [WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target,
shell, `WUI-HF-n` human-factors rules, evaluation criteria, report format).
Surface (f) of the campaign: the single-row status bar at the bottom of every
shell page, the inbox it carries (the bell, Next in inbox, the waiting-items
list that opens upward), the **All shortcuts** panel, and the inbox item's
explanation strip. Popup look and behaviour follow
[modals-and-popups.md](modals-and-popups.md).

Components: the app frame's `Footer` (`webui/app/src/components/layout/Footer.tsx`)
with `ShortcutButton` (`status-bar-shortcuts.tsx`); `PageStatusBar`
(`webui/shared/src/components/task-details/PageStatusBar.tsx`), which a page
portals into the footer's slots; `StatusBarInbox`/`InboxNavigation`
(`components/common/InboxNavigation.tsx`) and `InputRequiredIndicator`;
`InboxItemStrip` and the inbox chips (`Components/Inbox/*`). The old header
dropdown of feedback requests, `FeedbackInbox`, was removed (2026-11-24):
questions are rows at the top of the centre column (TDP-AREQ22) and the
status bar's inbox lists them.

Specs: [TDP-AREQ21](../../WebUI-Task-Details-Page.md#tdp-areq21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox)
(the authoritative one), [WebUI-PRD.md → Keyboard Shortcuts Footer](../../WebUI-PRD.md#keyboard-shortcuts-footer),
[Inbox-Prioritization.md → Navigation: Prev and Next beside the Bell](../../Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell),
and, for the TUI mirror and the shared-popup rules it borrows,
[Session-Viewer-Status-Bar.md → SVSB-AREQ14](../../Session-Viewer-Status-Bar.md#svsb-areq14-global-shortcuts-left-indicators-centred-contextual-shortcuts-right)
and [§ The shared status-row popup](../../Session-Viewer-Status-Bar.md#the-shared-status-row-popup).

## 1. Purpose and top workflows

The status bar is where the operator learns that someone needs them and gets
there in one keystroke, and where the keyboard is taught (every shortcut is
shown and clickable, "like Lazygit"). Top workflows:

1. **See whether input is needed**: the bell and its count, its urgency
   (amber: an agent is stopped on me; cyan: feedback only) — peripheral
   vision, no reading.
2. **Go to the next waiting item**: `⌥] Next in inbox` (Alt+] elsewhere),
   from anywhere including a focused text box; Alt+[ goes back.
3. **Pick a waiting item**: click the bell, scan the upward list (position,
   session, why it waits, the question), open one; approve a budget pause in
   place.
4. **Start a new conversation** (`⌘N`) and **learn every shortcut** (`⌘?`).
5. **Use the focused element's shortcuts** shown right-aligned, by key or
   by click.

## 2. Elements and states

### 2.1 The row

- **STAT-1** One row, 32 px tall, never two, at every width from 360 px; it
  never wraps and never scrolls sideways visibly. Background
  `--surface-section`, one 1 px `--border-subtle` top border, 12–16 px side
  padding.
- **STAT-2** Two groups: **left** (global) and **right-aligned**
  (contextual), separated by flexible space. Left, in this order: the bell
  with its count, `⌥] Next in inbox`, `⌘N New conversation`,
  `⌘? All shortcuts`. Right: the focused element's hints. Ctrl and Alt
  replace ⌘ and ⌥ on Linux and Windows.
- **STAT-3** Nothing else is in the row on the home, Manager conversation and
  task details pages: no Prev button, no "Your input needed" label, no
  feedback indicator, no branch name, no recorded-changes, cost, context,
  halts, agent or priority chip, no starting-point chips, no launch-editor
  picker, no "N docs", **no session handle chip, no upgrade badges, no inbox
  warmth/explanation strip and no session selector** (TDP-AREQ21 "Not in
  it"; the Header model). Today the task page portals the handle chip, the
  upgrade badges, the inline `InboxItemStrip` and a session `<select>` into
  the left group from 1536 px (`2xl`), so they appear in the 1600 and 1920
  captures — fail. The compact inbox position beside the bell ("1 of 3",
  below 1536 px while an inbox item is current; STAT-22) is part of the
  inbox group, not one of these chips. The token-usage readout (`↓ N total out`) appears only on
  pages without a page bar (dashboard).
- **STAT-4** The row's baseline: every hint's text, the bell's glyph and its
  count share one vertical centre (± 0.5 px); 12 px between hints, 16 px
  between the two groups' nearest items.

### 2.2 Shortcut hints (every hint is a button)

- **STAT-5** Each hint is `key label` — the key (or chord) in mono 600
  `--text-secondary`, the label in sans 400 — at **12 px for both** (the
  operator: the shortcut text "is a bit too small"; WUI-HF-2), with the
  shortcut **before** the label (`⌥] Next in inbox`). No 9–11 px text.
- **STAT-6** Each hint is a `button` announced with its shortcut
  (`aria-keyshortcuts`), focusable in order, doing exactly what its key does.
  Hit area ≥ 24 px tall (the button may be 20 px drawn inside a 24 px hit
  box; today 20 px, passing only by spacing — WUI-HF-7) and ≥ 8 px apart.
- **STAT-7** States, shared with the bar icon buttons (WUI-HF-8): rest (key
  `--text-secondary`, label at AA — the current label colour `--text-muted`
  #475c85 is **2.59:1** on the bar: fail WUI-HF-4), hover (`--surface-hover`
  fill, both parts `--text-heading`), focus-visible (the focus ring, 3 px
  `--focus-ring-width` in `--border-active`, not
  clipped by the row's `overflow-hidden`), active (pressed fill), disabled
  (not hidden: muted, no hover fill, `cursor-not-allowed`, still legible —
  one disabled style, not `opacity-40` for the inbox buttons and
  `text-muted` for the others).
- **STAT-8** Contextual hints per focus state, as the PRD lists them (task
  feed: `↑↓ Navigate • Enter Select Task`; draft text area: `Enter Launch
Agent(s) • Shift+Enter New Line • Tab Next Field`; task page:
  `Ctrl+M Message manager`; an instructions composer: `Enter Send •
Shift+Enter Insert newline`, on the new-conversation page `Enter Send and
open • ⌘Enter Send and stay • Shift+Enter Insert newline` (WHOME-AREQ10);
  modal open: `Esc Cancel • Tab Next • Shift+Tab Previous`; the LLM and
  terminal keys of LTV-AREQ6). "Agent(s)"
  follows the selected count. Hints change without the row's height or the
  left group moving.

### 2.3 The inbox group

- **STAT-9 The bell.** A bar icon button (16 px glyph; the hit area ≥ 24 px)
  at the row's left edge, with the waiting count as a pill right of or over
  the glyph, inside the button's box, never overlapping `Next in inbox`
  (also with a two-digit and a `99+` count). Count text ≥ 11 px bold
  (today 10 px in the compact bar and 8 px in the large bell — fail
  WUI-HF-2). No count when nothing waits.
- **STAT-10 Urgency.** Amber while an agent is stopped on the operator,
  cyan for feedback only, paired with a second cue (a filled vs outline bell,
  or a dot) so colour is not the only signal (WUI-HF-6). Both tones from
  tokens and at ≥ 3:1 as glyph/pill fills in **both** themes (today
  `text-amber-400`/`text-cyan-400` are hard-coded: 1.67:1 and 1.81:1 on the
  light theme's white bar — fail WUI-HF-5); the count's text on its pill at
  AA.
- **STAT-11 Next in inbox.** A hint like the others (STAT-5 to STAT-7),
  `⌥] Next in inbox`; disabled (not hidden) when nothing waits. Alt+[ has no
  button and is listed in All shortcuts.
- **STAT-12 Read status.** While the first read is pending, or a re-read
  takes longer than 3 s, a one-line status after the bell ("Loading the
  inbox… 12 s"); a failed read says why with a **Retry** hint-button. Both at
  12 px, ≤ 256 px, truncated with a tooltip, never pushing the bell or Next
  off the row. An indexing line follows the same rule.
- **STAT-13 Narrow drop order.** As the window narrows: contextual hints go
  first, then New conversation, then All shortcuts; the bell and Next in
  inbox always stay (at 360 px only they are visible). A dropped hint's
  action stays reachable by key and from All shortcuts.

### 2.4 The waiting-items list (bell popup)

- **STAT-14** Opens **upward** from the bell, its left edge at the bell's
  left edge (moved left only to stay on screen), 4 px above the bar, fixed
  to the viewport so the bar does not clip it; 448 px wide
  (≤ viewport − 16 px); no taller than the room above the bar less 8 px;
  content scrolls inside with the quiet scrollbar. Shared popup surface
  (WUI-AREQ2), `role="menu"`, labelled "Waiting for you".
- **STAT-15** Rows in the server's order, each a `menuitem` ≥ 44 px: the
  position (`1.`, mono 11 px, muted at AA), the session label (13 px,
  `--text-primary`, truncated), `on <server>` for a hub item (11 px mono),
  the live explanation line (11 px, `--text-secondary`: "high priority ·
  cache warm 4 min"), and the question (11 px, two lines max). Hover and the
  keyboard-highlighted row are distinct (the highlight adds a 2 px leading
  brand indicator or a stronger fill than hover).
- **STAT-16** A budget-pause item shows its compact one-click top-ups
  (`BudgetPauseCard`) under its row, outside the row's button, buttons
  ≥ 28 px.
- **STAT-17** States: loading (status line), failed (reason + Retry),
  degraded ("<server> could not be read: its items are not shown", warning
  tone from a token at AA — today `text-amber-400`), empty ("Nothing waits
  for you." — 13 px, muted at AA, centred in a ≥ 64 px area), 1 item,
  12 items (scrolls).
- **STAT-18** Keyboard: Enter/Space/↓ on the bell open it with the first item
  focused; ↑/↓ move, Home/End, Enter opens the item and closes the list,
  Escape closes and returns focus to the bell; a click outside closes it.
  Opening an item closes the list before the page swaps (TDP-AREQ1).

### 2.5 All shortcuts panel

- **STAT-19** Opened by `⌘?`/`Ctrl+?` or its hint: a shared-popup panel
  anchored above the hint (left edge at the hint, 4 px above the bar), 352 px
  wide, ≤ viewport height − 48 px, scrolling inside; `role="dialog"`,
  labelled "All shortcuts". Today it is fixed at `left-2 bottom-9` rather
  than anchored to its trigger — acceptable only if the trigger is the
  leftmost hint at that width.
- **STAT-20** Groups (Global, Inbox — including Alt+[ Prev —, Composer
  (the send keys, send and stay, the completion keys of WAC-AREQ4), Task
  page, LLM view, …) with 11 px 600 uppercase group labels; rows as a two-
  column grid: the keys as `kbd` keycaps (11 px mono, 16 px tall, 1 px
  border at ≥ 3:1) right-aligned in a ≥ 112 px column, the action label at
  13 px. Every row ≥ 24 px. The keys named are the user's bindings, never
  hard-coded strings that disagree with the handlers.
- **STAT-21** Escape or `⌘?` again closes it and returns focus to the hint;
  Tab cycles inside it; a click outside closes it.

### 2.6 Inbox item explanation strip

- **STAT-22** While the operator arrived through Next, the item's page shows
  the selector's one-line explanation with the position: on the task page the
  inline `InboxItemStrip` in the status bar's left group (the page's `start`
  chips): the warmth chip with its countdown, a divider, "Inbox", the
  explanation (which begins with the priority, e.g. "Normal priority · …")
  and "1 of 3"
  ([Inbox-Prioritization.md → Navigation](../../Inbox-Prioritization.md#navigation-prev-and-next-beside-the-bell)).
  In the frame's footer the left group's chips show only from 1536 px
  (`hidden 2xl:flex`). The operator (2026-11-25), on whether the item's place
  should show below that width: "yes" — below 1536 px, when the start group is
  hidden, a compact "1 of 3" sits next to the bell, with the item's reason on
  hover and on focus. So `StatusBarInbox` (the one inbox of every page's bar)
  draws, right after the bell and only while an item is current (the strip
  would say "n of N"), the compact position with `2xl:hidden` — the strip's
  own breakpoint, so the two never show together and exactly one does at any
  width. It is the bar's plain 12 px item (`STATUS_BAR_CHIP_CLASS`,
  `text-secondary`, tabular figures), keyboard-focusable with the bar's focus
  ring, named "Inbox item 1 of 3: <explanation>", and its shared `Tooltip`
  (`popup-surface`, opening above) reads "Inbox · <explanation>". Outside
  the footer (a bar drawn on its own) the strip shows at every width and the
  compact form is not drawn. One line, 12 px text, chips 11 px, the countdown
  in tabular numerals.
- **STAT-23** Warmth chips: "warm 12m", "expiring", "cold" — colour plus the
  word; `neutral`/`unknown` show nothing; priority chips show the chevron
  glyph of the top bar plus the level name.

## 3. Layout and density

- **STAT-24 900 px** (page bar present): the bell (with the compact "1 of
  3" beside it while an inbox item is current, STAT-22), Next in inbox, New
  conversation, All shortcuts; contextual hints hidden (they need `lg`);
  nothing truncated mid-word.
- **STAT-25 1280 px:** the full left group and the focused element's hints
  (2–4 hints) right-aligned; ≥ 64 px of free space between the groups.
- **STAT-26 1600 / 1920 px:** the same as 1280 with more free space; **no
  chips appear** at these widths (STAT-3).
- **STAT-27** The bar's left padding equals the top bar's left padding, so
  the bell lines up with the left sidebar toggle above (± 2 px); the bar's
  right end lines up with the right sidebar toggle.
- **STAT-28** Vertical economy: 32 px total; the bar never grows for a
  status line, a two-digit count or a focused hint set (on a coarse pointer
  it is 44 px, STAT-29).
- **STAT-29 On a phone** ([WebUI-PRD.md WUI-PHONE-AREQ1](../../WebUI-PRD.md#wui-phone-areq1-the-shell-on-a-phone)).
  On a coarse pointer the bar, and the running-items line above it, are 44 px
  tall (`--touch-target`), so each hint is a full touch target. The bottom
  band (TDP-AREQ21: call bar, running-items line, status bar) pads its last
  row by `env(safe-area-inset-bottom)`, once for the band, and its sides by
  the left and right insets. The band hides while the on-screen keyboard is
  up, except a live call's bar, which stays on the keyboard's top edge
  (WebUI-PRD WUI-PHONE-AREQ1, WCALL-AREQ4).

## 4. Typography

- **STAT-29** Every text in the bar: 12 px; keys mono 600, labels sans 400
  (the whole footer is `font-mono` today — labels should be the UI sans so
  they read as words; the keys stay mono). Count pills 11 px bold, tabular.
- **STAT-30** In the list and the panel: item titles 13 px, metadata 11 px,
  group labels 11 px uppercase, keycaps 11 px mono. Nothing below 11 px.

## 5. Colour and contrast

- **STAT-31** Labels and keys ≥ 4.5:1 on `--surface-section` in both themes
  (dark muted needs the token fix of WUI-HF-4; `--text-secondary` already
  passes at 7.5:1).
- **STAT-32** Disabled hints legible (≥ 3:1 preferred) and paired with the
  disabled cursor/no-hover cue.
- **STAT-33** The bell's urgency tones and the warmth/priority chips come
  from status tokens, with a non-colour cue (STAT-10, STAT-23).
- **STAT-34** The list and the panel meet WUI-HF-5: their edge against the
  page content they overlap (feed, terminal, instruction card) is visible at
  a glance in both themes.

## 6. Interaction states

- **STAT-35** Every hint and the bell: hover, focus-visible, active and
  disabled states per STAT-7; the bell shows "pressed" while its list is
  open.
- **STAT-36** Alt+] / Alt+[ (⌥] / ⌥[) work from a focused input or text
  area (matched on `KeyboardEvent.code`); a bare `]` types a bracket. The
  hint's pressed state flashes for ≤ 150 ms when its key is used, so the
  operator learns the mapping (optional; never under reduced motion).
- **STAT-37** Tab order: bell → Next → New conversation → All shortcuts →
  contextual hints; the list and panel trap focus while open and return it.
- **STAT-38** Motion: list and panel open with a ≤ 150 ms fade/translate
  upward ≤ 4 px; no animation under reduced motion; the bell does not shake
  or pulse when a new item arrives (the count changes, and optionally a
  one-time ≤ 600 ms emphasis, never under reduced motion).

## 7. Themes

- **STAT-39 Dark:** the bar is the chrome blue; key text secondary, labels
  at the fixed muted value; amber/cyan bell tones from tokens.
- **STAT-40 Light:** the bar white with a visible quiet top border; the bell
  tones darkened for white (≥ 3:1 glyph, AA count text); the list and panel
  separated from the white page by border + shadow.
- **STAT-41** Both themes: the same items, order and sizes.

## 8. Anti-patterns that fail the review

- A second row, a wrapped hint, a visible horizontal scrollbar.
- Chips (handle, upgrade, warmth, cost, context, halts, changes, agent,
  starting point, branch) or a session selector in the bar at any width.
- Text below 12 px in the bar; the label in a muted tone below 4.5:1.
- A hint that is not a button, a hint whose click differs from its key, a
  disabled hint that disappears instead of dimming.
- A bell badge overlapping Next in inbox or clipped by the bar.
- The inbox list opening downward off-screen, clipped by the bar, or
  covering the bell.
- Hard-coded `text-amber-400`/`text-cyan-400` that vanish in the light theme.
- Prev as a visible button or a "Your input needed" label (retired
  2026-11-19).

## 9. Review groups and captures

Groups: `shell` (the bar on every page), `popups` (the list and the panel
beside the other popups), `components` (the hint buttons beside the bar icon
buttons), `states-status-bar`, `themes`.

| Group               | Stories (Storybook ids)                                                                                                                                                                                                                                                                                 | Sizes                 | Themes      |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------- | ----------- |
| `shell`             | `pages-taskdetails--default`, `pages-home--conversation`, `pages-home--new-conversation`, `pages-dashboard--default`                                                                                                                                                                                    | 900, 1280, 1600, 1920 | dark, light |
| `states-status-bar` | `shell-top-bar--status-bar-row`, `shell-top-bar--status-bar-no-input`, `shell-top-bar--status-bar-one-item`, `shell-top-bar--status-bar-twelve-items`, `components-layout-footer--default-footer`, `components-layout-footer--draft-textarea-focused`, `components-layout-footer--session-card-focused` | 900, 1280, 1600, 1920 | dark, light |
| inbox strip & chips | `components-inbox-taskdetailsstrip--high-and-warm`, `components-inbox-taskdetailsstrip--normal-and-cold`, `components-inbox-chips--priorities`, `components-inbox-chips--warmth-on-the-item-page`, `components-inbox-chips--warmth-on-a-card`                                                           | 1280                  | dark, light |

The `shell-top-bar--status-bar-row` story passes a stand-in chip
("warm · 4 min left") into the bar's `start`; it is shown only from `2xl`
and documents today's chip slot. Under STAT-3 it must disappear (or the
story be renamed to show it as an anti-pattern).

**Popup-open stories.** They exist (2026-11-26), over the stand-in inbox's
options (`stand-ins/inbox.tsx`: items, `readStatus`, `loaded`,
`degraded`; `storyBudgetPauseItem`):

- `shell-top-bar--status-bar-inbox-open` (the list open upward) and
  `--status-bar-inbox-open-empty` ("Nothing waits for you.");
- `shell-top-bar--status-bar-inbox-loading`, `--status-bar-inbox-failed`
  (reason + Retry) and `--status-bar-inbox-degraded` (a hub not read);
- `shell-top-bar--status-bar-budget-pause-open` (a budget pause first in the
  list);
- `shell-top-bar--status-bar-all-shortcuts-open` (the panel);
- `shell-top-bar--status-bar-focus` (keyboard focus on Next in inbox);
- `pages-taskdetails--inbox-list-open` and
  `pages-home--conversation-inbox-open` (the list over the real pages).

Still missing:

- `shell-top-bar--status-bar-hover` (a forced hover state; Storybook has no
  hover emulation in the capture script) and `--status-bar-narrow` at 360 px
  (a capture size override, not a story).
- `pages-taskdetails--arrived-through-next` (the explanation strip with "2
  of 5"): the stand-in inbox walks its items without opening their pages,
  so the page never arrives through Next.
- One item keyboard-highlighted in the open list (a play pressing ↓).

**Critical ids** (per-requirement pass/fail in every report): STAT-1,
STAT-3, STAT-5, STAT-6, STAT-7, STAT-9, STAT-10, STAT-13, STAT-14, STAT-15,
STAT-19, STAT-31.

**Target rating ≥ 8/10. Stop when** the critical ids pass in both themes at
all four sizes, the inbox list and the shortcuts panel pass the `popups`
group review, and the remaining notes are minor or subjective; or after 4
rounds, escalate to the operator with the before/after captures.
