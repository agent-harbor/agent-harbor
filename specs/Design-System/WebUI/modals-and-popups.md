<!-- cspell:words lightbox keycap keycaps launchoptionsmodal -->
<!-- cspell:ignoreRegExp /[a-z0-9]+(-[a-z0-9]+)*--[a-z0-9-]+/g -->

# Modals and popups — design brief (prefix `POP`)

Inherits [WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target,
shell, `WUI-HF-n` human-factors rules, evaluation criteria, report format).
Surface (j) of the campaign and the owner of the cross-surface **`popups`**
review group: every popup, popover, menu, dropdown, completion list,
tooltip, toast, modal dialog and the lightbox of the WebUI. The operator
named popups the weakest area ("The popup menus everywhere needs a bit more
distinctive borders or they should use a different background. Right now,
it's difficult to see their boundaries"), so this group is reviewed first.

Specs: [WebUI-PRD.md → WUI-AREQ2](../../WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page)
(one shared elevated surface), [Advanced Options Modal](../../WebUI-PRD.md#advanced-options-modal)
and [WHOME-AREQ4](../../WebUI-PRD.md#whome-areq4-the-input-names-no-model-or-repository-settings-open-the-advanced-launch-task-dialog)
(Advanced Launch), [Toast Notifications for Errors](../../WebUI-PRD.md#toast-notifications-for-errors),
[TDP-AREQ18](../../WebUI-Task-Details-Page.md#tdp-areq18-the-top-bar-is-one-decluttered-row-shared-by-every-page)
(every top-bar popup anchored with the WUI-AREQ2 look),
[TDP-AREQ24](../../WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)
(the instruction card's popups and the model dialog),
[TDP-AREQ22](../../WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)
(the "All N" questions list and the lightbox), and the behaviour model of
[Session-Viewer-Status-Bar.md → The shared status-row popup](../../Session-Viewer-Status-Bar.md#the-shared-status-row-popup)
(SVSB-AREQ11: one popup abstraction owns frame, placement, closing, focus,
scrolling and resize), which the WebUI follows in spirit.

The shared class today is `.popup-surface` in `webui/app/src/app.css`
(`--surface-popup`, `--border-popup`, `--shadow-popup`, 8 px radius). The
surface-specific popups are specified in their briefs ([top-bar.md](top-bar.md),
[status-bar.md](status-bar.md), [instruction-card.md](instruction-card.md),
[right-sidebar.md](right-sidebar.md), [feedback.md](feedback.md)); this brief
fixes what they must have in common and specifies the modals.

## 1. Purpose and top workflows

Popups are where the operator makes quick decisions without leaving the page;
modals are where they configure something larger. Top workflows:

1. **Open a popup, read it, act, close it** in one motion — the popup is
   unmistakably above the page, next to what opened it.
2. **Drive any popup from the keyboard**: arrows, Enter, Escape; focus comes
   back to where it was.
3. **Configure a launch** in the Advanced Launch dialog (Send to, model,
   sandbox, account, fleet, delivery, extras).
4. **Inspect** a command's output, an LLM request, a recorded snapshot in a
   modal; search the feed in an overlay.
5. **See an attachment or form full screen** in the lightbox.
6. **Notice transient feedback** (toasts) without it covering controls.

## 2. Elements and states

### 2.1 The shared popup surface (every anchored popup)

- **POP-1 One surface.** Every anchored popup (popover, menu, dropdown,
  listbox, completion list, the strip's event popup, the inbox list, the
  shortcuts panel, the spend/context popups, the range-comment popover)
  carries `.popup-surface` and nothing that overrides its fill, border,
  radius or shadow at the call site (WUI-AREQ2). Today's overrides to remove:
  `rounded-md border border-bdr-subtle shadow-lg` (the LLM toolbar menu,
  the activity-row context menu — they **weaken** the border),
  `border-purple-400/30` (the Manager popover), `rounded-xl` on anchored panels, `backdrop-blur-sm` on
  the strip popup.
- **POP-2 Visible boundary.** Against every surface it overlaps (the chrome
  `--surface-section`, the page, a card, the terminal, an image), the popup's
  edge is visible at a glance in both themes: border ≥ 3:1 against the
  surface outside **or** a fill difference ≥ 1.4:1 plus the shadow
  (WUI-HF-5). The popup edge is also never weaker than the control edge
  (`--border-popup` ≥ `--border-interactive` on every boundary surface, in
  every theme; `theme-contrast.test.ts`): a popup drawn over inputs must
  not read fainter than them. Dark: `--border-popup` #6579a7 over the
  #5f73a0 control edge.
- **POP-3 One radius scale.** `--radius-popup` 8 px for anchored popups and
  tooltips; `--radius-modal` 12 px for modals and the lightbox frame; inner
  rows and buttons 6 px. No other radius on a popup container.
- **POP-4 One elevation scale.** Popovers above the shell (z 50), modals and
  their backdrop above popovers (z 60), toasts above modals (z 70),
  tooltips topmost (z 80); one shadow token per level (`--shadow-popup`,
  `--shadow-modal`). A popover opened from a modal is above that modal.
  Today z-10/20/30/40/50 are mixed (e.g. the context tooltip at z-10, the
  Open in IDE detail at z-20, the channel menu at z-10).
- **POP-5 One padding scale.** Menus and lists: 4 px container padding, rows
  6 px × 12 px, ≥ 28 px tall (≥ 32 px with a second line). Panels (Share,
  IDE detail, strip popup, spend, context, range comment): 12 px padding, 8 px
  between blocks, 12 px between sections with an optional 1 px
  `--border-subtle` divider. Group labels sit 8 px above their first row.
- **POP-6 One type scale.** Items 13 px (12 px minimum, one value in every
  popup); a panel's title 13 px 600; metadata 11 px; group labels 11 px 600
  uppercase +0.04 em; keycaps 11 px mono; values that update in tabular
  numerals. Today the popups mix 14 px mono (hamburger, workspace), 12 px,
  11 px, 10 px uppercase labels and 9 px tags (search kinds) — fail
  WUI-HF-2.
- **POP-7 One width scale.** 160, 256, 320, 448, 640 px (`--popup-w-xs` …
  `--popup-w-xl`), always `max-width: calc(100vw − 16px)`; a list may grow to
  its content between two steps only when it is a completion list. Today:
  160, 176, 192, 200 min, 208 min, 224 min, 256, 280, 320, 352, 360–700 min/
  max, 384, 400, 448, 640.
- **POP-8 Max height.** Popovers ≤ 70 vh; completion lists ≤ 60 vh; an
  upward popup no taller than the room above its anchor less 8 px; content
  scrolls inside with the quiet scrollbar (rail transparent, thumb on
  hover), headers and footers stay fixed.
- **POP-9 Rows.** Hover = `--surface-hover` fill; keyboard-highlighted =
  the same fill **plus** a 2 px leading `--brand` indicator (or a stronger
  fill) so it differs from pointer hover; selected/current = a check or
  radio glyph (not colour alone); disabled = muted at ≥ 3:1, no hover,
  `cursor-not-allowed`; destructive items in `--status-error` with an icon.
  Dividers 1 px `--border-subtle`, full width less 8 px.
- **POP-10 Empty, loading, error states** inside a popup: one line at the
  item size, muted at AA (empty), a status line "Loading…" with no layout
  jump (loading), the reason in `--status-error` at AA with a Retry when a
  retry exists (error).

### 2.2 Anchoring and placement

- **POP-11** A popover opens 4 px from its trigger, aligned to the trigger's
  start edge (left-to-right) — or its end edge when the trigger sits in the
  trailing half of a bar (search, right-side actions) — below the trigger,
  or above it for the status bar and the instruction card's bottom row.
- **POP-12** It flips to the other side when it would overflow, and is
  clamped 8 px inside the viewport; it is never clipped by a scrolling or
  `overflow-hidden` ancestor (rendered fixed or in a portal); it follows
  its trigger on resize, and closes (or follows) on scroll of the trigger's
  container.
- **POP-13** The trigger shows its pressed state while its popup is open and
  has `aria-haspopup` + `aria-expanded`; one popup family is open at a time
  (opening another closes the first; a nested submenu is the exception).
- **POP-54 Edges settle against the page.** The border rule's point 5
  ([Design-System.md, "Borders"](../Design-System.md#borders)) holds for a
  popup over the page: no popup edge runs 1–7 px beside a parallel bordered
  edge it does not cover whole — a card's side, a column's rule, a row's
  frame, the top bar's bottom rule, the status bar's top rule. The shared
  popup helper (`anchoredPopupPosition`, `webui/shared/src/lib/popup-position.ts`)
  places every anchored popup and then settles each movable edge: onto that
  line (the two edges coincide), or, when it cannot get there (the 8 px
  viewport margin, the trigger itself, a side that would shrink by more than
  16 px), 8 px from it. The movable edges are both sides, the edge facing the
  trigger (so a top-bar popup's top edge lies on the bar's bottom rule, and
  a status-bar popup's bottom edge on the bar's top rule), and — once the
  popup is rendered and `followAnchor` has measured its height — the free
  edge, which grows by a few px (`min-height`) onto a row under it. The
  share menu and the session navigator are placed by it like every other
  anchored popup (no `absolute` call-site offsets). An inline overlay
  attached to a row (an open question's form, [feedback.md FB-26–FB-28](feedback.md))
  follows the same rule without the helper: it is placed in its rows' own
  box, so its sides are the rows' sides and its top edge the rows' bottom
  edge (never a few px under the row with the container's padding and rule
  between), and at full height its bottom edge lies on the edge it stops
  at (the dock's top), covering whatever runs between instead of leaving a
  sliver of it.
- **POP-14** Hover-opened popups (the strip, tooltips) open after ≥ 300 ms
  (tooltips 400–500 ms), stay open while the pointer moves into them, and
  close ≤ 150 ms after it leaves both.

### 2.3 Keyboard and focus

- **POP-15 Menus** (`role="menu"`, items `menuitem`/`menuitemradio`/
  `menuitemcheckbox`): Enter/Space/↓ on the trigger open with the first item
  focused (↑: the last); ↑/↓ wrap; Home/End; type-ahead optional; Enter/Space
  choose; Escape closes and returns focus to the trigger; Tab closes and
  moves on. Navigation menus of links (the hamburger) keep links, with the
  same keys.
- **POP-16 Listboxes and comboboxes** (search, model picker, workspace
  switcher, filter `?` menu, message-composer completion): focus stays in
  the input, `aria-activedescendant` tracks the highlight, ↑/↓ move, Enter
  chooses, Escape closes the list (a second Escape leaves the input).
- **POP-17 Dialogs** (`role="dialog"` + `aria-modal="true"`, labelled by
  their title): focus moves into the dialog (the first field, or the primary
  action when there is no field), Tab/Shift+Tab cycle inside, Escape closes
  (unless an operation is in flight — then Escape is ignored and the Cancel
  button says why), a click on the backdrop closes non-destructive dialogs
  only, focus returns to the trigger. Anchored panels that are not modal
  (Share, spend, context) are `role="dialog"` **without** `aria-modal` and
  do not trap Tab beyond their content (today the spend/context panel is
  `aria-modal` — fix).
- **POP-18** Every focusable element in a popup shows the 2 px brand focus
  ring (WUI-HF-9), not clipped by the popup's `overflow-hidden`; no
  `focus:outline-none` without a replacement.

### 2.4 Modals (centred dialogs)

- **POP-19 Frame.** Centred, `--radius-modal`, the popup surface (fill,
  border, `--shadow-modal`), widths `sm` 448 / `md` 672 / `lg` 896 /
  `xl` 1024 px (≤ viewport − 32 px), max height 85 vh with the **body**
  scrolling and the header and footer fixed.
- **POP-20 Backdrop.** One backdrop for every modal (`--modal-backdrop`,
  `.modal-backdrop`): black at 60 % in the dark themes, and at 50 % of the
  theme's own dark ink in the light ones (slate-900 in light, the base
  colour in Solarized Light and Daylight), with at most a 4 px blur
  (`backdrop-blur-sm`). It is strong enough that the input and card edges
  behind a modal read clearly under the modal's own edge (at 30 % in light
  the inputs beside the Advanced Launch dialog stayed at 2.9:1 next to its
  3.5:1 edge).
- **POP-21 Header.** 48–56 px: the title at 16 px 600 `--text-heading`
  (not 18 px bold), an optional one-line subtitle at 12–13 px secondary, a
  28 px close button (×, the bar icon-button states, `aria-label="Close"`)
  at the top-right; a 1 px `--border-subtle` divider under it.
- **POP-22 Body.** 20 px padding (24 px from `lg`); sections with 11 px 600
  uppercase labels or 13 px 600 headings (one style per dialog, the same
  across dialogs); fields in a 16 px vertical rhythm; prose at 14 px within
  the 45–75 ch measure (WUI-HF-1); inputs ≥ 32 px tall with a boundary
  ≥ 3:1 (WUI-HF-5).
- **POP-23 Footer.** Right-aligned actions, the primary last (rightmost),
  32 px tall buttons, 8 px apart; primary = `--brand-primary` fill with
  `--text-inverse` (not `bg-cyan-500/80 text-black`), secondary = bordered,
  destructive = `--status-error`; the footer's left side may hold a hint
  (`Esc Cancel · ⌘Enter Apply`). A busy primary shows a spinner and keeps
  its width.
- **POP-24 Motion.** Open: backdrop fade 150 ms, dialog fade + scale
  0.98 → 1 in 150 ms; close 100 ms; none under reduced motion.

### 2.5 Tooltips

- **POP-25** One tooltip mechanism for icon buttons and truncated text across
  the shell (the shared `Tooltip`, or one equivalent); 12 px text,
  `--text-primary` on the popup surface (or an inverse dark chip — one
  choice for the whole app), 6 × 8 px padding, `--radius-popup`, max width
  320 px, a shortcut shown as a keycap; delay 400–500 ms, instant when
  moving between adjacent triggers; never covers its own trigger; Escape
  dismisses. Today the bars use native `title` attributes (unstyled, no
  keycap, OS delay) while the `Tooltip` component uses 14 px text, a
  250 px max width and a 200 ms delay; the LLM button, the terminal and
  the LLM tab draw their own `role="tooltip"` boxes.
- **POP-26** Tooltips are not the only carrier of essential information
  (the context pie's figure and the model's full name are in tooltips by
  the operator's choice; they must also be in the accessible name).

### 2.6 Toasts

- **POP-27** Toasts appear bottom-right above the status bar (or top-right
  **below** the 54 px top bar, never over it — today `top-4 right-4` covers
  the search box and the right toggle), 360 px wide, the popup surface with
  the status tint and a 16 px status icon (not emoji glyphs; no leading
  status rail (Design-System.md, "Borders", rule 7)),
  13 px message, an optional action button and a 24 px close; at most three
  stacked with 8 px gaps; info/success auto-dismiss after 5 s (paused on
  hover/focus), errors persist until dismissed; `role="status"` for info,
  `role="alert"` for errors. Colours from tokens (today `bg-gray-700`,
  `border-cyan-700`: hard-coded, dark in both themes).

### 2.7 The lightbox

- **POP-28** Full-viewport overlay (black at 85–90 %), the item centred at
  ≤ 95 vw × 90 vh keeping its aspect ratio, a 32 px close button top-right,
  ←/→ buttons (32 px, ≥ 3:1 against the dim) and keys moving between the
  request's items, a counter "2 / 5" and the caption at 13 px, Escape
  closes and returns focus to the attachment; a `custom_form` keeps working
  inside it (TDP-AREQ22; [Agent-Feedback.md → WebUI presentation](../../Agent-Feedback.md#webui-presentation)).
  Specified in detail in [feedback.md](feedback.md).

### 2.8 The modals and named overlays

- **POP-29 Advanced Launch** (`LaunchOptionsModal`, titled "Advanced
  Launch Options" on every entry point, the home input's settings icon
  included): a
  `md` modal; sections in this order — **Send to** (Auto / Manager
  conversation / Web chat / Coding task, with each one's settings, WHOME-
  AREQ4; absent on the dashboard's draft cards), Sandbox & Environment,
  Agent Configuration, Desktop, Account, Fleet (Run on: This machine /
  executors, required features), Task Management (delivery), Scheduling,
  Extras (this task). Segmented controls show the selected option with a
  fill **and** a weight change; toggles are recognizable switches ≥ 32 × 18
  px; a choice made applies to the next message and shows as a chip above
  the input until cleared. Footer: Cancel, Apply (or "Schedule" when
  scheduling is on). The section headers use one style (today `text-sm
font-bold uppercase` — use POP-22's label style); the title 16 px 600.
  Deferred by the design campaign (2026-11-24) and then built on branch
  `ux-gaps` (the operator, 2026-11-24: "You should build the gaps that were
  identified."): Account (one row per agent, the account picker, WPAR-AREQ4),
  Fleet (Run on: This machine / a connected server, its executor, required
  features; with no server connected it says the task runs here, and an
  unreadable server list is an inline error) and Scheduling (after Task
  Management; the footer reads Schedule while it is on; a refused schedule
  keeps the dialog open with the reason) apply to a task: the dashboard's
  draft card, and the home page's Send to: Coding task, which also offers the
  task's Agent, Repository and Branch ([WebUI-PRD.md](../../WebUI-PRD.md),
  WHOME-AREQ4). Stories: `task-feed-launchoptionsmodal--{account-fleet-scheduling,
  scheduling-preview,schedule-refused,fleet-no-servers,fleet-unreadable}`,
  `pages-home--advanced-launch-{coding-task,scheduling,account-picker,
  nothing-configured,coding-task-unavailable}`, `pages-home--coding-task-chosen`.
- **POP-30 Export dialog** — retired (2026-11-24): the Share popup's
  Download section took its place (#8); `ExportDialog` was removed.
- **POP-31 LLM request detail** — retired (2026-11-24): an LLM request
  opens in the LLM view (#31, #32); `LlmRequestDetailModal` was removed.
- **POP-32 Output inspection** (`OutputInspectionModal`, from a RAN row's
  "inspect"): an `lg`/`xl` modal; header with the command (mono 13 px,
  truncated with a tooltip), exit status/signal as a status chip, the
  Text | Binary segmented switch and Copy; the body a mono 12–13 px viewer on
  `--surface-inset` with a stderr gutter marked by colour **and** a glyph,
  line numbers muted at AA, a hex view with offset | bytes | ASCII columns
  aligned; empty output says "No output"; long output virtualized.
- **POP-33 Timeline search** (`TimelineSearchOverlay`, in the feed): a
  floating bar anchored to the top-right of the centre column (not a
  modal), the popup surface, an input ≥ 28 px, "3 of 12" in tabular
  numerals, ↑/↓ buttons, toggles for case / whole word / regex as 24 px
  icon toggles with a pressed state, an error line for a bad regex; Enter /
  Shift+Enter navigate, Escape closes and returns focus. Today it uses
  `bg-gray-850` and `border-cyan-500/50` (hard-coded).
- **POP-34 Conversation search** — retired (2026-11-24): the timeline
  search (POP-33) and the top bar's search completion (#10) replace it;
  `ConversationSearch` was removed.
- **POP-35 Sub-session menu** — retired (2026-11-24): the progress popup's
  Sessions view and the title's session graph dropdown cover its job;
  `SubSessionMenu` was removed.
- **POP-36 Models dropdown** (`ModelsDropdown`, the launch model/agent
  picker; also compact and arena modes): a combobox whose list is the popup
  surface, the full width of its trigger (≥ 320 px), above or below by room;
  rows ≥ 32 px with the model mark, the model name (13 px), the provider as
  metadata and a − N + instance stepper (24 px buttons); the filter input at
  the top; keys ↑/↓, Enter, ←/→ for the count, Escape. Today mixes 10, 11,
  12, 13 and 14 px text and `border-white` — fail POP-6.
- **POP-37 Arena modes** (the models dropdown's own `⚔` options,
  `ModelsDropdown`; the separate `ArenaModePicker` was removed 2026-11-26,
  no surface rendered it): an arena option is a row of the list like a
  model, in the warning hue, with a minimum count of two (a pair); once
  chosen, the trigger shows it as the arena chip.
- **POP-38 Channel onboarding wizard** (to be built; the earlier
  `ChannelOnboardingWizard`, opened only by the unmounted `AccountMenu`, was
  removed 2026-11-26 — it is built with the hamburger menu's channel
  entries, TOP-36): a `sm` modal with a step indicator (1 · 2 · 3, the current one filled, done ones
  checked), one task per step (choose channel; Slack / email details; the
  success step with the next action), Back / Next / Done in the footer.
- **POP-39 Workspace template picker** (`WorkspaceTemplatePicker`, from the
  workspace switcher's Create): an `xl` modal; a grid of template cards
  (auto-fill, 240 px min) with a title, description and a selected state
  (brand border + check), a preview/detail pane; states default, with
  selection, empty, load error (with Retry), applied by the server, not
  hosted (falls back to the CLI command, copyable).
- **POP-40 The other dialogs** follow POP-19 to POP-24 with no exceptions:
  the model selection dialog (`ModelSwitchDialog`, anchored to the model chip
  — an anchored panel, not a centred modal, per TDP-AREQ24), the account
  picker (`AccountPickerDialog`), the step-up prompt (`StepUpPrompt`), the
  recorded-changes overlay (`SnapshotBrowser` in the task page) and its
  confirm dialogs, the API-key create/reveal/revoke dialogs
  (`ApiKeyManager`, `PortalApiKeyManager`), the live session card's confirm
  dialog, the team invite modal.

### 2.9 Inventory: every popup in the WebUI

Found by grepping `webui/app/src` and `webui/shared/src` for
`popup-surface`, `role="dialog|menu|listbox|tooltip"`, `aria-haspopup`,
`aria-modal` and `fixed inset-0`. "Shared" = uses `.popup-surface` without
overrides (✓), with overrides (◐), or not at all (✗). "Needs" = needs a
popup-open story (proposed id).

| #   | Popup                                             | Component (file)                                                                                                | Kind              | Shared             | Story / needs                                                                                                                                                                                                                                                                                                                                                                                                                       |
| --- | ------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ----------------- | ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Hamburger menu                                    | `HamburgerMenu`                                                                                                 | nav menu          | ✓                  | `shell-top-bar--hamburger-open`                                                                                                                                                                                                                                                                                                                                                                                                     |
| 2   | Workspace switcher                                | `WorkspaceSwitcher`                                                                                             | listbox           | ✓                  | `components-workspaceswitcher--dropdown-open`, `components-workspaceswitcher--with-template-picker`                                                                                                                                                                                                                                                                                                                                 |
| 3   | Progress popup (pie)                              | `TaskProgressViewer` (anchored)                                                                                 | panel             | ✓                  | `pages-taskdetails--pie-popup`, `pages-taskdetails--pie-popup-clipboard-refuses`; `pages-taskdetails--pie-popup-sessions`                                                                                                                                                                                                                                                                                                           |
| 4   | Progress viewer (modal variant)                   | `TaskProgressViewer` (modal)                                                                                    | modal             | ◐ xl               | `pages-taskdetails--pie-popup`                                                                                                                                                                                                                                                                                                                                                                                                      |
| 5   | Priority menu                                     | `PriorityLight`                                                                                                 | menu (radio)      | ✓                  | `shell-top-bar--priority-menu-open`                                                                                                                                                                                                                                                                                                                                                                                                 |
| 6   | Title's session graph dropdown                    | `SessionBreadcrumbs`                                                                                            | panel             | ✓                  | `task-details-sessionbreadcrumbs--dropdown-open`, `task-details-sessionbreadcrumbs--large-scale-dropdown`, `task-details-sessionbreadcrumbs--multi-iteration-dropdown` (to retire, TOP-18)                                                                                                                                                                                                                                          |
| 7   | Message Manager popover                           | `ActiveAgentsPill`                                                                                              | dialog            | ◐                  | `shell-top-bar--manager-popup-open`                                                                                                                                                                                                                                                                                                                                                                                                 |
| 8   | Share popup (with Download)                       | `ShareControl`                                                                                                  | panel             | ✓                  | needs `pages-taskdetails--share-menu-open`, `pages-taskdetails--share-menu-open-tui`                                                                                                                                                                                                                                                                                                                                                |
| 9   | Open in IDE list and detail                       | `OpenInIdeButton`                                                                                               | menu + panel      | ✓                  | `components-taskdetails-openinidebutton--story-task-details-open-ide-local-and-remote`; `pages-taskdetails--open-in-ide-menu-open`                                                                                                                                                                                                                                                                                                  |
| 10  | Search completion                                 | `TopBarSearch`                                                                                                  | listbox           | ✓                  | `shell-top-bar--search-completions`, `shell-top-bar--search-fails`                                                                                                                                                                                                                                                                                                                                                                  |
| 11  | Activity-strip event popup                        | `ActivityStrip`                                                                                                 | panel (hover)     | ◐ blur             | `shell-top-bar--strip-popup-commit`, `shell-top-bar--strip-popup-moment`                                                                                                                                                                                                                                                                                                                                                            |
| 12  | Strip "Create Branch" / scrub menu                | `ActivityStrip`                                                                                                 | menu              | ◐ blur             | `shell-top-bar--strip-popup-moment`                                                                                                                                                                                                                                                                                                                                                                                                 |
| 13  | Inbox waiting-items list                          | `InboxNavigation`                                                                                               | menu (upward)     | ✓                  | `shell-top-bar--status-bar-inbox-open`, `pages-taskdetails--inbox-list-open`                                                                                                                                                                                                                                                                                                                                                        |
| 14  | All shortcuts panel                               | `Footer`                                                                                                        | dialog (upward)   | ✓                  | `shell-top-bar--status-bar-all-shortcuts-open`                                                                                                                                                                                                                                                                                                                                                                                      |
| 15  | Spend (cost) popup                                | `StatusRowChips`                                                                                                | panel             | ✓ (`aria-modal` ✗) | `pages-taskdetails--multi-model-spend`                                                                                                                                                                                                                                                                                                                                                                                              |
| 16  | Context breakdown popup                           | `StatusRowChips`                                                                                                | panel             | ✓                  | `pages-taskdetails--context-popup`                                                                                                                                                                                                                                                                                                                                                                                                  |
| 17  | Account popup / Switch Account                    | `StatusRowChips` → `AccountPickerDialog`                                                                        | panel → modal     | ✓ / ◐ xl           | needs `pages-taskdetails--account-popup`, `pages-taskdetails--account-picker-open`                                                                                                                                                                                                                                                                                                                                                  |
| 18  | Model selection dialog                            | `ModelSwitchDialog`                                                                                             | dialog (anchored) | ✓                  | `pages-taskdetails--model-dialog`, `pages-taskdetails--model-dialog-agent-switch`, `pages-taskdetails--model-switch-fails`                                                                                                                                                                                                                                                                                                          |
| 19  | Context window tooltip (removed)                  | — (removed 2026-11-24; replaced by the card's context pie, #16)                                                 | tooltip panel     | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 20  | Questions "All N" list                            | `QuestionStrip`                                                                                                 | menu              | ✓                  | `pages-taskdetails-questions--all-questions-open`                                                                                                                                                                                                                                                                                                                                                                                   |
| 21  | Feedback lightbox                                 | `FeedbackFullScreen`                                                                                            | modal (full)      | ✗ own              | needs `pages-taskdetails--feedback-lightbox-open`, `pages-taskdetails--feedback-lightbox-form`                                                                                                                                                                                                                                                                                                                                      |
| 22  | Range comment popover (AREQ card)                 | `SelectionComment`                                                                                              | dialog            | ✓                  | `changes-areq-card--range-comment-open`, `changes-areq-card--comment-on-selection`                                                                                                                                                                                                                                                                                                                                                  |
| 23  | Range comment popover (diff)                      | `SelectionComment`                                                                                              | dialog            | ✓                  | `changes-files-panel--range-comment-open`                                                                                                                                                                                                                                                                                                                                                                                           |
| 24  | Changed-files list dropdown                       | `ChangedFilesPanel`                                                                                             | listbox           | ✓                  | `changes-files-panel--file-list-open`                                                                                                                                                                                                                                                                                                                                                                                               |
| 25  | Left filter `?` key menu / history results        | `HistorySearch`                                                                                                 | listbox           | ✓                  | needs `components-workspacesidebar--filter-help-open`                                                                                                                                                                                                                                                                                                                                                                               |
| 26  | Right filter `?` key menu                         | changes sidebar filter                                                                                          | listbox           | ✓                  | `changes-sidebar--manager-filter-shortcuts` (confirm it opens the menu)                                                                                                                                                                                                                                                                                                                                                             |
| 27  | Terminal links menu                               | `TerminalLinksMenu`                                                                                             | menu              | ✓                  | needs `pages-taskdetails--terminal-links-menu-open`                                                                                                                                                                                                                                                                                                                                                                                 |
| 28  | Identifier actions menu (linkified text)          | `LinkifiedText`                                                                                                 | menu              | ✓                  | needs `task-details-activitytimeline--identifier-menu-open`                                                                                                                                                                                                                                                                                                                                                                         |
| 29  | Activity row context menu                         | `ActivityRows`                                                                                                  | menu              | ◐ weak border      | needs `task-details-activitytimeline--row-menu-open`                                                                                                                                                                                                                                                                                                                                                                                |
| 30  | Jump to latest button                             | `ActivityFeed` (`.af-jump`)                                                                                     | floating button   | ✓                  | `pages-taskdetails--streaming-feed` (its play scrolls up and waits for the count)                                                                                                                                                                                                                                                                                                                                                   |
| 31  | LLM toolbar menu                                  | `TrafficToolbar`                                                                                                | menu              | ◐ weak border      | needs `components-llmtraffic-rawllmview--toolbar-menu-open`                                                                                                                                                                                                                                                                                                                                                                         |
| 32  | LLM row menu                                      | `LlmTrafficView`                                                                                                | menu              | ✗                  | needs `components-llmtraffic-rawllmview--row-menu-open`                                                                                                                                                                                                                                                                                                                                                                             |
| 33  | LLM / terminal tooltips                           | `TerminalPanel`, `LlmTrafficTab`                                                                                | tooltip           | ✗ own              | needs `pages-taskdetails--raw-llm-tooltip` (or fold into POP-25)                                                                                                                                                                                                                                                                                                                                                                    |
| 34  | Message composer completion                       | — (not mounted; the composer's completion is scheduled with `autocomplete-vm`)                                  | listbox (upward)  | ✓                  | needs `task-details-instructionscard--composer-completion-open`                                                                                                                                                                                                                                                                                                                                                                     |
| 35  | Models dropdown                                   | `ModelsDropdown`                                                                                                | combobox          | ✓                  | `common-modelsdropdown--default`, `common-modelsdropdown--multiple-models`, `common-modelsdropdown--arena-mode`, `common-modelsdropdown--compact`, `common-modelsdropdown--empty` (`--default` and `--arena-mode` open the list)                                                                                                                                                                                                    |
| 36  | Arena mode picker                                 | — (`ArenaModePicker` removed 2026-11-26: the modes are `ModelsDropdown`'s ⚔ options)                           | radio group       | —                  | `common-modelsdropdown--arena-mode`                                                                                                                                                                                                                                                                                                                                                                                                 |
| 37  | Select (tom-select)                               | `TomSelect`                                                                                                     | listbox           | ✗                  | needs a story of an open select inside `task-feed-launchoptionsmodal--default`                                                                                                                                                                                                                                                                                                                                                      |
| 38  | Dashboard filter dropdown                         | `TaskFeedHeader`                                                                                                | listbox           | ✓                  | needs `pages-dashboard--filter-open`                                                                                                                                                                                                                                                                                                                                                                                                |
| 39  | Executor summary popover                          | `ExecutorSummary`                                                                                               | panel             | ✓                  | `components-layout-executorsummary--multi-os-open`, `--all-unavailable-open` (open); `--multi-os` etc. (closed)                                                                                                                                                                                                                                                                                                                     |
| 40  | Channel settings row menu                         | — (`ChannelSettings` removed 2026-11-26 (no route rendered it); to be built, settings.md §2.6)                  | menu              | —                  | none until the page exists                                                                                                                                                                                                                                                                                                                                                                                                          |
| 41  | Account menu (removed)                            | — (`AccountMenu` removed 2026-11-26 (no route rendered it); its entries move to the hamburger menu, TOP-36)     | menu              | —                  | none                                                                                                                                                                                                                                                                                                                                                                                                                                |
| 42  | Notification panel (removed)                      | — (removed 2026-11-24; replaced by the status bar's inbox, #13)                                                 | drawer            | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 43  | Global search panel (removed)                     | — (removed 2026-11-24; replaced by the search completion, #10)                                                  | modal             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 44  | Feedback inbox (removed)                          | — (removed 2026-11-24; replaced by the inbox list, #13, and the questions strip, #20)                           | panel             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 45  | Tooltip                                           | `Tooltip`                                                                                                       | tooltip           | ✗                  | `common-tooltip--default`, `common-tooltip--on-icon-button`, `common-tooltip--long-content`, `common-tooltip--position-top`, `common-tooltip--position-bottom`, `common-tooltip--position-left`, `common-tooltip--position-right`, `common-tooltip--position-auto`, `common-tooltip--narrow-width`, `common-tooltip--custom-content`, `common-tooltip--with-delay`, `common-tooltip--multiple-tooltips`, `common-tooltip--disabled` |
| 46  | Toasts                                            | `Toast`                                                                                                         | toast             | ✗                  | `components-ui-toast--info-toast`, `components-ui-toast--success-toast`, `components-ui-toast--error-toast`, `components-ui-toast--with-actions`, `components-ui-toast--long-message`, `components-ui-toast--multiple-toasts`                                                                                                                                                                                                       |
| 47  | Advanced Launch                                   | `LaunchOptionsModal`                                                                                            | modal             | ◐ xl               | `task-feed-launchoptionsmodal--default`, `task-feed-launchoptionsmodal--with-extras`; needs `pages-home--advanced-launch-open` (Send to section)                                                                                                                                                                                                                                                                                    |
| 48  | Export dialog (removed)                           | — (removed 2026-11-24; replaced by the Share popup's Download, #8)                                              | modal             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 49  | LLM request detail (removed)                      | — (removed 2026-11-24; the LLM view shows each request, #31/#32)                                                | modal             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 50  | Output inspection                                 | `OutputInspectionModal`                                                                                         | modal             | ✗                  | `task-details-outputinspectionmodal--simple-stdout`, `task-details-outputinspectionmodal--mixed-stdout-stderr`, `task-details-outputinspectionmodal--long-output`, `task-details-outputinspectionmodal--binary-content`, `task-details-outputinspectionmodal--empty-output`, `task-details-outputinspectionmodal--build-failure`, `task-details-outputinspectionmodal--signal-terminated`                                           |
| 51  | Timeline search                                   | `TimelineSearchOverlay`                                                                                         | floating bar      | ✗                  | `task-details-timelinesearchoverlay--active-with-matches`, `task-details-timelinesearchoverlay--no-matches`, `task-details-timelinesearchoverlay--with-error`, `task-details-timelinesearchoverlay--all-options-enabled`, `task-details-timelinesearchoverlay--long-query`, `task-details-timelinesearchoverlay--searching`                                                                                                         |
| 52  | Conversation search (removed)                     | — (removed 2026-11-24; replaced by the timeline search, POP-33, and the search completion, #10)                 | modal             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 53  | Sub-session menu (removed)                        | — (removed 2026-11-24; replaced by the progress popup's Sessions view, #3, and the session graph dropdown, #6)  | menu              | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 54  | Channel onboarding wizard                         | — (`ChannelOnboardingWizard` removed 2026-11-26 (no route rendered it); to be built, POP-38)                    | modal             | —                  | none until a page opens it                                                                                                                                                                                                                                                                                                                                                                                                          |
| 55  | Workspace template picker                         | `WorkspaceTemplatePicker`                                                                                       | modal             | ◐ xl               | `components-workspacetemplatepicker--default`, `components-workspacetemplatepicker--with-selection`, `components-workspacetemplatepicker--empty`, `components-workspacetemplatepicker--load-error`, `components-workspacetemplatepicker--applied-by-server`, `components-workspacetemplatepicker--not-hosted-falls-back-to-cli`                                                                                                     |
| 56  | Recorded changes overlay + confirms               | `SnapshotBrowser` (in `TaskDetailsPageView`)                                                                    | modal             | ◐ xl               | `task-details-snapshotbrowser--default` (inline); needs `pages-taskdetails--recorded-changes-open`                                                                                                                                                                                                                                                                                                                                  |
| 57  | Milestones viewer (removed)                       | — (removed 2026-11-24; a progress bar opens the progress viewer, #3/#4)                                         | modal             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 58  | Semantic search panel (removed)                   | — (removed 2026-11-24; no spec places it)                                                                       | modal             | —                  | —                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| 59  | File context selector                             | — (`FileContextSelectorPanel` removed 2026-11-26 (no route rendered it); to be built, CARD-28)                  | modal             | —                  | none                                                                                                                                                                                                                                                                                                                                                                                                                                |
| 60  | Tool configuration panel                          | — (`ToolConfigurationPanel` removed as unreferenced; `tool-configuration-vm` is scheduled to mount with a View) | modal             | ✗                  | not mounted, no story                                                                                                                                                                                                                                                                                                                                                                                                               |
| 61  | Step-up prompt                                    | `StepUpPrompt`                                                                                                  | modal             | ✓                  | needs `components-dataaccess-stepupprompt--open`                                                                                                                                                                                                                                                                                                                                                                                    |
| 62  | Live session card confirm                         | `LiveSessionCard`                                                                                               | modal             | ✓                  | needs `pages-dashboard--stop-session-confirm`                                                                                                                                                                                                                                                                                                                                                                                       |
| 63  | API key dialogs (create, reveal, revoke)          | `PortalApiKeyManager`, `ApiKeyManager`                                                                          | modal             | ◐ xl               | `pages-portal--api-keys` (closed); `pages-portal--api-keys-create-modal-open`, `pages-portal--api-keys-key-created`, `pages-portal--api-keys-revoke-modal-open`                                                                                                                                                                                                                                                                     |
| 64  | Team invite modal                                 | Platform `MembersTable`                                                                                         | modal             | —                  | `platform-portal-team-memberstable--invite-modal-open`, `platform-portal-team-memberstable--invite-modal-with-error`                                                                                                                                                                                                                                                                                                                |
| 65  | Session timeline scrubber popups (shared session) | `SessionTimelineScrubber`                                                                                       | panel             | ✗                  | `task-details-sessiontimelinescrubber--default`, `--with-branch-points`; still mounted by the shared session's follower seek control (`SharedSessionTimeline`), to move onto `ActivityStrip` (#11)                                                                                                                                                                                                                                  |

## 3. Layout and density

- **POP-41** At 900 px every anchored popup fits (width clamped, POP-7) and
  every modal leaves ≥ 16 px margins; at 1280–1920 popups keep their scale
  width (they do not grow with the viewport) and modals keep their size
  class.
- **POP-42** A popup's first row aligns with its trigger's text start
  (± 4 px) when it opens below a text trigger (workspace, search), so the
  eye does not jump.
- **POP-43** Vertical economy in menus: no more than 8 px of padding above
  the first and below the last row; no empty header rows.

## 4. Typography

- **POP-44** POP-6 for every popup; POP-21/POP-22 for every modal; mono only
  for code, identifiers, keycaps and commands; no text below 11 px.

## 5. Colour and contrast

- **POP-45** Text in popups ≥ 4.5:1 on `--surface-popup` (dark
  `--text-muted` is 2.39:1 there today — fail WUI-HF-4); links and brand
  text at AA on the popup surface.
- **POP-46** Boundaries per POP-2; focus rings ≥ 3:1 on the popup surface.
- **POP-47** Popups use tokens only: no `bg-gray-850`, `bg-gray-700`,
  `border-cyan-500/50`, `border-white`, `text-cyan-400`, `text-black` on a
  cyan fill; status colours from `--status-*`.

## 6. Interaction states

- **POP-48** Targets: rows ≥ 28 px, buttons ≥ 28 px (32 px in dialogs),
  close buttons 28 px, steppers and toggles ≥ 24 px (WUI-HF-7).
- **POP-49** POP-9 states in every list; POP-15 to POP-18 keyboard and focus
  in every popup; one popup family open at a time.
- **POP-50** Motion per POP-24 and WUI-HF-11/12: 100–150 ms, none under
  reduced motion, no bounce, no blur animations.

## 7. Themes

- **POP-51 Dark:** popups separate from the chrome blue by the strengthened
  border or a lighter popup fill (POP-2); the shadow is visible against the
  near-black page; no glow.
- **POP-52 Light:** popups are white on white — the border (≥ 3:1 or the
  reference #8a94a6) and the shadow carry the edge; backdrops lighter
  (slate at 30 %); toasts and tooltips follow the theme (no dark toast in
  light unless the inverse-chip choice of POP-25 is taken for both themes).
- **POP-53** The same popup in both themes differs only in colour.

## 8. Anti-patterns that fail the review

- A popup whose edge you have to hunt for (the operator's complaint).
- A call-site override of the shared surface (border, radius, shadow,
  blur), or a popup that does not use it at all.
- Different radii, paddings or item sizes between popups that sit side by
  side in one group capture.
- A popup clipped by a scrolling parent, opening off-screen, or covering
  its own trigger; two popups open at once.
- A centred modal where an anchored popup is specified (the progress popup,
  the search, the model dialog).
- Escape that does nothing, focus lost to `<body>` after closing, a dialog
  without a visible focus ring.
- 9–10 px text, uppercase 10 px labels, mono for menu labels.
- Hard-coded Tailwind colours; emoji status icons in toasts.
- Toasts over the top bar; tooltips with the browser's native look beside
  styled ones.

## 9. Review groups and captures

Groups: **`popups`** (owned here), `states-modals`, `components`
(tooltips and toasts across contexts), `themes`.

The `popups` group: one reviewer sees, side by side at **1280 and 1600,
dark and light**, every row of the inventory (2.9) that has a story, the
popup open: the top-bar popups (#1–#12), the status-bar popups (#13–#14),
the instruction card's popups (#15–#18), the questions list and the
lightbox (#20–#21), the right sidebar's popovers (#22–#26), the feed and LLM menus (#27–#33), the composer and launch pickers (#34–#37), and the
modals (#47–#59). The legacy unmounted rows (#41–#44, #48, #52, #53, #60
and #65) are captured once, dark at 1280, and judged only for "matches the
shared look, or retire".

`states-modals` (every state of each modal at 900, 1280, 1920, dark and
light): `task-feed-launchoptionsmodal--default`,
`task-feed-launchoptionsmodal--with-extras`,
`task-details-outputinspectionmodal--mixed-stdout-stderr`,
`task-details-outputinspectionmodal--long-output`,
`task-details-outputinspectionmodal--binary-content`,
`task-details-outputinspectionmodal--empty-output`,
`task-details-timelinesearchoverlay--active-with-matches`,
`task-details-timelinesearchoverlay--with-error`,
`components-workspacetemplatepicker--with-selection`,
`components-workspacetemplatepicker--load-error`,
`pages-taskdetails--model-dialog`, `pages-taskdetails--model-switch-fails`.

`components`: `common-tooltip--on-icon-button`, `common-tooltip--long-content`,
`common-tooltip--position-auto`, `components-ui-toast--multiple-toasts`,
`components-ui-toast--with-actions`, `components-ui-toast--error-toast`,
`common-modelsdropdown--multiple-models`, `common-modelsdropdown--arena-mode`.

**Needs a popup-open story**: every "needs" id in the inventory table
(2.9). The highest-value ones first, because the operator named popups the
weakest area: `shell-top-bar--hamburger-open`,
`shell-top-bar--priority-menu-open`, `pages-taskdetails--share-menu-open`,
`pages-taskdetails--open-in-ide-menu-open`, `shell-top-bar--strip-popup-moment`,
`shell-top-bar--status-bar-inbox-open`,
`shell-top-bar--status-bar-all-shortcuts-open`,
`pages-taskdetails--context-popup`, `pages-taskdetails--account-popup`,
`pages-taskdetails-questions--all-questions-open`,
`pages-taskdetails--feedback-lightbox-open`,
`pages-home--advanced-launch-open`, `common-modelsdropdown--default` (open),
`task-details-activitytimeline--row-menu-open`,
`components-llmtraffic-rawllmview--toolbar-menu-open`,
`components-workspacesidebar--filter-help-open`,
`pages-taskdetails--terminal-links-menu-open`. Popups opened in a story's
own frame need a frame tall enough to show them (≥ 640 px).

**Critical ids** (per-requirement pass/fail in every report): POP-1, POP-2,
POP-3, POP-4, POP-6, POP-8, POP-11, POP-12, POP-15, POP-17, POP-19, POP-20,
POP-25, POP-27, POP-45.

**Target rating ≥ 8/10. Stop when** the `popups` group shows one surface
(same fill, border, radius, shadow, padding and type) across every captured
popup in both themes, the critical ids pass, the highest-value popup-open
stories exist and pass, and the remaining notes are minor or subjective; or
after 4 rounds, escalate to the operator with the before/after group sheet.
