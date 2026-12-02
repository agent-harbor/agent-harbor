<!-- cspell:words cardless lightbox asker feedbackbadge feedbackinbox feedbackrequestcard feedbackresponse recognisable recognisably taskdetails -->

# Feedback: questions, forms, the lightbox (brief)

Surface (g) of the campaign. Requirement prefix: **FB**. Inherits
[WebUI-Design-Brief.md](../WebUI-Design-Brief.md) (style target, shell,
human-factors rules, evaluation criteria, how to report) and the format of
[README.md](README.md).

The user calls an open feedback request a **question** (a **notice** for an
`information` request); "feedback request" is the name in the specs, the API
and the code only
([TDP-AREQ22](../../WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).
This brief covers every place a question is seen or answered: the strip of
rows at the top of the central column, the form a row grows into when it
opens (structured controls and agent-written HTML), the full-screen lightbox, the
answered question in the feed, the inbox entry points, and the older
feedback components that still have stories.

## 1. Purpose and top workflows

A professional developer runs several agents; a question is the one moment an
agent is waiting on them. The surface must make these fast:

1. **Notice** that this session has questions, how many, and who asks —
   without opening anything and without the feed moving.
2. **Open, read, answer** a question in at most three interactions (open
   row, choose or type, submit), keyboard only if preferred.
3. **Inspect rich content**: a plot that redraws from a control, three
   rendered designs side by side, a diff and a diagram, a video — inline and
   full screen, at fit or 1:1, then choose from full screen.
4. **Mark up** a mockup (draw, box, strike, pin, comment per mark) so the
   remark arrives with its subject.
5. **Recover** from an answer the server did not record (the row says so,
   Retry sends it again).
6. **Walk many questions**: twelve open, page by three, "All 12", or Next in
   inbox (`Alt+]`) landing on a question with its row open.

## 2. Elements and states

Sources: [TDP-AREQ22](../../WebUI-Task-Details-Page.md#tdp-areq22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column),
[Agent-Feedback.md → WebUI presentation](../../Agent-Feedback.md#webui-presentation),
[Feedback types](../../Agent-Feedback.md#feedback-types),
[Rich media attachments](../../Agent-Feedback.md#rich-media-attachments-for-structured-types),
[Derived mockups](../../Agent-Feedback.md#derived-mockups),
[Annotations](../../Agent-Feedback.md#annotations),
[The feedback kit](../../Agent-Feedback.md#the-feedback-kit-a-stylesheet-and-declarative-helpers),
[WebUI-PRD.md → Feedback Request UI](../../WebUI-PRD.md#feedback-request-ui),
[Human Feedback System](../../WebUI-PRD.md#human-feedback-system).
Code: `components/task-details/QuestionStrip.tsx`, `FeedbackResponse.tsx`,
`FeedbackFormFrame.tsx`, `FeedbackFullScreen.tsx`,
`webui/shared/src/viewmodel/feedback-question-vm.ts`.

### 2.1 The question strip (`data-testid="feedback-requests"`)

Current: a `flex-none` block at the top of the centre column, `px-3 py-1.5`,
a subtle bottom border; rows 26 px high, 12 px text, an amber 1 px border
(`amber-500/40`) on an amber tint (`amber-500/10`), the kind chip 10 px
`amber-300` on `amber-500/20`, a ▾/▴ glyph at the end; with more than three
questions a header line (11 px) "Questions 7–9 of 12", ‹ › buttons of
20×20 px and an "All 12" button.

- **FB-1** No open question: the strip is absent (0 px; no empty header, no
  border line).
- **FB-2** One to three questions: one row each, in the inbox's order, no
  pager header.
- **FB-3** Each row reads, left to right: the kind chip ("Question" or
  "Notice"), the asker (session or agent name), the title, and an
  expand/collapse affordance. Nothing else in the resting state (no
  timestamps, ids, type names such as `custom_form`).
- **FB-4** More than three: a header line reads `Questions 1–3 of N`, with ‹
  and › that page by whole pages of three (disabled at the ends, visibly) and
  an `All N` button opening a popup list of every question (number, kind,
  asker, title; the open one marked). Choosing one opens it and pages the
  strip to it (story `…twelve-questions-seventh-open`: header 7–9 of 12).
- **FB-5** Open row: the row itself grows into its form (FB-26), not a
  separate panel under the strip: its header (the row, in the stronger
  tint, ▴; no accent edge (Design-System.md, "Borders", rule 7)) stays
  where it was, `aria-expanded="true"`, and the form grows under it.
- **FB-6** A row whose answer was not recorded shows, on the row itself,
  "Not sent: <reason>" (`role="alert"`) and a **Retry** button beside it;
  while retrying the button reads "Sending…" and is disabled
  (`feedback-answer-fails`).
- **FB-7** The strip stays at the very top of the column above the GUI feed,
  the TUI terminal and the LLM view alike, and opening, paging or
  answering never moves the feed, the terminal or the Instructions Card
  (TDP-AREQ22's observable check).
- **FB-8** Questions appear on the home / Manager conversation page the same
  way ([Feedback Request UI](../../WebUI-PRD.md#feedback-request-ui)).
  Built (branch `ux-gaps`, 2026-11-24): `HomePageView` draws the task page's
  strip and form (one component, `OpenQuestions`) over the conversation's
  questions (`GET /api/v1/manager/conversations/{id}/feedback`,
  [API.md](../../REST-Service/API.md); the stories' stand-in serves it). A server without the route gets one line where the strip would be:
  how many questions wait (`waiting.feedbackRequests`), that they cannot be
  listed here, and to answer from the inbox. Stories:
  `pages-home--conversation-started-by-an-event`,
  `…--conversation-question-open`, `…--conversation-answer-not-accepted`
  (FB-6 with `accepted: false`), `…--conversation-questions-unavailable`.

### 2.2 The open row and its form (`FeedbackResponse`, `feedback-request-form-<id>`)

The operator, 2026-11-25: "I don't quite appreciate the design with the
yellow borders for the fork instructions and the way the popups for
feedback-requests/questions are drawn. I think these popups can have more
visual continuity with the collapsed rows of the feedback-requests/question,
so the expansion/collapsing of the popup looks more natural".

Current (`QuestionStrip.tsx`, `QuestionRow`; `.question-row`,
`.question-expand` in `app.css`): an open row is one element, the collapsed
row grown in place. Its header is the row (kind chip, asker, the question in
the stronger tint `--question-bg-open`, ▴), unchanged in place; under it the
form, on `--surface-popup`; the whole row inside a 1 px `--border-popup`
ring (a box shadow, so opening shifts nothing sideways) and no floating
shadow. The rows after it stay in the strip, below the grown row. The strip
grows over the feed: its slot in the column keeps the collapsed strip's
height (`feedback-requests-slot`), so the feed does not move (FB-7); while
grown, the strip (not the row) carries the popup shadow under its bottom
rule, so the feed line it covers reads as under it.

- **FB-9** Header: the row is the form's header, with no second header in
  the form: the kind chip, the asker and the question on the row's first
  line, at the place they had collapsed; open, the question is no longer
  truncated and wraps in full under that first line (the chip, the asker and
  ▴ stay on the first line's height). Optional description as body text in
  the form. The close control (the row's ▴, the row itself) is the header,
  so it never scrolls away.
- **FB-10** Per type
  ([Feedback types](../../Agent-Feedback.md#feedback-types)):
  - `question`: a labelled multi-line field (≥ 3 lines, placeholder is not
    the only label) and **Submit**;
  - `options`: a radio or checkbox list (label, optional description,
    optional attachments per option) and **Submit**, disabled until a choice
    is made;
  - `confirmation`: **Approve** (primary) and **Reject** (secondary or
    danger-outline), never two saturated fills of equal weight;
  - `information`: one primary **Acknowledge** button (current label
    "Acknowledged" reads as a state, not an action — fails);
  - `custom_form`: the agent's HTML in the sandboxed frame
    (`FeedbackFormFrame`), its own buttons, sized by `ah.feedback.resize`
    (120–1200 px), with a **Full screen** link under it. The frame has no
    border of its own (the popover is the container), and the kit's
    `fieldset` is a legend and spacing without a box, so the form adds at
    most one inner frame (a mockup) inside the popover.
- **FB-11** Attachments
  ([Viewport behaviour](../../Agent-Feedback.md#viewport-behaviour)): image,
  video and `url` items side by side when they fit at their reference width,
  otherwise one per row or a carousel; each is a figure with its caption
  (12 px) and a **Full screen** control; nothing is cropped without a way to
  see the rest.
- **FB-12** A derived mockup carries its disclaimer as a note above the
  mockup, both sentences, inside the figure
  ([Derived mockups](../../Agent-Feedback.md#derived-mockups)); a request
  whose marker lost its disclaimer shows "This request cannot be shown: …"
  in place of the mockup, never the mockup bare.
- **FB-13** Variant comparison: **Compare side by side** above the options
  opens the lightbox in its side-by-side mode
  ([Variant comparison](../../Agent-Feedback.md#variant-comparison)).
- **FB-14** Annotations
  ([Producing annotations](../../Agent-Feedback.md#producing-annotations)): a
  tool row "Mark the design: Draw · Box · Strike · Comment" (a segmented
  control with one selected state), the marks drawn on the item, and a list
  of marks each with a comment field and a remove control; the count is
  visible before submit.
- **FB-15** States, each recognisable from a screenshot: idle; field
  focused; choice made; submitting (button disabled with "Sending…" or a
  spinner, inputs read-only); failed (the reason in the form as
  `role="alert"` and on the row, FB-6; the user's input kept); answered (the
  row leaves the strip, the answer appears in the feed, FB-20);
  withdrawn/expired while open (the form says so and offers Close, its input
  is kept for copy) — see
  [Status enum](../../Agent-Feedback.md#status-enum).

### 2.3 The lightbox (`FeedbackFullScreen`, `feedback-fullscreen`)

Current: `fixed inset-0 z-[70] bg-black/95`, a toolbar row (position "2 / 5",
option label, caption, Compare side by side, 1:1 / Fit, Choose / ✓ Chosen,
Send, Close), the stage, ‹ › arrows at the sides.

- **FB-16** Toolbar: position `k / n`, the option label (bold) and the
  caption (truncated with a tooltip), then the actions right-aligned in a
  fixed order: Compare side by side (variant comparisons only), Fit/1:1,
  Choose `<label>` (option items), Send (when a choice is made), Close (×,
  labelled). One row at ≥ 900 px; wraps to two rows, never overlaps, below.
- **FB-17** Stage: the item at fit by default, centred, with ≥ 24 px of
  backdrop around it; 1:1 scrolls both ways; a `custom_form` stays
  interactive and can submit from here; annotations can be drawn here.
- **FB-18** Side by side: two or three candidates at one scale, each headed
  by its label and a Choose button; ‹ › page candidates when more than
  three.
- **FB-19** Prev/next arrows: vertically centred, 40×40 px, visible on hover
  and on keyboard focus, hidden (not just disabled) at a one-item request.

### 2.4 Answered questions in the feed

- **FB-20** An answered question leaves a feed row authored by whoever
  answered it (the request's `respondedBy`): **You** in the viewer's author
  colour when the viewer answered, otherwise that operator's name in the
  `operator` colour (the author roles of [activity-feed.md](activity-feed.md)
  and FST-1); every viewer sees one row for one answer: the
  question's title, then the answer (the choice's label, the text, "Approved"
  / "Rejected", "Acknowledged", or "Form answered" with a one-line summary
  and an expand control for the JSON), the time. It takes ≤ 2 lines (≤ 48 px
  at 1600) collapsed. Spec: the "YOU RESPONDED" entry of
  [Human Feedback System](../../WebUI-PRD.md#human-feedback-system).
  Current: no feed row (the old `FeedbackRequestCard` was removed,
  2026-11-24) — needs a story (section 9).
- **FB-21** A withdrawn or expired question leaves a one-line muted system
  row ("Question withdrawn by <asker>: <title>").

### 2.5 Entry points

- **FB-22** The status bar's bell and **Next in inbox** (`Alt+]`) are the
  only global indicators (no badge in the top bar, no sidebar entry,
  [TDP-AREQ21](../../WebUI-Task-Details-Page.md#tdp-areq21-the-status-bar-is-one-line-global-shortcuts-and-the-inbox-on-the-left-contextual-shortcuts-on-the-right));
  Next onto a question opens its row with the strip paged to it.
- **FB-23** User-facing wording says **question**: the status bar's
  contextual text currently reads "Feedback requested"
  (`twelve-questions-seventh-open`) and must read e.g. "Question from
  <asker>"; no "FEEDBACK", "Feedback request" or "Agent is asking for input"
  label anywhere on the home, conversation or task page.

### 2.6 The older feedback components

- **FB-24** `FeedbackResponse` component stories and
  `components-feedbackbadge--*` (the dashboard session card's "Needs
  Follow-up", still specified in
  [Human Feedback System](../../WebUI-PRD.md#human-feedback-system)) either
  use the same tokens,
  vocabulary and control styles as 2.1–2.3, or their story title says
  "Legacy" and they are excluded from the review. (`FeedbackRequestCard`,
  the task-details `FeedbackBadge` and `FeedbackInbox` were removed,
  2026-11-24: questions are `AgentQuestionCard` rows, TDP-AREQ22, and the
  status bar's inbox.) No hard-coded `cyan-*`,
  `amber-*`, `gray-*`, `green-*` in any that stays.

## 3. Layout and density

Measured on `pages-taskdetails--default` (left sidebar 288 px, the centre and
right columns splitting the rest): the centre column is 352 px at 900, 492 px
at 1280, 652 px at 1600, 812 px at 1920. Strip of two rows: 69 px.

- **FB-25** Row height 28–32 px (24 px minimum target), 4 px between rows;
  the strip's vertical padding 6 px. Budgets: one row ≤ 40 px, three rows ≤
  108 px, three rows plus the pager header ≤ 132 px. The strip never exceeds
  132 px at any size.
- **FB-26** The strip's rows share the feed's left and right content edges
  (the 12 px column gutter) at every width, and an open row keeps its own
  surface, width and left edge: it is the same element as the collapsed row,
  grown in height (the operator, 2026-11-25, quoted in §2.2). The form's
  content starts at the header's text inset (8 px), so the field and the
  chip share a left edge.
- **FB-27** The form grows from the open row's header downward, inside the
  row; the rows after it move down with it and stay visible; the strip's
  6 px bottom padding and its bottom rule close the grown strip, so no gap,
  no second edge and no sliver of feed text shows under the open row
  (POP-54). Opening and closing animate the row's height only (0 to its
  content, `grid-template-rows` 0fr → 1fr) at the fast motion token
  (`--motion-duration-fast`, 120 ms at Normal speed, times `ui.motionSpeed`'s
  factor; `--motion-ease-standard`); the header never moves. The operator,
  2026-11-25: "The default speed for expanding questions/feedback-requests
  should be higher". The grow answers the user's own click on a row whose
  header stays put, so it is click feedback (`fast`), not a panel the eye
  must follow (`base`). With motion off (`ui.motion` Off, or System on an OS
  that asks for reduced motion) the row opens and closes at once.
  The grown row covers the feed for the pointer too: no fork point of the
  feed shows or answers inside it (the feed is an isolated stacking context
  under the strip's z-20 slot; TDP-AREQ7, FEED-39). The open row is one
  unit, the question, its content or the agent's form, and its Send, with
  no fork point anywhere in it. The operator, 2026-11-25: "There is an
  issue within the dialogs. The "fork here" UI appears when the mouse is on
  the line that separates the content/choices from the submit button".
- **FB-28** The open form is as tall as its content up to the top of the
  column's bottom dock (the composer and the request cards, which it never
  covers): at full height the grown strip's bottom edge lies on the dock's
  top, 8 px above the composer's field (POP-54), so nothing of the feed under
  it (the Working · Stop strip) shows as a sliver between the two; then the
  form scrolls inside the row under its fixed header; its actions (Submit /
  Approve / Acknowledge) stay visible: a sticky action row at the open row's
  bottom when the content scrolls. An agent's own form (`custom_form`)
  shrinks to the room and keeps its submit row at the frame's bottom.
- **FB-29** Prose inside the form (description, option descriptions,
  captions) has a measure of 45–75 ch: at 1920 the 788 px open row caps text
  blocks at ~72 ch (≈ 600 px at 14 px); controls and media may use the full
  width.
- **FB-30** Narrow centre (< 480 px: 900 px viewport with both sidebars): the
  row keeps the chip and ≥ 60 % of its width for the title; the asker shrinks
  to ≤ 25 % or to its initials with a tooltip (current: asker 30 % and the
  title ~150 px at 352 px — fails). The pager header fits one line.
- **FB-31** Wide centre (≥ 800 px): two attachment candidates of 360 px
  reference width sit side by side inline; three go side by side only in the
  lightbox.
- **FB-32** The `All N` popup: anchored under its button, right-aligned to
  the strip, width min(28 rem, column − 24 px), max height 60 vh with
  internal scroll; rows 28 px.
- **FB-33** Lightbox: toolbar ≤ 48 px; stage = viewport − toolbar; arrows
  inset 12 px from the edges; side-by-side gutters 24 px; captions under
  candidates, not over them.

## 4. Typography

- **FB-34** Row: title 13 px regular `--text-heading`; asker 12 px
  `--text-secondary`; chip 11 px medium (current 10 px — below the 11 px
  minimum of the master brief). Pager header 12 px.
- **FB-35** Open row: the header keeps the row's type (FB-34), the question
  wrapping in full (never truncated while open); form body 14 px / 1.5; option labels 14 px,
  descriptions 13 px secondary; captions 12 px; buttons 13–14 px medium;
  field text 14 px. Mono only for code, paths and identifiers.
- **FB-36** Lightbox toolbar 13 px; position in tabular numerals.
- **FB-37** The feed's answered row (FB-20) uses the feed's row type scale
  ([activity-feed.md](activity-feed.md)), not a size of its own.

## 5. Colour and contrast

- **FB-38** One **question accent** role, defined as tokens per theme (e.g.
  `--question-fg`, `--question-bg`, `--question-border`), used by the chip,
  the row edge and the open-row state, and by nothing else on the page; no
  Tailwind palette classes (`amber-300`, `amber-500/40`) in components.
- **FB-39** The chip text and the row text reach 4.5:1 against what is
  behind them in both themes. Current light: `amber-300` (#fcd34d) on the
  amber tint over white ≈ 1.3–1.4:1 — fails.
- **FB-40** A row is the question tint with no border, its "Question" kind
  chip first: stacked rows with a full frame each drew seven parallel lines
  in about 100 px (the operator, 2026-11-24: "too heavy on high-contrast
  borders"; Design-System.md, "Borders"), and the earlier 3 px accent edge on
  the left is the cliché the operator asked to avoid (Design-System.md, "Borders", rule 7). The open row is the stronger tint (`--question-bg-open`);
  focus rings 3:1.
- **FB-41** Errors use `--status-error` derived tokens; "Not sent: …" ≥ 4.5:1
  in both themes (current light: `red-300` on the red tint ≈ 1.7:1 —
  fails).
- **FB-42** The open row is on the popup surface (`--surface-popup`, a 1 px
  `--border-popup` ring around header and form; no floating popup shadow:
  it is the row grown, not a panel over it), not `bg-gray-900`; in light
  theme it is light (current `question-plot-form` at 1280 light: a dark
  island on a white page — fails).
- **FB-43** Primary actions use the brand tokens (`--brand-primary`,
  `--text-inverse`); Approve is primary, Reject secondary; no `bg-green-600`
  / `bg-red-600` pair.
- **FB-44** The `custom_form` frame's background is the kit's surface for the
  current theme (no `bg-white` frame in dark theme; no flash of white while
  it loads); the kit honours the `theme` sent in `ah.feedback.init`.
- **FB-45** The disclaimer note uses the warning callout tokens, ≥ 4.5:1
  text, in both themes (current: hard-coded `amber-950`/`amber-100`, dark
  only).
- **FB-46** Colour is never the only signal: the chip's word, the ▾/▴ glyph,
  the "Not sent:" prefix and Retry carry the state.

## 6. Interaction states

- **FB-47** Targets: row ≥ 28 px high, full width; ‹ › and `All N` ≥ 24×24
  px (current 20×20 — fails); Retry ≥ 24 px high; lightbox arrows 40×40;
  Close ≥ 32×32.
- **FB-48** Row hover: one fill step; open: selected style (FB-5); focus
  visible: the focus ring (3 px `--focus-ring-width`) at 3:1, offset so it is not hidden by the next row.
- **FB-49** Keyboard: Tab reaches each row; Enter/Space toggles; `Escape`
  closes the open form and returns focus to its row; with the `All N` list
  open, `Escape` closes the list first; ↑/↓ move in the list, Enter opens.
- **FB-50** Submit flow: one click sends; the control is disabled while
  sending (no double submit); on success the row leaves with a ≤ 150 ms fade
  and focus moves to the next row, or to the feed when none is left.
- **FB-51** Lightbox: `←`/`→` move items, `Escape` closes and returns focus
  to the control that opened it; focus is trapped inside; the page behind
  does not scroll; arrow keys do not reach the page's own shortcuts.
- **FB-52** Motion: the open row grows and shrinks in height (FB-27) at the
  motion tokens (180 ms ease-out); the lightbox fades ≤ 150 ms; with motion
  off (`ui.motion` Off, or System on an OS that asks for reduced motion) both appear without
  animation. No pulse on rows (no infinite or attention animation,
  [PLB-AREQ9](../../WebUI-Task-Page-Load-Budget.md#plb-areq9-no-infinite-animation-runs-on-an-idle-page)).
- **FB-53** Disabled states (‹ at page 1, Submit without a choice) are
  recognisably disabled (≥ 3:1 less salient yet still legible) and carry
  `disabled`, not only a colour.

## 7. Themes

- **FB-54** Dark (NeonCyan): the question accent is warm (amber family)
  against the blue-black page, distinct from brand cyan, the running blue (`--status-active`), the waiting amber (`--status-waiting`)
  and the error red; the form is the elevated popup surface with a visible
  1 px `--border-popup` edge.
- **FB-55** Light (Figma): the accent is a dark amber/brown text (≥ 4.5:1 on
  white, e.g. ≈ #b45309) on a pale tint; the open row is white inside the popup
  border; no dark islands (form, disclaimer, iframe, annotation
  list) anywhere.
- **FB-56** The lightbox stays a dark media viewer in both themes (allowed),
  with its toolbar text ≥ 4.5:1 on the backdrop.

## 8. Anti-patterns that fail the review

- The feed, the terminal or the Instructions Card moving when a question
  opens, pages or is answered.
- A dark form, disclaimer or iframe on the light theme; a white iframe flash
  on the dark theme.
- Amber text below 4.5:1 (the light-theme chip today).
- Actions hidden below the fold of the open row with no sticky action row.
- An open question drawn as a separate floating panel (its own header,
  edges or shadow) instead of its row grown in place; a header that jumps
  when the row opens or closes.
- "FEEDBACK", "Feedback requested", "Agent is asking for input" or
  `custom_form` shown to the user.
- A strip taller than 132 px, or more than three rows shown.
- Saturated green/red button pairs; two primaries side by side.
- Pager buttons smaller than 24 px; a focus ring hidden by the next row.
- A mockup cropped without a way to see the rest; a derived mockup without
  its disclaimer.
- A sliver of feed text between the grown strip and the composer.
- Questions shown on the task page but not on the Manager conversation page.

## 9. Review groups and captures

Groups: **`feedback`** (primary), `popups` (the form, the `All N` list, the
lightbox), `states-feedback`, `themes`, `components` (buttons, inputs),
`shell` (the strip on the home vs task page).

| Story id                                                                                                 | Sizes            | Themes      |
| -------------------------------------------------------------------------------------------------------- | ---------------- | ----------- |
| `pages-taskdetails--default` (two rows, closed)                                                          | 900, 1280, 1920  | dark, light |
| `pages-taskdetails-questions--twelve-questions`                                                          | 900, 1600        | dark, light |
| `pages-taskdetails-questions--twelve-questions-seventh-open`                                             | 900, 1280, 1600  | dark, light |
| `pages-taskdetails-questions--question-plot-form`                                                        | 1280, 1600, 1920 | dark, light |
| `pages-taskdetails-questions--question-layout-variants`                                                  | 1280, 1920       | dark, light |
| `pages-taskdetails-questions--question-migration-confirmation`                                           | 1280, 1600       | dark, light |
| `pages-taskdetails-questions--question-video-notice`                                                     | 1280, 1600       | dark, light |
| `pages-taskdetails--feedback-custom-form`                                                                | 1280, 1600       | dark, light |
| `pages-taskdetails--feedback-mockups`                                                                    | 1280, 1600       | dark, light |
| `pages-taskdetails--feedback-screenshots`                                                                | 1280, 1600       | dark, light |
| `pages-taskdetails--feedback-answer-fails`                                                               | 900, 1600        | dark, light |
| `pages-home--conversation-started-by-an-event` (FB-8)                                                    | 1600             | dark, light |
| `components-taskdetails-feedbackresponse--{confirmation,options,question,information,with-content-link}` | component        | dark, light |
| `components-feedbackbadge--{pending,multiple-pending,no-pending}`                                        | component        | dark, light |

Popup-open and state stories that do not exist yet (the capture-tooling
agent adds them; names proposed):

- `pages-taskdetails--feedback-mockups-full-screen` — the lightbox open on
  mockup 1 of 2 (play: click Full screen) — FB-16/17/19.
- `pages-taskdetails-questions--question-layout-variants-side-by-side` —
  the lightbox in side-by-side mode with one candidate chosen — FB-18.
- `pages-taskdetails-questions--question-plot-form-full-screen` — the live
  form full screen at fit, then at 1:1 — FB-17.
- `pages-taskdetails-questions--twelve-questions-all-open` — the `All 12`
  popup open — FB-4/32.
- `pages-taskdetails--feedback-answer-retrying` — Retry pressed, "Sending…"
  — FB-6/15.
- `pages-taskdetails-questions--question-derived-mockup` and
  `…--question-disclaimer-refused` — FB-12.
- `pages-taskdetails-questions--question-annotated` — three marks with
  comments — FB-14.
- The Manager's questions (TDP-AREQ26,
  [Agent-Feedback.md → Related options](../../Agent-Feedback.md#related-options); names
  proposed): `pages-taskdetails-questions--reframed-blocking-question`,
  `…--reframed-async-request`, `…--passed-on-with-proposal`, `…--manager-composing`,
  `…--related-options-tree`, `…--related-options-matrix`,
  `…--related-options-cleared-undo`, `…--related-options-phone-width` (at 390 px), and
  `…--reframed-question-session-view-{gui,tui,llm}` for the embedded session view (the TUI
  story reuses the TaskDetails TUI stories' recorded terminal stand-in, with no live socket),
  and `…--reframed-async-request-history`, the embedded view showing the history from the
  request's creation.
- `pages-taskdetails-questions--question-withdrawn-while-open` — FB-15.
- `pages-taskdetails--feedback-answered-in-feed` — the "You" row of an
  answered question in the feed — FB-20/21.
- `pages-taskdetails-questions--one-notice` — a single `information` row,
  no pager — FB-2/3.
- `pages-home--conversation-with-questions` — questions on the Manager
  conversation page — FB-8.

**Target:** ≥ 8/10 for the `feedback` group in both themes.
**Stop criteria:** every FB requirement passes on its captures; no dark
island in light theme; every contrast pair in section 5 measured at ≥ its
threshold; the open-form stories at 1000 px height show their primary action
without scrolling the page; the reviewer's remaining notes are minor or
subjective. Escalate to the operator after four rounds below 8.
