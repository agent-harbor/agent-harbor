<!-- cspell:words AREQ AREQs Codex composer's ux-home contextwindowindicator drafttaskcardview instructionscard launchoptionsmodal modelsdropdown recognisable savestatus taskdetails taskfeed voicepanel insturction -->

# The instruction card — design brief

**Prefix:** `CARD` · **Surface:** (e) of the campaign plan · **Inherits:**
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria),
[Design-System.md](../Design-System.md),
[Theme-Dark-NeonCyan.md](../Theme-Dark-NeonCyan.md),
[Theme-Light-Figma.md](../Theme-Light-Figma.md). It sits under the central
column, so it is reviewed with [activity-feed.md](activity-feed.md) and
[center-views.md](center-views.md), and its popups with
[modals-and-popups.md](modals-and-popups.md).

**Implements:**
[TDP-AREQ24](../../WebUI-Task-Details-Page.md#tdp-areq24-the-instructions-cards-bottom-row-the-view-switch-the-indicator-group-and-the-composer-buttons)
(the bottom row: GUI / TUI / LLM, the centred indicator group, the
composer buttons, the model dialog, the drop order, the stable position),
[TDP-AREQ4](../../WebUI-Task-Details-Page.md#tdp-areq4-no-instructions-card-under-the-terminal)
(only the bottom row in TUI and LLM; voice input and the read-back),
[TDP-AREQ11](../../WebUI-Task-Details-Page.md#tdp-areq11-switching-gui-and-tui-is-a-visibility-swap)
and
[TDP-AREQ16](../../WebUI-Task-Details-Page.md#tdp-areq16-switching-the-center-view-leaves-the-sidebars-alone)
(a switch keeps the draft and the sidebars),
[WPAR-AREQ1](../../WebUI-PRD.md#wpar-areq1) (spend and rate, the cost
popup), [WPAR-AREQ2](../../WebUI-PRD.md#wpar-areq2) (the context pie and
its breakdown), [WPAR-AREQ3](../../WebUI-PRD.md#wpar-areq3) (the runway and
Switch Account in the spend popup),
[WUI-AREQ2](../../WebUI-PRD.md#wui-areq2-popups-stand-out-from-the-page)
(popups stand out),
[Session-Viewer-Status-Bar.md → Segments](../../Session-Viewer-Status-Bar.md#segments)
and [→ Popups](../../Session-Viewer-Status-Bar.md#popups) (the order and
the popups shared with the TUI; SVSB-AREQ1, SVSB-AREQ11),
[Prevented-Halts-Metric.md](../../Prevented-Halts-Metric.md),
[WebUI-PRD.md → Task Entry Card (InstructionsCard)](../../WebUI-PRD.md#task-entry-card-instructionscard)
(the draft card of the dashboard and new-task page: agent selector,
save status, options, Go),
[WebUI-PRD.md → Optimistic UI for Draft Auto-Save](../../WebUI-PRD.md#optimistic-ui-for-draft-auto-save),
the Instructions Card of
[WebUI-PRD.md → Task Details Page](../../WebUI-PRD.md#task-details-page)
(forking, the context indicator), and
[Voice-Read-Back.md](../../Voice-Read-Back.md).

**Code today:** `webui/shared/src/components/task-details/InstructionsCard.tsx`
(the card: text area, validation, attachments slot, the bottom row
`[leading] [center] [right controls]` with container queries, options `≡`,
Go/Stop, save status, fork-point label),
`webui/app/src/pages/task-details/TaskDetailsPageView.tsx` (`viewSwitch`,
`VerbosityControl`, `modelSegment`, `usageGroup`, `spendByModel`,
`composerControls`, `attachmentChips`, `watchOnlyToggle`,
`instructions-card-host`), `webui/shared/src/components/task-details/StatusRowChips.tsx`
(the chip group, the cost, context and account popups),
`TaskHealthChips.tsx` (halts prevented, changes recorded),
`ModelSwitchDialog.tsx`, `VoicePanel.tsx`,
`webui/shared/src/components/task-feed/draft/` (`DraftTaskCard*`,
`SaveStatus`, `LaunchOptionsModal`), `components/common/ModelsDropdown`.

**Measured today** (`pages-taskdetails--recorded-codex-gui`, dark, both
sidebars open; `~/wt/.tmp-ux-home/dc-center/probe-widths.mjs`):

| Size | Card width | Card height | Bottom row | Indicator group                                                                                            | Text area font     |
| ---- | ---------- | ----------- | ---------- | ---------------------------------------------------------------------------------------------------------- | ------------------ |
| 900  | 352        | 123         | 43         | hidden (`display: none`)                                                                                   | 11 px mono, 3 rows |
| 1280 | 492        | 123         | 43         | **hidden**                                                                                                 | 11 px mono         |
| 1600 | 652        | 123         | 43         | shown, 113 px (model · spend · pie)                                                                        | 11 px mono         |
| 1920 | 812        | 123         | 43         | shown; with halts it overlaps Attach and Record (`pages-taskdetails--multi-model-spend`, `--model-dialog`) | 11 px mono         |

The Go label is 10 px mono at `--text-muted` (#475c85, 3.0:1) while
disabled; the view tabs are 12 px mono; the verbosity control is a native
`<select>` of 103 × 24 px in the bottom row.

## 1. Purpose and top workflows

The card is how the operator talks to the focused session and how they read
its vital signs at a glance. Top workflows:

1. **Send an instruction** to the running or idle agent: type (multi-line),
   attach, speak, then Go (Enter); see it accepted (optimistic, then
   confirmed).
2. **Switch the centre view** between GUI, TUI and LLM without losing
   the draft or moving anything else.
3. **Read the vital signs**: the model, the spend and its rate, the context
   occupancy, halts prevented, changes recorded, and open their popups to
   dig in.
4. **Change the model** (or the agent software, with a confirmation).
5. **Fork** from a point in the feed: the card moves to that point and
   becomes the Fork Instructions composer (sticking to the feed's edge when
   scrolled away) until the fork is sent or cancelled.
6. **Draft a new task** (dashboard, new-task page): pick agents and models,
   options, see the draft saved, Go.

## 2. Elements and states

### 2.1 Frame

- **CARD-1** On the task page the card is flush with the centre column
  (`flush`: no rounding of its own, the one background, TDP-AREQ23); its
  text area's control edge is the one boundary between it and the feed (no
  rule over it: a rule 9 px above the field doubled that edge;
  Design-System.md, "Borders"). Collapsed to its bottom row (CARD-4), where
  there is no field, one subtle 1 px rule separates it from the view above. In the
  standalone contexts (dashboard draft, new-task page, the fork point in
  the feed) the card itself is the input: one frame with the shared radius,
  the input fill and the ≥ 3:1 control edge (brand with the focus ring while
  typing, the error edge with a validation error), and nothing inside it
  draws a second edge — the text area has no frame of its own and the agent
  picker (`ModelsDropdown` `compact`) and the toolbar selects and buttons
  are ghosts with a hover fill (Design-System.md, "Borders": three strong
  frames 8–13 px apart before). In both looks exactly one control edge
  surrounds the text. The two looks are intentional and documented, not
  accidents of two code paths.
- **CARD-2** The text area is visibly an input in both themes: either a
  field boundary of ≥ 3:1 against its surroundings, or a clear focus state
  (CARD-40) plus a placeholder that reads as an instruction ("Message the
  agent…", "Describe the task…"), never the only label (it has an
  accessible name).
- **CARD-3** The card's total height on the task page at rest (empty, GUI)
  is ≤ 104 px (today 123 px: a 3-row 54 px text area plus a 43 px bottom
  row); the text area grows with its content up to 40 % of the viewport
  height, then scrolls inside with the quiet scrollbar.
- **CARD-4** In TUI and LLM the card is only its bottom row (TDP-AREQ4),
  ≤ 40 px high; switching back restores the text area with the draft intact
  (TDP-AREQ11), with no height animation under reduced motion.

### 2.2 The view switch (left end)

- **CARD-5** A segmented control of exactly three options, labelled
  **GUI**, **TUI**, **LLM** (TDP-AREQ24), in that order, as one
  recognisable control (the shared `.segmented`): an edgeless track fill
  (≥ 1.2:1 against the surface under it), the selected segment filled with a
  distinct brand-tinted background, edged by a 1 px brand hairline (≥ 3:1
  against the track) and a text colour and weight change (not colour
  alone), each segment ≥ 28 px high. The track has no edge of its own: a
  track edge around the edged segment drew two edges 3 px apart. The GUI
  segment reads `[[E] GUI]`: the GUI style box (its own target, opening the
  GUI style menu from the box; activity-feed-gui.md FST-B-25, FST-B-43)
  sits in front of the label (operator, 2026-11-24: "In the [GUI [C/E/etc]] button, let's move the [C/E/etc] part in front of the label"), and the segment's width does not
  change between styles, so TUI and LLM never move.
- **CARD-6** It is a real tablist: ←/→ move, the selected one has
  `aria-selected`, each has a tooltip naming the view ("GUI: the
  conversation and the agent's activity", "TUI: the agent's own terminal",
  "LLM: the session's LLM traffic").
- **CARD-7** LLM unavailable (no traffic captured,
  [LLM-Traffic-Sources.md](../../LLM-Traffic-Sources.md)) is a disabled
  segment that still shows its label and gives the reason in its tooltip;
  it never disappears.
- **CARD-8** The verbosity control (GUI only; AFP-AREQ4), if it stays in
  this row, follows the switch as a compact non-native control (a menu
  button showing the level's name, or a small segmented control), ≤ 28 px
  high, and is the first item dropped (before the indicator group) when the
  row is too narrow, moving into a menu; a native `<select>` fails.

### 2.3 The centred indicator group

The order is model · spend · rate · context · halts prevented · changes
recorded (TDP-AREQ24, SVSB segments): `[ <model> | <spend> <rate> ◔ ]`
`[ N halts prevented ]` `[ N changes recorded · S ]`.

- **CARD-9** The group is centred in the row and its bounding box is the
  same (± 1 px) in GUI, TUI and LLM at 1280, 1600 and 1920 (TDP-AREQ24
  stable position): the composer slot keeps its width in every view.
- **CARD-10** **The group is visible at 1280 with both sidebars open.**
  Today it is hidden below a 540 px card and the card is 492 px at 1280, so
  the operator sees no model, spend or context at the most common size.
  The row must fit at least `[ model | spend ◔ ]` from a 440 px card (the
  verbosity control moves to a menu, the rate drops first; CARD-14).
- **CARD-11** The chips share the WebUI's chip look: one radius, one
  height (24–28 px), one subtle border ≥ 3:1 where the chip is the only
  cue that it is clickable, internal dividers between segments of the first
  chip, and the same font (UI sans for words, tabular mono only for
  figures). Today the chips are all mono and the model reads as code.
- **CARD-12** **Model**: the friendly name ("GPT 5.1 Codex"), with the
  provider/model mark of [activity-feed.md](activity-feed.md) (FEED-11) at
  12–16 px before it; tooltip: friendly name, full id, "Change the session's
  model"; truncates with an ellipsis at ≤ 160 px. When the server does not
  list models (`pages-taskdetails--model-not-listed`) it is plain text, not
  a button, and does not look clickable (no hover fill, no pointer).
- **CARD-13** **Spend and rate**: `$0.41` (or `~$0.41` estimated) and
  `$1.80/h`, separately (WPAR-AREQ1), tabular figures; the rate is muted.
  **Context pie**: a 14–16 px pie whose fill shows occupancy, with the
  warning (≥ 60 %) and danger (≥ 80 %) colours **and** a shape cue at
  danger (a notch or outline), its figure only in the tooltip ("62 % of
  200k context") (WPAR-AREQ2).
- **CARD-14** Drop order as the card narrows (TDP-AREQ24): changes
  recorded first, then halts prevented, then the rate, then the whole group;
  the row never wraps, clips or overlaps (today at 1920 with halts the
  group overlaps the Attach and Record buttons: fails). The breakpoints
  are the code's container queries; the spec's figures (680 / 540 px) and
  the code's (960 / 740 / 600 / 540 px) must agree (spec audit).
- **CARD-15** `N halts prevented` and `N changes recorded · S` have no
  symbol before N (TDP-AREQ24), are shown only when their condition holds
  (halts > 0; snapshots enabled, SVSB-AREQ1), and are buttons with a
  tooltip naming what they open (the halts popup, SVSB-AREQ19; the
  recorded-changes browser).

### 2.4 The popups and the model dialog

- **CARD-16** Every popup (cost, context, account/runway inside cost) and
  the model dialog is anchored to its chip, opens upward (the card is at
  the bottom), stays inside the viewport at 900–1920 with ≥ 8 px margins,
  and uses the shared popup surface (WUI-AREQ2, SVSB-AREQ11): one elevation,
  one border, one radius, one padding scale, one type scale with the other
  popups of the shell.
- **CARD-17** **Cost popup** (`pages-taskdetails--multi-model-spend`):
  Show real cost toggle, real and API-equivalent figures, the rate with its
  sparkline, the breakdowns by role, token kind and account, and **By model,
  with the sub-agents** (TDP-AREQ24). Section headings are one style
  (11–12 px small caps or semibold, ≥ 4.5:1), figures are right-aligned
  tabular, labels in the UI sans (today the popup is all mono, 11–12 px,
  with sub-lines in `--text-muted` under 4.5:1). Its height is ≤ 70 % of the
  viewport; longer content scrolls inside. The toggle is the shared
  checkbox/switch, not a native checkbox.
- **CARD-18** **Context popup** (WPAR-AREQ2): the usage rows at once, then
  the files in context with line ranges, with loading, stale (Refresh),
  estimated (`~`) and error states; a progress bar or pie matching the chip.
  No story opens it today (see Missing).
- **CARD-19** **Account / runway** inside the cost popup (WPAR-AREQ3):
  the runway figure, the account rows and **Switch Account** as a real
  button; the account picker uses the shared list style.
- **CARD-20** **Model dialog** (`pages-taskdetails--model-dialog`,
  `--model-dialog-agent-switch`, `--model-switch-fails`): a title, the
  agent software as a segmented control with "(current)", the models as a
  list of selectable rows (friendly name, muted id, "current") using the
  shared radio/option style (today native blue radios), Cancel and the
  primary action. The agent-switch confirmation states that the session
  stops and resumes and that tool-history fidelity may be lost, in plain
  prose ≤ 75 ch, with a primary "Switch and restart" and Cancel. A refused
  switch shows the error inline in the dialog in `--status-error` with the
  reason, and the dialog stays open.
- **CARD-21** Popups close on Escape and outside click, return focus to
  their chip, trap Tab while modal (the dialog), and are fully operable by
  keyboard (arrows in lists).

### 2.5 The composer controls and Go (right end)

- **CARD-22** In GUI the right end holds, in this order: Attach, Record a
  voice message, Launch options, then **Go** (TDP-AREQ24). Each icon button
  is ≥ 28 × 28 px (today 28 px: keep), uses the shared icon-button states
  (CARD-41) and has a tooltip and an accessible name. The options glyph is a
  recognisable icon (sliders or a gear), not the text glyph `≡`.
- **CARD-23** **Go** is the primary action: the shared primary button style
  (filled brand in both themes when enabled), label "Go" or "Send" at
  ≥ 12 px (today 10 px), with the Enter hint as a tooltip or a muted kbd
  glyph; while submitting it shows a spinner without changing width. While
  the agent works, **Stop** (a stop glyph and the word, the danger or
  neutral style, not the brand style) takes Go's place when the text area
  is empty; once the operator types, Go returns as the primary action and
  sends the instruction as queued (CARD-33), and Stop stays beside it as a
  secondary button, so neither pointer nor keyboard needs the other's
  action.
- **CARD-24** Disabled Go (empty text) is visibly disabled (≤ 50 % opacity
  or a muted fill) yet its label is ≥ 3:1, with a `not-allowed` cursor and a
  tooltip "Type an instruction first".
- **CARD-25** In TUI the slot holds **Watch only** (an `aria-pressed`
  toggle with a visible pressed state, amber or brand fill plus a glyph or
  the word "On"), right-aligned in the slot; in LLM the slot is empty
  but keeps its width (CARD-9).
- **CARD-26** **Attachments** above the bottom row are chips (file or voice
  glyph, name truncated in the middle, size or duration, a remove `×` with
  a ≥ 24 px target), wrapping to at most two rows, then "+N more". Errors
  ("too large", "type not allowed") are inline in `--status-error` text
  ≥ 12 px (today 10 px `text-red-400`).
- **CARD-27** **Recording a voice message**: the Record button shows the
  recording state by fill, glyph and an elapsed time (not only red), and
  a level meter or pulse that stops under reduced motion. The read-back
  ([Voice-Read-Back.md](../../Voice-Read-Back.md), TDP-AREQ4) replaces the
  text area's content with the corrected transcript, corrections marked
  (underline plus colour), with OK and Cancel; `task-details-voicepanel--*`
  covers the panel's idle, listening, thinking and transcript states.
- **CARD-28** **File context selector** (to be built: the earlier
  `FileContextSelectorPanel` was removed 2026-11-26, no route rendered it;
  the agent's context files are the task page's `ContextFilesPanel`): a
  searchable list with checkboxes in the shared style, each file's token
  cost right-aligned, the budget as a bar with remaining tokens, the
  over-budget state in warning colour and words, keyboard navigation
  (↑/↓, Space toggles, Enter confirms).
- **CARD-29** **Attachments** are the composer's own: Attach adds files,
  each shown as a chip above the bottom row (`attachmentChips`,
  `instructions-attachments`) with its name and a remove button, an error
  stated in the same place. The separate `AttachmentManager` panel (drop
  zone, per-file token estimate, limits), which no route rendered, was
  removed 2026-11-26; a drop zone and stated limits are to be built into
  the chips' row.

### 2.6 States of the card

- **CARD-30 Empty / idle:** placeholder, Go disabled (CARD-24).
- **CARD-31 With text:** Go enabled; Shift+Enter inserts a newline, Enter
  sends (hint in the status bar, TDP-AREQ21); Ctrl+Enter / ⌘+Enter sends and
  stays on the new-conversation page (WHOME-AREQ10) and sends elsewhere. Go's
  tooltip names the keys ("Send (Enter)", or "Send and open (Enter) · Send
  and stay here (Ctrl+Enter / ⌘+Enter)").
- **CARD-32 Submitting / unconfirmed / confirmed**
  (`task-details-instructionscard--submitting`, `--unconfirmed`,
  `--confirmed`): the text clears only when the server accepts it; the
  optimistic user message appears in the feed at once (FEED-20). Today a
  floating yellow pill "Waiting for server confirmation…" and a green
  "Submitted successfully" pill appear above the card: they must not cover
  the feed's last row, use status tokens, and disappear within 2 s
  (confirmed) or stay with a Retry (failed).
- **CARD-33 Agent working** (`--session-processing`): Stop and Go as
  CARD-23 says; typing is still allowed, and an instruction sent now (Go or
  Enter) is queued: it shows as a pending row at the end of the feed and
  the agent receives it when its current turn ends, or at once if the turn
  has already ended. The card says so in the placeholder or a muted note.
- **CARD-34 Disabled** (`--disabled`: the session ended or the viewer has
  no write access): the text area and buttons are disabled with one short
  reason visible in the card ("Session ended — branch to continue", "View
  only"), not only greyed.
- **CARD-35 Blocked** (the agent waits on a question or approval): the card
  says that the agent waits on a question and links to it (the question row
  at the top of the column, TDP-AREQ22); sending a message stays possible.
- **CARD-36 Fork mode** (`--fork-mode`, TDP-AREQ7): while a fork is
  pending the card stands in the feed at the fork point: Fork here moves
  this card (the same instance, moved and not remounted, so the draft, the
  attachments and the caret come along, and focus stays in it) into the
  feed's sticky slot (FST-B-57), and the bottom slot is left empty (the card
  is always on screen, so a "composing above" bar would only repeat it).
  The operator, 2026-11-25: "clicking fork here was supposed to move the
  insturction card to the position where the fork starts [...] If the user
  scrolls the timeline in such a way that the fork instructions composer
  would fall off the screen, it sticks to either the top or the bottom of
  the screen depending in which direction the fork point is [...] I guess
  we need to display the fork instructions label only in this "sticked to
  the edge" state since the fork point is no longer visible on screen. We
  can integrated the label in a better way with the instructions card to
  make sure it looks good when sticked to both edges".
  - **The label is the card's header strip, shown only while stuck**
    (`forkEdge` `top` or `bottom`): a strip across the card's top in the
    elevated fill (`bg-surface-elevated`, the slot's radius), in flow
    above the field, reading **Fork Instructions** (12 px, weight 500,
    primary) **· from 10:42** (secondary; the time of the event the fork
    follows) and **↑** when stuck to the top (the point is above) or **↓**
    at the bottom, after the fork icon tinted `--status-waiting-text`. The
    label is one button: a click scrolls back to the fork point (the
    motion helper's `scrollIntoView`), named "Fork Instructions, from
    10:42: scroll up (down) to the fork point". At the strip's right end a
    24 px × named "Cancel the fork". The same strip reads well at both
    edges: it is the card's top in both, and only the arrow turns. Inline
    (`forkEdge` `inline`) there is no strip: the place says where the fork
    starts. Only the same × stays, alone at the card's top right in a row
    of its own above the field (so it never covers the field), with the
    same name and the same behaviour, because the operator asked that
    "Both indicators should have a button that can be used to dismiss the
    potential fork" (2026-11-25). Docked at the bottom (a fork point chosen on the activity
    strip, with no feed row, or a view other than the GUI) the strip shows
    without an arrow or a click.
  - The placeholder says it continues from the selected moment, and
    sending starts the fork. The card keeps its normal edge: no
    warning-hue border, ring or left bar (the operator, 2026-11-25: "I
    don't quite appreciate the design with the yellow borders for the fork
    instructions"; Design-System.md "Borders" rules 4 and 7); in the feed
    its slot is a hairline panel, with the popup shadow while stuck.
  - The × or Esc in the field (after a completion popup has taken its own
    Esc; the handled Esc does not also leave the page; outside fork mode
    Esc is the page's, as before) cancels the fork: the card returns to the
    bottom with its normal placeholder and send target, and the feed's
    rows are no longer dimmed ([activity-feed-gui.md](activity-feed-gui.md)
    FST-B-57). A polite live region says each move ("Composing a fork from
    10:42"; "Fork cancelled: the composer is back at the bottom").
- **CARD-37 Validation errors** (`--with-validation-errors`): each error as
  text ≥ 12 px in `--status-error` with an icon, next to the field it
  concerns, not only a red chip.
- **CARD-38 Draft save status** (`components-taskfeed-draft-savestatus--*`,
  `components-drafttaskcardview--save-status-*`): unsaved, saving, saved,
  error, each with a glyph and a word ("Draft", "Saving…", "Saved", "Not
  saved — Retry"), ≥ 11 px (today 9 px), the error with a retry action;
  "saving" never pulses under reduced motion.
- **CARD-39 Draft card (dashboard, new-task page)**
  (`components-drafttaskcardview--*`,
  `task-details-instructionscard--{new-task-page,task-feed-*}`): the agent
  selector (`ModelsDropdown`) shows selected agents as chips with −/+/×
  and per-agent counts, a consistent height empty or full, arena modes at
  the top of the list separated by a divider
  (`common-modelsdropdown--{default,multiple-models,arena-mode,compact,compact-arena,empty,single-model}`),
  type-to-filter and arrow keys; the remove-draft `×` is ≥ 24 px and asks
  nothing (undo toast) or confirms when the draft has text.

### 2.7 Autocomplete (WAC-AREQ1..WAC-AREQ8)

The operator, 2026-11-24: "Are all the auto-complete features of the
instructions composer in the old dashboard page migrated to the instructions
composer in the task details and new conversation pages? They should be."
Every composer (this card on the task page, the Manager popup and the home
page, and the dashboard's draft card) has the one field (`ComposerField`) and
the one menu (`AutocompleteMenu`).

- **CARD-56 The menu** opens upward over the field, as wide as the field up
  to 560 px, on the shared popup surface (overlay fill, the ≥ 3:1
  interactive border, 8 px radius, the popups' shadow). Its header names the
  source ("Files", "Workflows", "Agent commands and workflows", "Shell
  commands") and where it completes ("for the new task", "in this
  session"), and, when the menu is at least 520 px wide, the keys (↑↓ choose, Tab complete, Enter
  insert, Esc close) as key caps. At most 256 px of rows, then it scrolls,
  keeping the highlighted row in view.
- **CARD-57 A row** (24 px): the kind's 14 px stroke icon, the label in the
  mono face with the typed characters in semibold heading colour, a muted
  detail (a workflow's or command's description, "added in this session"),
  and the kind as a word at the right end ("file", "folder", "workflow",
  "agent", "shell", "term"). The highlighted row has the brand tint (15 %)
  and the heading text; hover highlights. Stories:
  `task-details-instructionscard--autocomplete-{files,workflows,shell-commands}`
  (new task) and `--autocomplete-session-{files,commands}` (running session).
- **CARD-58 States** in words, never silence: "Searching…" with a spinner
  (no animation under reduced motion), "Nothing matches “…”.", and
  "Completion is unavailable." with the reason and a warning glyph
  (`--autocomplete-loading`, `--autocomplete-empty`, `--autocomplete-unavailable`).
- **CARD-59 Ghost text** at a line's end: the shared continuation at 60 %
  of the muted text, the shortest completion's rest at 80 % of the secondary
  text, in the field's own face so it lines up with the caret; never over
  typed text (`--autocomplete-ghost`).

## 3. Layout and density

- **CARD-42** One row, never wrapped, at every card width from 340 px to
  1100 px: `[view switch] [verbosity?] … [indicator group] … [composer
slot]`. Measured at 900, 1280, 1600, 1920 with both sidebars open, and
  with each sidebar collapsed (`pages-taskdetails--left-collapsed`,
  `--right-collapsed`, `--center-only`).
- **CARD-43** The bottom row is ≤ 40 px high; its controls share one
  vertical centre line (± 1 px) and one height family (28 px controls,
  24–28 px chips).
- **CARD-44** The left edge of the view switch and the right edge of Go
  align with the feed's text column edges (or its gutter) so the card and
  the feed read as one column.
- **CARD-45** Popups: ≤ 420 px wide for the cost and context popups,
  ≤ 520 px for the model dialog, never wider than the viewport minus 16 px.

## 4. Typography

- **CARD-46** The text area uses the prose font of the feed's user messages
  at 14 px (today 11 px mono): what the user types looks like what the feed
  will show. A user may type code; fenced code in the composer may render
  in mono.
  _Done (2026-11-23, activity-feed-gui.md FST-B-45/46):_ Manrope at
  `--content-prose-size` / `--content-prose-line`, the feed's own prose
  tokens.
- **CARD-47** View switch labels 12–13 px (UI sans or mono, one choice
  shared with other segmented controls); chips 12 px; popups 12–13 px body,
  11–12 px section headings; nothing in the card or its popups below 11 px.
- **CARD-48** Figures (spend, rate, tokens, percentages) use tabular
  numbers; currency and unit formats match the TUI's status row
  (`$12.34`, `~$12.34`, `$1.80/h`).

## 5. Colour and contrast

- **CARD-49** All text ≥ 4.5:1 in both themes (the disabled Go label ≥ 3:1
  as an inactive control, WCAG exemption noted but not abused); chip and
  input boundaries that are the only affordance ≥ 3:1; the focus ring ≥ 3:1.
- **CARD-50** Context pie colours: normal (brand or neutral), warning
  ≥ 60 %, danger ≥ 80 % from the status tokens, each ≥ 3:1 against the row.
- **CARD-51** No hard-coded hues (`border-white/[0.1]`, `text-red-400`,
  `bg-yellow-500/20`, `text-amber-300`, `ring-cyan-400`): tokens only.

## 6. Interaction states

- **CARD-40** Text area focus: a visible focus state on the card or the
  field (≥ 3:1 ring or border change), never only a caret.
- **CARD-41** Icon buttons and chips: rest, hover (fill), pressed, focus
  (the focus ring, 3 px `--focus-ring-width`, ≥ 3:1), disabled, and "open" (the chip whose popup is open
  shows a pressed or selected state while open).
- **CARD-52** Keyboard: Tab order is view switch → verbosity → chips (model,
  spend, context, halts, changes) → attach → record → options → Go; the
  status bar lists Enter / Shift+Enter / Esc (TDP-AREQ21), and Ctrl+Enter
  "Send and stay" on the new-conversation page (WHOME-AREQ10); `⌥V` cycles
  verbosity. With the completion menu open, ↑/↓, Tab, Enter and Escape act
  on the menu first (WAC-AREQ4).
- **CARD-53** Motion: popups appear in ≤ 150 ms (fade/scale ≤ 4 %), none
  under reduced motion; no infinite animation in the card while the TUI is
  shown (TDP-AREQ15): the pulsing save status and recording indicator stop.

## 7. Themes

- **CARD-54** Dark and light: the segmented control, chips, Go (enabled,
  disabled, Stop), popups and the model dialog pass §5 in both; in light,
  the brand blue as text (#2881ff, 3.7:1 on white) is not used for small
  text (use the darker `--brand-hover` or a darker token).
- **CARD-55** The flush card has no fill different from the column in
  either theme; the standalone card uses `--surface-card` with a visible
  boundary in light (today's `#e2e8f0` border is 1.2:1: use it only with a
  fill change).

## 8. Anti-patterns that fail the review

- The indicator group missing at 1280 (today) or overlapping the composer
  buttons (today at 1920 with halts).
- The indicators moving when switching GUI / TUI / LLM.
- A wrapped or clipped bottom row at any width.
- 9–11 px text in the composer, Go, save status, attachment errors.
- Native `<select>`, native radios or checkboxes in the row, popups or the
  model dialog.
- A text glyph (`≡`, `⏎`) as the only icon of a button.
- Popups that open downward off-screen, are not anchored, lack a boundary,
  or differ in surface/radius/type from the other popups.
- A disabled state with no reason; a Stop button styled as the primary
  brand action.
- Floating confirmation pills that cover the feed's last row.
- The draft lost on a view switch (TDP-AREQ11).

## 9. Review groups and captures

### `instruction-card` (the primary group for this brief)

Page stories (the bottom row in context), at 900, 1280, 1600, 1920 × dark,
light:

- GUI: `pages-taskdetails--recorded-codex-gui`,
  `pages-taskdetails--default`, `pages-taskdetails--streaming-feed`
  (agent working);
- TUI: `pages-taskdetails--recorded-codex-tui`,
  `pages-taskdetails--terminal-view` (Watch only);
- LLM: `pages-taskdetails--recorded-codex-raw-llm`;
- widths: `pages-taskdetails--left-collapsed`, `--right-collapsed`,
  `--center-only`, `--narrow`;
- popups (also in `popups`): `pages-taskdetails--multi-model-spend` (cost
  popup), `--model-dialog`, `--model-dialog-agent-switch`,
  `--model-switch-fails`, `--model-not-listed`.

Component stories at 1280 × dark, light:

- `task-details-instructionscard--{autocomplete-files,autocomplete-workflows,autocomplete-shell-commands,autocomplete-session-files,autocomplete-session-commands,autocomplete-loading,autocomplete-empty,autocomplete-unavailable,autocomplete-ghost,send-and-stay}`
- `task-details-instructionscard--{session-idle,session-with-text,session-processing,submitting,unconfirmed,confirmed,disabled,fork-mode,long-text,with-validation-errors,save-unsaved,save-saving,save-saved,save-error,context-low,context-medium,context-high,full-featured-session,new-task-page,task-feed-empty,task-feed-ready,task-feed-multi-model,task-feed-arena-mode,full-featured-task-feed,with-remove-button}`
- `components-drafttaskcardview--{empty-draft,with-prompt,fully-configured,multiple-models,arena-mode,with-options-open,submitting,save-status-unsaved,save-status-saving,save-status-saved,save-status-error,with-validation-errors,long-prompt,selected}` (the one story file of `DraftTaskCardView`; `Components/DraftTaskCard`, a second file of the same component, was merged into it 2026-11-27)
- `components-taskfeed-draft-savestatus--{unsaved,saving,saved,save-error}`
- `task-details-voicepanel--{idle,listening,thinking,with-transcript}`
- `common-modelsdropdown--{default,empty,single-model,multiple-models,arena-mode,compact,compact-arena}`
- `task-feed-launchoptionsmodal--{default,with-extras}` (also in `popups`)

### `popups`

The cost popup, the model dialog (three steps), and the proposed context,
account and halts/changes captures, side by side with every other popup of
the shell ([modals-and-popups.md](modals-and-popups.md)).

### `components`

The chips with the top bar's chips and the status bar's; the model chip's
mark with the feed's model marks; the segmented control with the other
segmented controls (the model dialog's agent switch, the changes sidebar's
toggles); the icon buttons with the top bar's.

### Missing stories (needed for this brief)

- `pages-taskdetails--context-popup` (play: click the pie), CARD-18.
- `pages-taskdetails--spend-popup-account` (the runway and Switch Account
  inside the cost popup), CARD-19.
- `pages-taskdetails--indicators-all` (halts > 0 and snapshots enabled, so
  all three chips show) at 1600 and 1920, CARD-14, CARD-15.
- `pages-taskdetails--composer-with-attachments` (two files and a voice
  clip, one error), CARD-26.
- `pages-taskdetails--composer-recording` (play: press Record), CARD-27.
- `pages-taskdetails--composer-read-back` (the voice read-back in the
  card), CARD-27.
- `pages-taskdetails--composer-focused-with-text` and
  `--composer-submitting` in the page, CARD-31, CARD-32.
- `pages-taskdetails--card-session-ended` (disabled with a reason) and
  `--card-blocked-on-question`, CARD-34, CARD-35.
- `pages-taskdetails--card-fork-mode` (a pending fork: the card inline at
  its fork point, no label, only its ×), `--card-fork-stuck-top` and
  `--card-fork-stuck-bottom` (scrolled away: stuck to each edge with the
  "Fork Instructions · from HH:MM ↑/↓" strip) and
  `pages-taskdetails--card-fork-dismissed` (cancelled with the strip's ×:
  back at the bottom, normal), CARD-36.
- `pages-taskdetails--verbosity-menu-open` (once the control is not
  native), CARD-8.
- The standalone `task-details-instructionscard--*` stories render the
  older card (with `ModelsDropdown` and a percentage context ring), not the
  task page's bottom row: either a `task-details-instructionscard--page-bottom-row-{gui,tui,raw-llm}`
  set, or the page stories above are the only reference for the row.

### Target and stop criteria

- **Target rating ≥ 8/10** for `instruction-card` and for this surface's
  share of `popups` and `components`.
- **Hard gates:** CARD-9 (stable group position), CARD-10 (group visible at
  1280), CARD-14 (no wrap, clip or overlap at any width), CARD-23 and
  CARD-46/47 (no text below 11 px; Go ≥ 12 px; composer 14 px), CARD-16
  (popups anchored, on the shared surface), no native form controls.
- **Exit** when the rating is ≥ 8 with only minor or subjective notes and
  every state of §2.6 has been seen in a capture in both themes.
- **Escalate** to the operator after 4 rounds, or when a fix changes a spec
  decision (the chip order, the drop order, what the slot holds per view,
  the verbosity control's place).
- Findings are fixed in `InstructionsCard.tsx`, `StatusRowChips.tsx`, the
  shared chip, segmented-control, icon-button and popup tokens, and the
  whole group is re-captured.
