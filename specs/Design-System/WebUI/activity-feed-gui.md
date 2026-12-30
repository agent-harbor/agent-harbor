<!-- cspell:words implemened shtouch ellipsized requirement requirements coalesced deuteranopia protanopia tritanopia achromatopsia monogram OKLCH oklch oklab signifiers Eveything baloons indicatd execued mimicing cicle leters agets backgroun frameless snipepts Shiki taskdetails activityfeed expandes timelne insturction scroller -->

# The activity feed (GUI) — specification

**Prefix:** `FST` (foundations), `FST-B` (the feed) · **Status:**
implemented: the agent activity feed of the task details page and of a
shared session — the model in `webui/shared/src/lib/activity-feed/`
(`feed-items`, `gui-styles`, `group-title`, `gui-style`), the view in
`webui/shared/src/components/activity-feed/` (`ActivityFeedView`,
`StickyMessage`, `RowMenu`, `Disclosure`, `FeedTime`, `CodeLines`,
`StagePanel`, `marks`), connected to the session's event stream by
`webui/app/src/components/task-details/ActivityFeed.tsx`; the GUI style
control is `GuiStyleControl.tsx`. · **Yardstick:**
[activity-feed.md](activity-feed.md) (`FEED-*`), including its hard gates
(FEED-1, FEED-10, FEED-23, FEED-58/59, FEED-63, FEED-65, FEED-66,
FEED-70). · **Stories:** `Components/TaskDetails/ActivityFeed` (each
scenario — the recordings `claude_code_all_events`, `codex_all_events`,
`webui_feed_coverage`, `webui_feed_runs` and the synthetic multi-author
session — in each GUI style, the spacing settings, a 2,000-call session)
and the task page's `Pages/TaskDetails` stories. The rows are the
presentation rows of [Activity-Feed-Presentation.md](../../Activity-Feed-Presentation.md)
(`presentActivity`, AFP-REQ1..6).

This document began as the brief of three alternative feed styles
(compact log, chat, document), prototyped in Storybook and reviewed in
rounds with the operator; the chat style was chosen and became the feed
(FST-B-56). The requirements below are the feed's; the rounds, the
operator's words and the dropped styles are Appendix A.

## 1. Foundations

### 1.1 Author roles and colours

- **FST-1** Five author roles, as in FEED-1..9: `self` (the viewer),
  `operator` (another human), `agent`, `subagent`, `system`. Each row has
  exactly one, derived from the event: a `user_input` whose author account
  id is the viewer's → `self`; one with another account id → `operator`;
  one with no account id → `self` only while the session has no other human
  participant, otherwise `operator`, named by its `userName`, or
  "Unknown" with the initials `?` when it has none (a display name alone
  never makes a row `self`); sub-agent rows and their members →
  `subagent`; technical, hidden, orchestration, starting point → `system`;
  everything else → `agent`.
- **FST-2** Author colour tokens, defined once for every theme
  (`--author-self`, `--author-agent`, `--author-subagent`,
  `--author-system`, `--author-operator-0..7`; `tokens.css`), in OKLCH: an
  author colour takes its **lightness from the theme's text**, a fixed
  point between `--text-muted` and `--text-primary`
  (`oklch(from color-mix(in oklab, var(--text-primary) s%, var(--text-muted)) l C H)`),
  and keeps its own hue and chroma, the chroma capped by the sRGB gamut at
  that lightness. Because every theme holds its muted and primary text at
  ≥ 4.5:1 on the page, section, card and hover surfaces (THM-6), every
  author name is ≥ 4.6:1 there in every theme; nothing is keyed on the
  `light` class. Neon Cyan: L 0.65..0.87; Figma Clean: L 0.32..0.53.
- **FST-3** Hue plan (degrees, OKLCH), chosen so no author hue is a status
  hue (FEED-3: success ~145, running/active ~50, warning ~90, error ~25) and
  none is the brand cyan (~200, reserved for links, focus and running —
  FEED-81):
  - `self` 262 (blue);
  - `agent` 251 at chroma 0.03 (a cool neutral: the agent writes most rows,
    so its cue is the mark, not a hue);
  - `subagent` 298 at chroma 0.026 (a greyed violet): it is always paired
    with its own model mark and its indented strip under the neutral guide
    (no coloured rail (Design-System.md, "Borders", rule 7)), which frees the violet band
    for operators (round 3);
  - `system` neutral (chroma 0), shown only as quieter type (FEED-7);
  - `operator-0..3`: rose 350, orchid 317, lilac 296 (pale in dark themes,
    deep in light ones), steel blue 235; `operator-4..7` the same hues at
    another lightness, used only from a fifth operator on. The lightness
    point `s` and chroma of each are in `tokens.css`.
    Every author hue is ≥ 35° from the status hues and brand cyan (olive
    115 read as warning next to the question callout in round 3); the
    closest pair among `self`, `subagent` and `operator-0..3` is ΔE OK
    0.095 in Neon Cyan and 0.121 in Figma Clean (≥ 0.08 required), 0.093..0.111
    in Solar Dark, Solar Light and Daylight, 0.074..0.078 in Nocturne, Fjord
    and Onyx (their text spans a shorter lightness range). Each operator is
    also paired with initials (FST-5).
- **FST-4** Other operators' colour index (the promise is FEED-4's) = a
  stable hash (FNV-1a 32-bit) of the operator's identity (account id; the
  display name only when no id exists) modulo 4, so the first four
  operators of a session draw from the four hues of `operator-0..3`; an
  operator that hashes to a taken index takes the next free one of the
  eight `operator-0..7`.
- **FST-5** Colour is never the only author cue (FEED-1, WCAG 1.4.1): every
  style pairs the hue with a **shape** — the mark (provider glyph for
  models, initials for humans, "You" for `self`) — and with its own
  structural cue (A: rail pattern, B: alignment and bubble, C: margin
  label). Reviewers verify on deuteranopia, protanopia, tritanopia and
  achromatopsia captures.

### 1.2 The model mark (the operator's "avatar-like icon")

- **FST-6** No row, line or header whose only content is a model name
  (FEED-10). The model is a **model mark**: an 18 px circle (16 px glyph
  box, 1 px ring in the author colour at 40 %), the provider glyph inside in
  `--text-secondary`, floating at the **top-right of the event**, vertically
  centred on the event's first text line, adding 0 px of height.
- **FST-7** Provider glyphs (prototype set, plain geometric signifiers, not
  logos): Anthropic models — an eight-ray asterisk; OpenAI — a hexagon;
  Google — a four-point star; xAI — a diagonal cross; unknown — the first
  letter of the friendly name as a monogram. One stroke weight (1.5 px at
  16 px), monochrome. **Tier** is encoded in the mark's ring (FEED-11, FEED-15:
  a sub-agent on Haiku under a Sonnet parent shows the change): large
  (Opus, Fable, `max`, `pro`, `ultra`) — a double ring; standard (Sonnet,
  unnamed or unknown tiers) — a solid ring; small (Haiku, `mini`, `nano`,
  `flash`, `lite`, `small`) — a dashed ring. Derived from the model id; the
  same 18 px box and 1 px ring width in every case, both variants. **Two interchangeable
  variants:** the specs disagree on brand artwork (TDP-REQ23 asks for "the
  logo of its model's family"; Account-Limits-Dashboard.md AL44 forbids "a
  provider's logo or other brand artwork" and uses monogram badges — see
  [spec-audit.md](spec-audit.md)), so the mark is a fixed 18 px circle whose
  16 px content box takes either the plain glyph/monogram (the default,
  AL44-safe) or a provider logo, with the same ring, tooltip, size and
  placement; switching variants changes no layout.
- **FST-8** Tooltip (hover and focus, the native `title` in the prototype):
  friendly name from `modelDisplayName` ("Sonnet 4.5", "GPT 5.1 Codex"),
  then the raw model id; for a sub-agent "Explore · Haiku 4.5". Accessible
  name = the friendly name.
- **FST-9** The mark is shown on the first event of a run of the same
  author **and** model and again on any model change (FEED-13); within a
  run continuation events show nothing in that corner, and hover actions
  take the corner while hovered (FEED-14, FEED-46).
- **FST-10** Human authors get a **person mark** of the same 18 px size in
  the same corner: initials on a 14 % tint of their colour, "You" shown as
  the label beside it for `self` (FEED-16, FEED-5).
- **FST-11** Model attribution per event: the row's `model` (the model
  serving the session then); a sub-agent shows its own model when its
  events name one. No hard-coded names (TDP-REQ24).

### 1.3 Row kinds every style styles

Every style renders each kind below, at each verbosity (Summary, Default,
Detailed, Everything; AFP-REQ4) — the prototypes take `verbosity` as an
arg:

| Kind                                 | Source rows (`presentActivity`)               |
| ------------------------------------ | --------------------------------------------- |
| Agent message, completion summary    | `event` · `message` (and `TaskCompleted`)     |
| Thought                              | `event` · `thought`                           |
| Human message (self / operator)      | `event` · `user`                              |
| Tool call (read, search, tool)       | `event` · `read`, `search`, `tool`            |
| Command / shell pipeline             | `event` · `command`                           |
| File edit, inline diff (Detailed)    | `event` · `edit`                              |
| Coalesced group, turn summary        | `group`, `summary` (with members, expandable) |
| Sub-agent (running / done / failed)  | `event` · `subagent`                          |
| Question / approval, answered        | `event` · `question`                          |
| Hidden-event marker                  | `hidden` with `marker`                        |
| Technical row, LLM request           | `technical`                                   |
| Hero (running row), fork-dimmed rows | any row with `state: running`; prototype arg  |

- **FST-12** Every kind keeps every fact of today reachable (AFP-REQ1):
  groups and hidden markers expand on click; clamped output says
  `… +N lines` on the last shown line.
- **FST-13** A command is shown once (FEED-23); its output's size goes on
  the result line, no `Inspect` row (FEED-24).
- **FST-14** Workspace paths are shown relative (`src/utils.rs`), full path
  in the tooltip (FEED-22).

### 1.4 Vertical economy: how it is measured

- **FST-15** Reference: the prototype frame reproduces the task page's
  feed column (left sidebar 287 px, the feed and the right sidebar sharing
  the rest: 496 px at 1280, 656 px at 1600), 1000 px high. The `current`
  style renders the production `ActivityTimeline` in the same frame, so
  "today" and each style are measured on the same width.
- **FST-16** The measure is the feed's `scrollHeight` at Default verbosity
  with nothing expanded, per recording, plus px per row kind (the FEED §3.1
  table). Budgets (FEED-59): ≤ 65 % of today per recording, target ≤ 55 %;
  each style below states its own target. Results: §5.

- **FST-17 Measure.** Round 1 showed that `ch` (the width of "0") overstates the measure of
  proportional text: `70ch` gave 82–90 real characters per line at 1600.
  Every style now caps prose in `em` or a smaller `ch` and is checked by
  counting the characters of the longest line at 1600 and 1920 (FEED-63).

## 2. The rows

A conversation in the spirit of Slack threads and Claude.ai: humans speak
in bubbles, the agent answers in open prose, its work folded into a quiet
"work" strip inside the turn. (Designed as style B, "Chat", of the feed
style proposals; the name is gone with the alternatives, Appendix A.)

- **FST-B-1 Human messages.** Bubbles with a 10 % author tint and a 1 px
  author-colour edge at 30 %, radius 12 px, max 80 % of the column; `self`
  right-aligned with no name (alignment + "You" mark = the non-colour cue),
  other operators left-aligned with the person mark and the name in 12 px
  semibold on the bubble's first line (no separate name line).
- **FST-B-2 Agent turn.** No bubble: the agent's prose sits on the page
  background at the full measure (`29em`, ≤ 75 real characters), the model mark floating at the
  turn's top-right (FST-6). Consecutive agent rows form one turn block with
  4 px gaps.
- **FST-B-3 Work strip.** Tool calls, commands, edits, reads, groups and
  thoughts between two messages are a strip indented 12 px with a 2 px
  guide in the author colour (agent neutral, sub-agent violet): 22 px
  header lines at 13 px, outputs at 12 px mono 17 px lines, the same line
  grammar as style A. Sub-agents get a nested strip with their own mark.
- **FST-B-4 Questions.** A left-aligned bubble with a warning edge and the
  label "Question", choice buttons ≥ 32 px inside the bubble; answered,
  the answer appears as a right-aligned `self` bubble (or the operator's).
- **FST-B-5 System rows.** Centred quiet lines (12 px, `--text-secondary`)
  like a chat's date dividers: hidden markers, starting point, orchestration.
- **FST-B-6 Gaps.** 4 px inside a turn, 12 px between turns / author
  changes (FEED-61).
- **FST-B-7 Target.** ≤ 55 % of today.
- **FST-B-8 Time (round 3).** The time sits at the turn's or bubble's
  top-right, left of the model mark (agent) or inside the bubble's top line
  (humans), in the FST-21/22 slot.
- **FST-B-9 Expansion (round 3).** Work-strip lines step through the
  FST-24 ladder in place; an open line becomes a contained surface inside
  the strip (raised surface, 8 px radius), details and raw nest inside it.
- **Round 4:** FST-B-11..26 (§R4) bind the chat style and supersede the
  parts of FST-B-1, FST-B-9 and FST-B-10 they contradict.
- **FST-B-10 Round-2 findings fixed (§6).** An edit of an existing file is
  never labelled `new` (only a file the session created); the operator hues
  are re-tuned away from the warning hue (FST-30); output at Default has no
  line numbers (FEED-24: a gutter only when expanded past the clamp).

## 3. Requirements

### 3.1 One expansion level (operator point 1)

- **FST-B-11 An entry expands once, to its task content.** The disclosure
  of a chat entry toggles between rest and open; open shows the content
  of the task: a read's file text, an edit's diff, a command's output (a
  pipeline per FST-B-20..22), a group's members (each of which expands
  once in turn), a thought's full text, a sub-agent's report, a question
  with its answer. There is no details (facts list) level and no raw event
  level: `data-fd-level` takes only `0` and `1`, and no `fd-details` or
  `fd-raw` element is rendered by the chat style.
  _Check:_ in each recording, clicking every disclosure twice returns
  the entry to rest; the DOM of the chat stories contains no
  `[data-testid=fd-details]` or `[data-testid=fd-raw]` at any state.
- **FST-B-12 Open in LLM.** Every entry that comes from an LLM exchange
  (agent prose, thoughts, tool calls, commands, edits, groups through
  their members) offers a quiet "Open in LLM" action: a link-styled
  icon button among the hover/focus actions (FEED-46, ≥ 24 × 24 px, its
  name in the tooltip) and an item of the row's context menu (right click
  or the `⋯` button, FEED-47). It switches the page's view to LLM and
  selects the exchange that produced the entry (the view switch and
  `onOpenExchange` of `ExchangeDetail`; the prototype may stub the jump
  with a toast or a logged call naming the exchange id). Facts that were
  only in details or raw (tool input JSON, source events, model id,
  tokens) are read there.
  _Check:_ hover or focus any work row: the action is present, has an
  accessible name containing "LLM", and activating it calls the stub
  with the entry's exchange id; the context menu lists it.

### 3.2 Avatars in one right-hand column (operator point 2)

- **FST-B-13 One avatar column.** Every avatar (model marks, person
  marks, "You") sits in one column of fixed width at the right edge of
  the central column's content box (inside its scroll padding, left of
  the scrollbar), at the same x for every entry of every author, top-
  aligned with the entry's first text line. Times (FST-21/22) sit in a
  fixed slot immediately left of that column, never in it.
  _Check:_ in the multi-author story at 1280, 1600 and 1920 the
  `getBoundingClientRect().right` (and `.left`) of every visible avatar is
  equal (± 0.5 px) and is ≤ 24 px from the feed column's inner right edge.
- **FST-B-14 Bubbles have no artificial max width.** A human bubble (self
  or another operator) is as wide as its text needs, up to the whole text
  column (from the feed's left text edge to the time slot); it has no
  percentage or `ch`/`em` cap of its own. A bubble ends at the time slot,
  so its right edge lines up with the avatar column. Agent prose uses the
  same text column. The ≤ 75-character measure of FEED-63 is relaxed for
  the chat style: prose may use the text column at every width; the
  longest line at 1920 is measured and reported (§5).
  _Check:_ a long `self` message at 1920 wraps at the same right edge as
  agent prose (± 1 px); no `max-width` below 100 % on the bubble.
- **FST-B-15 Authors stay distinct without alignment.** With every
  avatar on the right, `self`, other operators and the agent are told
  apart by colour **plus** shape or label: `self` a bubble with its tint
  and the "You" mark; another operator a bubble with their tint, initials
  mark and name on the first line; the agent no bubble and its model
  mark (FST-1..10 otherwise unchanged).
  _Check:_ in the achromatopsia capture of the multi-author story each
  of the three is identified from shape and label alone.

### 3.3 Quieter work rows (operator point 3)

- **FST-B-16 Work rows are dimmed at rest.** The header lines of collapsed
  work entries (read, edit, run/command, search, tool, groups, thoughts,
  hidden markers) use a lower-contrast foreground than agent prose: text
  at least 4.5:1 and visibly below the prose (`--text-primary`): at most
  about 60 % of the prose's contrast ratio (e.g. prose 15:1, work text
  6–9:1), glyphs and icons ≥ 3:1, in both themes, measured against the
  page background. Status colour cues
  (failed, running) keep full strength. Hover or keyboard focus on a row
  restores full contrast.
  _Check:_ computed colours of a Read row's verb, subject and icon against
  the background in both themes meet the ranges; the prose is visibly the
  brightest text in a `rest` capture.
- **FST-B-17 Expanded content is not dimmed.** An open entry's content
  (file text, diff, output, pipeline stages, pipe bytes, group members'
  own content once opened) and the open entry's header line render at
  full contrast.
  _Check:_ an open Read shows its header and file text at the prose
  colour (`--text-primary`) and the code colours.

### 3.4 Coalescing across event types; the executive summary's place (operator points 4 and 6)

- **FST-B-18 Cross-type groups (the Compact GUI style).** In the Compact
  style, consecutive work entries between two prose entries (of different
  kinds, of one kind, or a single call: FST-B-39) coalesce into one row whose title counts each kind, in order of
  first appearance: "Read 3 files, ran 5 commands, edited 2 files" (plural
  rules, "1 file"; searches "searched 2 patterns", other tools "used 2
  tools"), the failures said in text in error colour (`1 failed`), the
  total duration when ≥ 1 s, a combined state glyph and one disclosure.
  Opened, its members appear in order, each in its own one-line form and
  each expandable once (FST-B-11); a group of ONE call opens straight to
  that call's content instead (FST-B-39a). The multi-author synthetic session
  carries at least one such run with ≥ 3 kinds, one failing member and a
  pipeline member.
  _Check:_ the `group` capture shows the row at rest and open; the row's
  text counts match its members.
- **FST-B-19 The Executive turn summary's place.** In the Executive style
  each finished agent turn ends with one summary message (an HTML block
  written by the manager, specified elsewhere); its prototype placeholder
  is the turn's last message: responsive HTML content (a heading, a short
  paragraph, a list or small table, an inline link) in the agent's prose
  styles with the agent's model mark, followed at its bottom by one quiet
  row "Show everything in this turn (N events)" that expands, in place, to
  the turn's entries in the Compact form. Everything else of the turn is
  hidden in Executive until expanded. Opening the row keeps it in place
  and unfolds the turn's entries **below** it, in order; the summary does
  not move. The operator (2026-11-23, verbatim): "I think events below
  the summary is more ergonomic as the user is likely to read the summary
  first and then decide whether to dig into the events".
  _Check:_ the `executive` capture shows the placeholder at rest and with
  the turn expanded; N equals the number of the turn's entries.

### 3.5 Pipelines as production shows them (operator point 5)

- **FST-B-20 The pipeline line at rest.** A command that is a pipeline or
  chain (`|`, `&&`, `||`, `;`) is, at rest, one shell-like line in the
  code font, as production's `PipelineCommandDisplay` and the TUI PRD's
  unified command display (Agent-Activity-TUI-PRD "Tool Execution"): the
  `$` prompt; syntax-highlighted arguments, flags, strings and operators;
  each stage's command name coloured by its status — succeeded
  (`--status-success`), failed (`--status-error`), not executed (muted,
  `--text-muted`-class at ≥ 3:1), running (`--status-active`/accent with a
  pulse that stops under reduced motion); after each `|` the bytes that
  flowed through that pipe as an inline counter `|1.2K|` (≥ 11 px, a
  token colour, the exact bytes, lines and estimated tokens in its
  tooltip); a non-zero overall exit, a failed middle stage and a running
  command also said in text on the line (`exit 1`, `stage 2 failed`,
  `running`) so colour is never the only cue (FEED-1, FEED-23). The line
  wraps at operators, never mid-word, and stays within the column.
  _Check:_ the `pipeline` capture of the multi-author session shows the
  four statuses and the counters; each stage name's computed colour is the
  status token.
- **FST-B-21 Clicking a stage opens its details.** Each stage's command is
  a button (≥ 24 px target via padding, focusable, `aria-expanded`); it
  opens, under the line, that stage's details: its own output (stdout and
  stderr, stderr marked by a gutter mark, with line numbers per
  FST-B-24), its exit code (or "not executed", "running"), its duration
  and its bytes in/out. One stage open at a time per entry; clicking it
  again closes it.
  _Check:_ the `stage` capture shows a failed middle stage opened with its
  exit code, duration and output.
- **FST-B-22 Clicking a byte counter opens the pipe's bytes.** The counter
  is a button; it opens, under the line, the bytes that flowed through
  that pipe: as text (with line numbers) when they decode as UTF-8 with no
  control characters other than tab, newline, carriage return and ANSI
  colour sequences; otherwise as a hex dump — offset (8 hex digits), 16
  bytes per line in two groups of 8 (8 bytes per line when the panel is
  narrower than that layout, so nothing scrolls), and an ASCII column with `.` for
  non-printable bytes — in the code font. Long contents show their first
  4 KiB (256 hex lines) and "… N more bytes" with Open full output.
  _Check:_ the `binary` capture shows a hex dump with offsets and the
  ASCII column; a text pipe shows text.
- **FST-B-23 Fixture coverage.** The multi-author synthetic session carries
  pipelines with real per-stage results covering: a binary pipe (e.g.
  `gzip -c … | base64` or `xxd`-style data), a failed stage, a not-executed
  stage (a chain after a failure), a running stage, and a text pipe with
  several hundred bytes. The recordings keep FST-28's parsed fallback.
  _Check:_ the In Page multi-author story shows each case.

### 3.6 Expanding never moves text (operator's second point 5)

- **FST-B-24 Stable text on expansion.** Expanding or collapsing an entry
  moves none of its visible text and nothing above it: output, file text
  and diffs show their line-number gutter at rest and open, with the
  gutter width reserved for the largest line number of the full content,
  so every visible line keeps its x and y; content only grows downward.
  The header line keeps its x and y. The disclosure glyph changes in
  place.
  _Check:_ a capture script records the bounding box of a reference text
  node (the header's subject and the first output line) before and after
  expanding a Read, a command and a group; the boxes are equal (± 0.5 px);
  a before/after overlay image (difference blend) shows no movement above
  the newly revealed lines.

### 3.7 The GUI style control (operator point 6)

- **FST-B-25 `[[E] GUI]`.** In the view switch at the bottom of the
  central column, the GUI choice is drawn as a nested, slightly tinted box
  in front of the word "GUI" (operator, 2026-11-24: "In the [GUI [C/E/etc]] button, let's move the [C/E/etc] part in front of the label") (it followed the word until
  2026-11-24), the box (frameless since FST-B-43: a slightly different
  background, radius one step smaller than the choice's) holding the current GUI style's initial: **E** Executive,
  **C** Compact (cross-event coalescing), **D** Detailed, **F** Full.
  Clicking "GUI" switches views as today; clicking the nested box opens
  the style popup (production's verbosity popup, commit 47718ca7e3, on
  the shared popup surface): the four styles as radio items with their
  initial, label and a one-line description, the separator and Save as
  default, `Alt+V`. The nested box is a separate button (≥ 24 × 24 px
  target, accessible name "GUI style: Executive", `aria-haspopup=menu`).
  In the prototype the four styles map onto the chat rendering as:
  Executive → the turn summaries of FST-B-19; Compact → Default verbosity
  with cross-type groups (FST-B-18); Detailed → one row per call; Full →
  Detailed plus technical rows inline. Production labels change with the
  Executive spec, not in this round.
  _Check:_ the `gui-popup` capture shows `[[E] GUI]` and the popup; the
  initial follows the chosen style and the feed changes accordingly.

### 3.8 The operator's second review of round 4 (2026-11-23)

"I don't need the links to RAW LLM so prominently in the UI. They can be
available on a right click menu or something like this. The latest design
lost the timestamps on mouse over for all events. it also wastes a lot of
space on the right hand side to leave placeholders for the time stamps.
The previous design was much more clever about this. The pipelines are
still not implemented quite like the older design that is described in
the specs (which was implemened back few months ago - you found it at
some point in this session, remember?)"

These amend FST-B-12, FST-B-13 and FST-B-20..22:

- **FST-B-27 Open in LLM lives in the context menu only.** No hover
  or focus button for it. The entry's context menu (right click, the
  context-menu key or Shift+F10 on a focused entry, FEED-47) offers
  "Open in LLM" with the jump of FST-B-12.
  _Check:_ no `[data-fd-raw-llm]` button is visible on hover or focus;
  the context menu lists it and activating it switches the view.
- **FST-B-28 Times on hover and focus, taking no space.** Every entry
  shows its time on hover and keyboard focus (FST-22), the newest entry's
  time always (FST-21). No column or slot is reserved for times: the
  avatar column (FST-B-13) is the only right-hand reserve, and the text
  column runs up to it. The time appears as an overlay in the entry's
  header control area (the TUI PRD's Control Box: copy │ expand │
  `HH:MM`, shown on hover), over the header line's own empty right end or
  on an opaque chip that covers no text the reader needs; revealing it
  reflows nothing (0 px shift, FST-B-24). Round 3's mechanism (time and
  mark at the prose edge, commit c5299e802c) is the model.
  _Check:_ in the multi-author story the gap between the text column's
  right edge and the avatar column is ≤ 12 px; hovering any earlier
  entry shows its time; text boxes are identical before and during hover.
- **FST-B-29 Pipelines exactly as production and the TUI PRD.** The chat
  style reuses production's command rendering (`RanCard`'s
  `PipelineCommandDisplay`, Agent-Activity-TUI-PRD "Unified Command
  Display") rather than its own: the command is shown exactly once, with
  no stage list, badge or exit-code line at rest; each command name in
  its status colour (success, failure, skipped muted, running accent with
  a pulse); byte counts inline between doubled pipes `cmd1 |1.2K| cmd2`,
  their tooltip giving bytes, tokens and lines; a stop button ■ for a
  running command; multi-line pipelines. Clicking a command name expands
  that command's details (FST-B-21). Clicking a byte counter opens the
  **Output Inspection Modal** on that pipe's bytes (as the TUI PRD says):
  text with syntax highlighting and stderr gutter, or binary as a hex
  viewer with an ASCII column (FST-B-22's formats, now in the modal
  instead of inline). Production's `OutputInspectionModal` read its open
  state once, so RanCard's Inspect never opened it; that is fixed in the
  shared component with a test.
  _Check:_ the `pipeline` capture matches production's RanCard line for
  the same command; clicking a counter opens the modal (`binary`
  capture: hex + ASCII); the modal test opens and closes it by prop.

### 3.9 Orientation while scrolling; a Codex rendering bug (2026-11-23)

"when scrolling the feed, a shorter collapsed form of the last user
messages shtouch stick to the top of column (not obscured by outstanding
feedback items). This will help the user orient themselves when seeing
agent activity (the user will know which messages is the last one at the
time, most likely to affect the agent at the given moment). Something
else that I noticed is that in the Chat Codex prototype, the first agent
messages after the user message is bold. This looks like a mistake of
some sort"

- **FST-B-30 The user message in effect sticks to the top.** While the
  feed scrolls, the latest human message (self or another operator) whose
  top is at or above the top of the visible feed — the message in effect
  for the activity being read, not the newest overall — is shown stuck to
  the top of the feed's scroll area in a collapsed form: the author's
  avatar and colour (tint and edge as its bubble), one line of its text
  ellipsized, and its time; ≤ 32 px high. As the next human message
  reaches the top it replaces the previous one (sticky section headers);
  while the message itself is visible at the top, no copy is shown. A
  click (or Enter on focus) scrolls to that message and expands it.
  **Order:** outstanding feedback items (questions, approvals; TDP-REQ22,
  FEED-53) stay first at the top of the column; the sticky message sits
  directly under them, both fully visible, never overlapping. An open
  question grows in place ([feedback.md](feedback.md) FB-26, FB-27), in
  120 ms at Normal motion speed (`--motion-duration-fast`, scaled by
  `ui.motionSpeed`, at once with motion off; the operator, 2026-11-25: "The
  default speed for expanding questions/feedback-requests should be
  higher"): the strip grows down over the feed and this sticky message, and
  takes its collapsed height again when the question closes. The sticky message reflows
  nothing below it (an overlay over the scroll area with the scroll
  padding accounting for it), cross-fades ≤ 120 ms (instant under reduced
  motion), and works in both themes and for other operators' colours.
  _Check:_ a mid-scroll capture of the multi-author story shows the
  collapsed message under the pending question rows; scrolling past the
  next human message swaps it; its height ≤ 32 px; the text boxes of
  the feed's rows are identical with and without it.
- **FST-B-31 No accidental bold.** Agent prose renders at the prose
  weight; markup the agent emits as a heading or title (e.g. Codex's
  reasoning-summary `**Title**` line) renders as a quiet label or the
  FEED-68 heading style, never as bold body prose. Cause and fix are
  recorded in §6.
  _Check:_ in `components-taskdetails-activityfeed--codex-compact` no message
  paragraph has a computed `font-weight` ≥ 600 unless its source marks
  only a span as strong.

### 3.10 One pipeline renderer, inlay counters, reclaimed edges (2026-11-23)

"I don't understand how is it possible that the way the pipelines are
drawn is a bit inconsistent between the various stories. Are we violating
the DRY principle somewhere? I still don't quite like how much space ends
up empty on the right side of the central column where we draw the
timestamps. I think RanCard was implemented slightly differently in the
design I had approved in the past. It was drawing the pipe symbol
normally followed by a relatively dim text for the byte count (in
human-friendly notation that rounds it to a reasonable unit and
approximation when necessary). After the counter, the next command
follows naturally. It looks a bit like the inlay hints that some IDE
inject in code. I also don't like currently how much lost space we have
on the left hand side of file listing and command output listings. I
think we can draw the gutter in a better way to reduce this wasted
space."

These supersede the `|1.2K|` doubled-pipe wording of FST-B-20 and
FST-B-29:

- **FST-B-32 One pipeline renderer.** Every surface that draws a command
  line (production's feed, the chat and document prototypes, every story)
  renders it through one shared component in `webui/shared` (RanCard's
  command line) and formats bytes through one function
  (`webui/shared/src/lib/pipe-bytes.ts`). No second implementation
  exists; a test fails if a story or component draws pipelines or
  formats byte counts on its own.
  _Check:_ the test passes; the same command looks identical in the
  production and prototype stories.
- **FST-B-33 Inlay-hint byte counters.** After each `|`, drawn normally,
  the bytes that flowed through it follow as a dim inlay hint (smaller or
  dimmer, at most a subtle background, no border, no doubled pipes), in
  human-friendly units at about two significant digits, `~` when rounded
  (`213 B`, `~1.2 KB`, `~14 KB`, `~3.4 MB`); then the next command with
  normal spacing. Clickable (opens the inspector), tooltip with exact
  bytes, tokens and lines; command names keep their status colours.
  _Check:_ the `pipeline` capture shows `rg … | ~2.1 KB sort` style lines
  in every story.
- **FST-B-34 No empty band on the right.** The text column runs up to the
  avatar column; the avatar column is as narrow as the avatar plus a
  small gap (≤ 32 px in all); times are hover/focus overlays that take no
  width, and the newest entry's always-visible time reserves no column
  across entries. The gain in content width at 1280 and 1600 is measured
  and recorded.
- **FST-B-35 A lean gutter.** File listings, output and diffs keep line
  numbers at rest and open (FST-B-24) in a gutter as wide as the largest
  number's digits (tabular, smaller and dimmer than the code), separated
  by a hairline rather than padding, with minimal left padding and no
  double indentation from the card's padding plus the gutter's; the
  same in production's shared code, diff and output viewers where the
  feed uses them. The left waste before and after is measured and
  recorded.

- **FST-B-36 Avatars only where they are needed.** The operator
  (2026-11-23, verbatim): "Didn't one your previous designs somehow
  rendering the avatars inline only where they are needed?" An avatar is
  drawn only where the author or the model changes — the first entry of a
  run by the same author and model, as Slack and Discord group
  consecutive messages (FST-9; a sub-agent on another model shows its own
  mark) — and floats at that entry's top-right with the text wrapping
  around it; continuation entries use the full width up to the column
  edge. No column is reserved across entries. Where avatars appear, user
  and agent avatars sit at the same x near the right edge (FST-B-13 holds
  for the avatars drawn, not as a reserved column); the sticky user
  message puts its avatar at that x. This refines FST-B-13 and FST-B-34.
  _Check:_ continuation entries' text reaches within 8 px of the column's
  inner right edge; every drawn avatar has the same right x; the gained
  width at 1280 and 1600 is recorded; expanding moves nothing (FST-B-24).

- **FST-B-37 Times: hover chip + run header.** The operator's choice
  (2026-11-23): "Hover chip + run header". The first entry of a run
  (where its avatar is drawn, FST-B-36) shows its time next to the
  avatar, always visible; every other entry shows its time on hover or
  keyboard focus as a small opaque chip overlaid on its top-right corner
  (the popup surface, AA contrast), taking no width and reflowing
  nothing; the newest entry's time is always shown at its top-right. The
  chip never covers the entry's interactive controls (pipeline counters,
  the disclosure, a context-menu affordance): it offsets if it would.
  This supersedes FST-B-28's placement and, for chat, FST-B-8.
  _Check:_ the `hover` capture shows a chip on a continuation entry; text
  boxes are identical before and during hover; the chip's box intersects
  no button of the entry.

- **FST-B-38 Time/avatar variants to choose from.** Historical: the
  variants were reviewed, T1 was kept (FST-B-37, FST-B-41) and the
  prototypes are retired (FST-B-56); the `timeVariant` arg, the In Page
  stories and the T2–T4 code paths in `ActivityFeedView` and
  `activity-feed.css` no longer exist (removed 2026-11-27). The operator
  (2026-11-23, verbatim): "You can drop the old abandoned prototypes and build some for solving the timestamp/avatars issues". The chat prototype offers four
  treatments behind the story arg `timeVariant`, on the same In Page
  stories (multi-author, Codex, Claude Code), all with no reserved column,
  avatars only where the author or model changes (FST-B-36), drawn
  avatars at one x, sub-agent marks and the sticky user message:
  - **T1 hover chip + run header** (FST-B-37, the operator's earlier pick);
  - **T2 Slack-style avatar slot:** continuation entries keep a narrow
    (≈ 40 px) right margin where the time appears on hover;
  - **T3 time dividers + tooltip:** a centred quiet divider when more
    than 5 minutes pass between entries, exact times in tooltips;
  - **T4 inline:** the time dim at the end of the first line (after the
    author label for human bubbles), always visible.
    Each is captured at rest and hovered (1280, 1600, both themes) with a
    composite, its usable text width is measured, and a reviewer rates it;
    the operator chooses.

### 3.11 The operator's corrections of 2026-11-23 (third review)

"What are the principles of collapsing events? In compact mode, some
stand-alone tool uses are display in a non-collapsed fashion while others
aren't. I think a sing read file should look the same as the multiple
collapsed files. The current Chat Codex/Claude Code/etc is close to The
timestamp in messages from the user can appear below the avatar, not in
front of it. This will make more room for the message. I don't think the
message should start with "You" or the name - that's already shown in
the avatar. I don't need an always-on timestamp on the first agent event
as this pretty much always matches the timestamp of the user messages.
The avatar design should be optimized for 2-letter names. Right now the
cicle and the leters overlap. The font size within the instruction
composer should be the same as the font size in the activity feed. I
think the GUI type button should use a smaller box with a different
backgroun instead of a frame. The contrast with the larger GUI button
should not be high. When sub-agets are launched, I'd like to see the
opening prompt and the response in the expandable UI (for agent software
software where sub-agents work this way). What's the significance of
lines joining back in the RAW LLM view. Let's shorter RAW LLM to just
LLM. Is the font size in the changes pane larger? Would it be better to
use consistent font size in the content area in your opinion?"

These amend FST-B-1, FST-B-18, FST-B-25, FST-B-36/37 and CARD-46:

- **FST-B-39 Compact collapses every run of work alike.** The principle:
  in the Compact GUI style, every run of work calls (reads, searches,
  commands, edits, other tools) by one author between two prose rows
  (an agent message, a human message, a question, a sub-agent's report)
  is ONE collapsed one-line group row — a run of several kinds, a run of
  one kind and a run of a single call alike. Nothing distinguishes a lone
  call: "a sing read file should look the same as the multiple collapsed
  files". Its title is the width-fitted ladder of FST-B-48 (amended
  2026-11-23; the counts — "Read 1 file", "Read 3 files" — are now the
  ladder's last rung, and the "Read 1 file Chat.tsx" subject form is
  gone). The row has the same dot, chevron, dimming (FST-B-16) and
  members' indent as any group; opened, a run of N ≥ 2 calls shows its
  members in their one-line form, each expandable once (FST-B-11), and a
  single call shows its own content (FST-B-39a).
  Detailed and Full are unchanged (one row per call).
  _Check:_ in Compact no top-level row of the agent or a sub-agent is a
  lone call or a production per-kind group
  (`components/activity-feed/__tests__/gui-styles.test.ts`); a lone read renders as
  "Read utils.rs" (FST-B-48) and opens to its file text (FST-B-39a).

- **FST-B-39a A group of one opens to its call's content.** Operator
  (2026-11-25): "When an event like Read Cargo.toml is collapsed,
  expanding it expandes into the same single sub-event. I guess this is
  reusing an UI that's intended for the case of expanding into N events.
  THe correct solution is to expand it directly to the single event
  contents". A Compact group row of exactly one call ("Read Cargo.toml",
  "$ cargo test", "Edit main.rs") opens in ONE step to that call's own
  content — a read's file text, a command's output (and the rest of a
  multi-line command), an edit's diff — under the group's line, inside
  the group's open surface: no members guide, no nested one-line row of
  the same call, no second disclosure. The group's line, its title ladder
  (FST-B-48), dot, duration and disclosure are unchanged; the call's
  "less" closes the group. A single call with nothing to show (no output,
  no diff) has no disclosure. A group of N ≥ 2 calls opens to its N
  one-line rows as before (FST-B-18). One implementation: the group row
  draws the call's own row body without its line (`soleCallOf`,
  `GroupRow`), not a separate view.
  _Check:_ `components/task-details/__tests__/activity-feed.test.tsx`
  (the one-command group opens to its whole output with no
  `[data-feed-row]` inside; the three-read group opens to 3 rows) and
  `components/activity-feed/__tests__/gui-styles.test.ts` (`soleCallOf`).

- **FST-B-40 A human message is its bubble and its avatar.** No name
  (nor "You") leads a human bubble, an answer folded into a question, or
  the sticky message in effect: "I don't think the message should start
  with "You" or the name - that's already shown in the avatar" (the
  avatar's tooltip and the bubble's accessible name keep the name). The
  message's time sits BELOW the avatar, in the avatar column,
  right-aligned on the avatar's right edge, 11 px — never in front of it —
  so the bubble runs up to the avatar column (spacing: FST-B-49). A continuation message (no
  avatar) that is the newest shows its time in the avatar's place.
  Supersedes FST-B-1's inline operator name and FST-B-38's `t4` "after
  the author label" (`t4` now leads the bubble's first line with it).
  _Check:_ no bubble's text starts with the author's name; the time's
  box is under the avatar's box and right of the bubble's right edge.
- **FST-B-41 No pinned time on the agent's first entry after a human
  message.** That time "pretty much always matches the timestamp of the
  user messages", so the first agent entry of a turn that follows a human
  message (its run header, FST-B-37) shows its time only on hover or
  keyboard focus, as the same chip as every other entry, taking no width.
  Later run headers (a model change, a sub-agent) and the newest entry
  keep their always-shown time; an Executive turn summary keeps it (it
  closes the turn, so its time differs).
  _Check:_ at rest, the agent row after a human bubble shows its avatar
  but no time; hovering it shows the chip.

- **FST-B-42 Person avatars sized for two initials.** "The avatar
  design should be optimized for 2-letter names. Right now the cicle and
  the leters overlap." A circle cannot hold two 11 px initials (FEED-66's
  floor) inside an 18–20 px ring, so a person's mark is a rounded box
  (radius 5 px at 18 px, 6 px at 20 px): as tall as the model marks at the
  same place (18 px in the shared marks, 20 px in chat and the sticky
  message), at least square, 3 px of padding beside the letters, 11 px
  semibold, no negative tracking; it grows for wide initials ("WW") and
  grows leftward, so every avatar keeps one right x (FST-B-36). Model
  marks stay circles, which also tells people from models at a glance.
  _Check:_ "ZM", "CC", "WW", "AM" each leave ≥ 2 px between the letters'
  ink and the ring at every avatar size used (18 and 20 px).

- **FST-B-43 The GUI style box: a background, not a frame.** "I think
  the GUI type button should use a smaller box with a different
  backgroun instead of a frame. The contrast with the larger GUI button
  should not be high." The nested box of `[[E] GUI]` is 16 px (was 18),
  radius 3 px, with NO border: it is told apart only by its fill — the
  text colour at 9 % over the GUI choice (14 % on hover or while the
  popup is open; on the shown GUI choice, the accent at 14 %, 22 % on
  hover) — and its initial in the choice's own ink. The popup's style
  initials use the same frameless box. This supersedes FST-B-25's "1 px
  edge ≥ 3:1"; the 24 × 24 px target, the accessible name and the popup
  are unchanged. The box sits in front of "GUI" (FST-B-25, 2026-11-24): its
  4 px gap and the label's padding swap sides, so the segment's width, and
  the TUI and LLM segments' places, are the same whatever the style.
  _Check:_ the `gui-popup` capture shows `[[C] GUI]` with a frameless box
  a step darker or lighter than the GUI choice, in both themes.

- **FST-B-44 A sub-agent opens to its prompt and its response.** "When
  sub-agets are launched, I'd like to see the opening prompt and the
  response in the expandable UI (for agent software software where
  sub-agents work this way)." For every agent whose sub-agents take a
  prompt and return a response (Claude Code's `Task`/`Agent` tool, Codex's
  `spawn_agent`; the presentation table's `subagents.promptArgs`), the
  sub-agent row's expansion shows, in order, a **Prompt** section — the
  prompt the call started it with, as the call gave it (line breaks and
  markdown kept; `ActivityRow.prompt`) — and a **Response** section — its
  whole final report, as rendered markdown — then its steps when it has
  any. At rest the row is unchanged (its header and the report's preview).
  Both sections render at full contrast (FST-B-17). Production's
  sub-agent row (`ActivitySubAgentRow`) offers the same through a "Prompt
  and response" toggle (the prompt and the unclamped response, each under
  its label). The recordings carry both (`claude_code_all_events`'s
  `Task` call and its `<task-notification>` result, the synthetic
  session's `Explore` sub-agent), so no fixture was extended.
  _Check:_ opening the sub-agent row in the
  `Components/TaskDetails/ActivityFeed` stories `ClaudeCodeCompact` and
  `AuthorsAndModelsCompact` shows "Prompt" with the call's `prompt` and
  "Response" with the report; production's toggle shows both
  (`activity-feed-recordings.test.tsx`).

- **FST-B-45 The composer writes at the feed's prose size.** "The font
  size within the instruction composer should be the same as the font
  size in the activity feed." The instruction composer's text area
  (production's `InstructionsCard`, which the In Page stories render)
  uses the feed's prose font and size — Manrope at
  `--content-prose-size` (14 px) / `--content-prose-line` (1.55), was 11
  px mono — as CARD-46 already asked: what the user types looks like the
  bubble it becomes.
  _Check:_ the composer's computed font size equals a chat prose
  paragraph's (14 px) in every In Page story.
- **FST-B-46 One content type scale.** "Is the font size in the changes
  pane larger? Would it be better to use consistent font size in the
  content area in your opinion?" It was: the changes pane's diffs were 14
  px mono (`text-sm`) beside the feed's 12.5 px output, and the feed's
  markdown 13 px beside chat's 14 px. In our opinion, yes — one prose
  size and one code size across the content area reads as one document
  and lets the eye compare a diff with the output that produced it.
  Defined once in `webui/app/src/app.css`: `--content-prose-size` 14 px
  / `--content-prose-line` 1.55 and `--content-code-size` 12.5 px /
  `--content-code-line` 1.5. Prose: the activity feed, production's markdown
  (`.ah-markdown`: the feed's turns, the index), the composer, requirement card
  bodies (summary, criteria, their editor). Code: the activity feed's code,
  output and diffs (`CodeLines`, `--fd-code-size`), markdown code blocks,
  production's feed output (`ActivityRows`) and the changes pane's diffs
  (`DiffViewer`). Chrome — headers, badges, counters, labels, gutters,
  times — keeps its smaller sizes.
  _Check:_ a diff line in the changes pane, a feed output line and a
  fenced code block in agent prose have the same computed font size
  (12.5 px); the composer, chat prose and a requirement body have 14 px.

- **FST-B-47 "RAW LLM" is now "LLM".** "Let's shorter RAW LLM to just
  LLM." Every user-visible label says **LLM**: the centre view switch
  (GUI | TUI | LLM), its tab and tooltip, the footer's key group, the
  feed's "Open in LLM" (the chat entry's context menu, FST-B-27; the LLM
  request card's link), the Executive summary's menu, and the specs,
  tests and stories that name it. Identifiers stay (`raw-llm` view id and
  URL value, `llm-traffic`, `data-fd-raw-llm`, test ids); verbatim
  operator quotes keep their words.
  _Check:_ `git grep "RAW LLM"` in `webui/` and `specs/` finds only
  verbatim quotes.
- **Answered: the lines that join back in the LLM view.** They are the
  thread lanes of the list (LLM-Traffic-Visualizer.md § "Threads and
  lanes"): a git-graph gutter where lane 0 is the main conversation and
  every sub-agent (or auxiliary) conversation gets a lane of its own. A
  lane **forks** off the exchange whose response launched it (a
  `Task`/`Agent` call whose `prompt` equals the sub-agent's first user
  message), and **joins back** at the main-thread request that carries
  that call's `tool_result` — the moment the sub-agent's response
  returns into the main conversation (the request where the parent
  first reads it). Without an exact match the join is temporal: the
  first main-thread exchange that started after the sub-agent's last
  one ended. A lane that never joins back is a sub-agent whose result
  the main thread never received in the capture (still running, or
  killed).

### 3.12 Group titles that fit the line (2026-11-23)

"The collapsing should be Read {filename}, Read {file}, {file}, .., Read
N files (when there is not enough room), etc. The same goes for commands
(which can detailed first, then reduced to only the command name and
pipelines featuring only the command name before fully collapsing to N
commands)"

- **FST-B-48 A group's title is the most detailed form that fits.** A
  Compact group row (FST-B-39) shows the first candidate of its title
  ladder that fits its line, most detailed first; it re-picks when the
  column's width changes (a resize, a sidebar toggled) and moves nothing
  else (the title box takes the line's free space, the chevron right
  after the title). The ladder (`groupTitleLadder`,
  `webui/shared/src/lib/activity-feed/group-title.ts`, pure and unit-tested) per kind:
  - files read or edited: every name (`Read utils.rs`, `Read utils.rs,
config.toml, lib.rs`; at most six before `+N`) → fewer names and
    `+N` (`Read utils.rs, config.toml, +1`, … `Read utils.rs, +2`) → the
    count (`Read 3 files`). A single file is just `Read utils.rs`;
  - searches: their patterns → `+N` → `searched N patterns`;
  - commands: the full command lines (at most three), drawn by
    production's CommandLine (FST-B-32: highlighting, status colours,
    inlay byte counters; a multi-line command's first line and `…`) →
    the command names only, a pipeline or chain as its names joined by
    its operators (`Ran cargo, rg | sort | head`) → `+N` → `Ran N
commands`;
  - other tools: their names → `+N` → `used N tools`.
    A mixed run joins one segment per kind in order of first appearance
    (`Read utils.rs, edited lib.rs, ran cargo test`) and, step by step,
    degrades the segment that is currently the longest, until every
    segment is its count (`Read 3 files, edited 2 files, ran 5 commands`).
    Names and commands are in the code face; verbs in the sentence face.
    The row measures each candidate's natural width once (an invisible,
    inert copy, again when the fonts load) and a ResizeObserver reads the
    free width: no per-frame reflow. Only the last candidate is ever cut,
    with an ellipsis. The full sentence is the row's tooltip; `title` (the
    counts) stays the row's text for the Executive summary.
    _Check:_ `group-title.test.ts`; at 1600 px the synthetic session's
    runs show their file names and command lines, at 900 px names and
    counts, and no title but a last-rung one is cut; resizing the window
    re-picks the titles in place.

- **FST-B-49 Room around the time under a human avatar.** "The time stamp
  is to close to both the border of the user message and the avatar
  above it". The time under a human's avatar (FST-B-40) sits 6 px below
  the mark (a 4 px gap under the 24 px avatar box, more than the mark's 3
  px padding) and at least 12 px clear of the bubble's border; the time
  and the avatar keep one right edge with every other avatar
  (FST-B-36). The avatar column is in the flow (the avatar, the gap, the
  time), and the row grows to hold it, so the time is never clipped nor
  drawn over the next entry. This amends FST-B-40's "adds no height".
  _Check:_ the mark's bottom to the time's top ≥ 6 px; the bubble's
  right edge to the time's left ≥ 12 px; the time's right edge equals
  the mark's; the time's box is inside its row
  (`chat-round-2/avatar-time-zoom-*.png`).

- **FST-B-50 Dividers span the column.** "The N hidden events line is
  currently not spanning the entire width of the central column (it
  should be)". The `N hidden events` divider and the system dividers
  (FST-B-5) draw their rule from the feed's left content edge to its
  right content edge, over the avatar column (they had an 84 px blank
  before them), with the label centred on the column; a pinned time
  still sits at the right as on any row. Production's `· N hidden ·`
  marker has no rule, so nothing changes there.
  _Check:_ the divider's box equals the feed's content box horizontally
  and the label's centre is the column's centre
  (`chat-round-2/hidden-events-*.png`).

- **FST-B-51 The scenarios show the markdown renderer.** "The agent
  messages in the scenarios should feature more markdown features to
  demonstrate our markdown rendering (quoted symbols, tables, code
  snipepts, etc)". The synthetic multi-author session (the
  `authors-and-models` fixture; the recorded sessions stay untouched, as
  editing them would re-record) carries two realistic agent messages
  that between them use: h3 and h4 headings, bold and italic, inline
  code and quoted symbols (`RetryBudget::attempts`, `src/sync.rs`),
  fenced blocks in Rust, TypeScript, shell and diff (Shiki-highlighted),
  a table with left- and right-aligned columns, a numbered list with
  nested bullets, a blockquote, a GFM task list and a link. Code blocks
  render at the content code size (12.5 px, FST-B-46); a table or code
  line wider than the column scrolls inside its own box.
  _Check:_ `chat-round-2/markdown-*.png` in both themes; every code
  block's computed size is 12.5 px; no table widens the column.

- **FST-B-52 A spacing knob, Comfortable by default.** "I think we can
  afford just a little bit more vertical whitespace between
  lines/paragraphs in the compact mode (we can also have a configuration
  knob for it)". The activity feed's vertical rhythm comes from three
  variables on its root, set by a per-GUI-style personal setting,
  `ui.activity.styles.<style>.spacing` (ETS-REQ16; ☐ production has no
  store or Settings control for it yet, so the feed's `spacing` prop, set
  by the `Components/TaskDetails/ActivityFeed` stories, stands in):

  | Spacing                 | `--feed-line-height` | `--feed-paragraph-gap` | `--feed-row-gap` |
  | ----------------------- | -------------------: | ---------------------: | ---------------: |
  | Tight (the old density) |                  1.5 |                   4 px |             0 px |
  | Comfortable (default)   |                  1.6 |                   6 px |             2 px |
  | Relaxed                 |                  1.7 |                   8 px |             4 px |

  The line height is the agent's and the humans' prose; the paragraph
  gap separates paragraphs, lists, quotes, tables and code blocks; the
  row gap is added to every gap between rows (4 px in a turn, 12 px
  between turns, 8 px at dividers — FST-B-6); work lines inside one strip
  stay flush (24 px lines). Every style defaults to Comfortable.
  _Check:_ the `AuthorsAndModelsTight`, `AuthorsAndModelsCompact` (the
  default) and `AuthorsAndModelsRelaxed` stories of
  `Components/TaskDetails/ActivityFeed` (`chat-round-2/spacing-*.png`); the computed line
  height of a prose paragraph is 1.5 / 1.6 / 1.7 × 14 px.

- **FST-B-53 Pipe bytes in the recorded scenarios.** The operator
  (2026-11-24, verbatim): "But I'm looking at the Prototypes / In Page /
  Chat Feed Coverage story and I don't see them". Root cause: the
  `webui_feed_coverage` recording carries no `pipeline_stages` — the
  recorder does not capture per-stage byte counts for an agent's shell
  calls (its Bash `tool_result` has only the final output and an unknown
  exit code, 4294967295) — so the model splits the command itself with
  every `outputBytes` unknown, and CommandLine draws no hint (FST-28:
  nothing is invented). The collapsing was not the cause (an opened
  group's row had no hints either). Fixes, the recordings untouched:
  - the stories' events pass through `withProvenPipeBytes`
    (`stories/fixtures/feed-recordings.ts`): a `… | sort | uniq -c` tail's recorded
    output gives back exactly what `uniq -c` and `sort` read, so those two
    pipes get their exact byte counts and text; every other pipe stays
    unknown;
  - the command ladder (FST-B-48) reduces plain commands and chains to
    their names before a pipeline, so the line with the hints is the last
    full line to go.
    At 1600 px with both sidebars open the coverage run's full pipeline
    line (614 px) is wider than its 545 px title, so the title shows names
    and the hints appear when the group is opened; at 1920 px the title
    itself shows them. The real fix is the recorder capturing the stages
    (`pipeline_stages`) for shell calls — out of this round (it re-records).
    _Check:_ `components/activity-feed/__tests__/pipe-bytes.test.tsx` (the coverage
    scenario renders `data-pipe-bytes` in the title and in the opened
    group's command row).

### 3.13 One feed in the product (2026-11-24)

The operator (2026-11-24, verbatim): "I think it's time that we retire
the prototypes and integrate the latest version of the Chat feed as the
official agent activity interface. We don't need to call it chat
anymore as well"

- **FST-B-54 Cards inside the feed.** The feed draws as its own rows
  every row but four kinds of event, which keep their production cards
  inside the feed's column (`cards/render-card.tsx`): an agent question
  (its choices, answer field and lifecycle — pending, sent, resolved,
  the chosen option; e2e `agent-question-*`), a plan, a sub-agent's
  events (`sub_agent`, `sub-agent-card` and its drill-down) and a
  delegation. The answer a human gave to a question is folded into its
  card (FST-B-4's folded reply is the card's resolved state). Everything
  the timeline did around the rows stays: hydration of the REST events
  and the live stream, terminal status, the question lifecycle, file-path
  links in agent text (M6, the daemon's `link_spans`: the text with its
  links instead of rendered markdown), the branch insertion points
  between top-level rows and the dimming after a fork (M8), the running
  session's Stop at the end of the feed (`hero-stop-button`), Jump to
  latest (the small round button in the bottom-right corner with the
  unseen count, [FEED-51](activity-feed.md)), the seek to a moment (TDP-REQ7), a polite announcement of new
  rows. The e2e test ids the feed's surfaces carry are kept
  (`activity-timeline`, `activity-timeline-scroll-container`,
  `jump-to-latest-button`, `loading-indicator`).
  _Check:_ `ActivityFeed.test.tsx`, `activity-feed.test.tsx`,
  `agent-question-m6-resolution.test.tsx`, `click-to-open-file.test.tsx`,
  `fm3-thought-link.test.tsx`, `SharedSessionView.test.tsx`.
- **FST-B-55 A long session is a virtual list.** From 150 top-level rows
  only the rows near the viewport are in the DOM, between two spacers,
  measured as they render (the shared `createRowVirtualizer`, TDP-REQ7's
  "the GUI feed is virtualized"); a seek is an index lookup and a scroll.
  The bound holds for expanded rows too: the members of an expanded Compact
  group (FST-B-18) and the entries of an unfolded Executive turn
  (FST-B-19) are windowed with the top-level rows, so expanding a group of
  3,000 calls puts only the members near the viewport in the DOM; they stay
  inside their parent row (no fork point between them), and the expanded
  row's header keeps focus and its place on screen.
  Group titles (FST-B-48) measure in one batch per frame and code blocks
  on their resize observer's first report, so a scroll that mounts rows
  lays the page out once. Measured on the 2,000-call story
  (`LongSession*`, about 4,200 events; Storybook dev build, headless
  Chromium, 1280 × 900): before, Detailed rendered all 2,201 rows (about
  72,000 DOM nodes; scroll frames p50 180 ms, p95 237 ms) and Compact all
  401 (6,800 nodes; p50 20 ms, p95 27 ms); windowed, 28 and 41 rows (about
  1,000 and 840 nodes; scroll frames p50 about 40 ms in both, most of it
  Storybook's dev runtime; an idle frame in that environment is p50
  16.7 ms, p95 32 ms).
  _Check:_ `activity-feed.test.tsx` (a 5,000-event session renders a
  bounded number of rows; a seek lands on its row).
- **FST-B-58 Search within the session.** Ctrl+F or `/` in the feed opens
  the search bar of POP-33
  ([modals-and-popups.md](modals-and-popups.md)). It matches over all of
  the session's events: the members of collapsed groups and the rows that
  the current GUI style or verbosity hides count too. Each match has a
  stable id (the event id and its offset). Moving to a match expands its
  group and any clamped text that holds the match, scrolls its row into the
  virtual list's window, and highlights the match with the token. For a
  hidden row it reveals the hidden run in place, as "Show hidden events
  here" does (AFP-REQ2); the GUI style does not change. Escape closes the
  bar and returns focus to the row it came from. "N of M" counts matches, not rows.
  ☐ Planned:
  [WBG-M16](../../../milestones/2026-11-30-WebUI-Brief-Gaps.milestones.org).
- **FST-B-56 No "chat", no prototypes.** The feed is "the activity feed":
  no identifier, class, story title or spec says chat; every class and
  custom property has the `af-` prefix (the GUI style control keeps
  `gsc-`); the prototype frame, renderer registry, the `Prototypes/Feed
Styles` stories, the timeline's card view (`ActivityTimeline`,
  `ActivityRows`, `HeroCard`, the per-type cards the feed no longer
  draws, the timeline search overlay, `AgentActivity`) are deleted; the
  feed's search is FST-B-58.
  `withProvenPipeBytes` (FST-B-53) is a stories-only stand-in.

### 3.14 The pending fork (2026-11-25)

The operator (2026-11-25): "When I click a fork here button, the position
where the fork starts should continue to show an indicator "The fork will
start from here". In the instructions composer, the current "Fork Point"
label at the top of the composer should read Fork Instructions. Both
indicators should have a button that can be used to dismiss the potential
fork. Once the fork is dismissed, the timelne gets back to normal (events
past the fork point are no longer dimmed) and the instruction composer
returns to its normal state". On the wording: "The in-timeline label for the
fork can also be something shorter like "Fork starting point" or "Fork starts
here". Up to you and the agent who will be working on the visual design to
make it pretty".

The operator, later the same day: "The original spec defines that within
the regular timeline, clicking fork here was supposed to move the
insturction card to the position where the fork starts. Let's try to
implement this spec. I'll refine it a bit now. If the user scrolls the
timeline in such a way that the fork instructions composer would fall off
the screen, it sticks to either the top or the bottom of the screen
depending in which direction the fork point is (on which side it would have
fallen off). I guess we need to display the fork instructions label only in
this "sticked to the edge" state since the fork point is no longer visible
on screen. We can integrated the label in a better way with the
instructions card to make sure it looks good when sticked to both edges".

- **FST-B-57 The pending fork's place: the inline fork composer.** The
  page holds at most one pending fork (TDP-REQ7); the feed draws it from
  the host's `forkCardId` (the card the fork follows) and owns no fork
  state of its own. Where the fork starts (the branch insertion point after
  that card), the point's hover-only "Fork here" gives way to the slot the
  page moves its Instructions Card into (`onForkSlot`; the divider that
  read "Fork starts here" is gone): an 8 px gap (`.af-fork-point`, the
  point the page measures), the slot `.af-fork-slot`, and an 8 px gap after
  it, all direct children of the feed's row list. The slot is a panel: the
  feed's surface, the structural hairline (`--border-default`), 8 px
  radius, no coloured frame and no left-edge accent bar (Design-System.md
  "Borders" rules 4 and 7). It is `position: sticky` with `top` and
  `bottom` 8 px inside the scroller, above the sticky message band: while
  its place is on screen it scrolls with the rows; when the fork point is
  above the viewport it stays at the top edge, when its place is below it
  stays at the bottom edge, and it returns inline as the point comes back
  into view, with no jump (the browser keeps it). Stuck, it carries the
  popup shadow (`--shadow-popup`) and Jump to latest is lifted above it
  (`--af-jump-lift`). Which edge (`data-edge`: `inline`, `top`, `bottom`)
  is computed from the point's and the scroller's geometry on scroll and
  resize (`forkComposerEdge`, webui/shared/src/lib/activity-feed/
  fork-composer.ts), the rule `position: sticky` follows; the card shows its
  "Fork Instructions · from HH:MM ↑/↓" strip only when stuck; inline it
  shows only its × ("Cancel the fork") at the top right (CARD-36). A
  long session's virtual list keeps the fork's row rendered wherever the
  viewport is (`keepRowId`), so the stuck card never leaves the DOM. The
  rows after it are dimmed (`.af[data-dimmed]`, 45 %). Choosing another
  point moves the slot, and the card with it; cancelling (the card's ×, inline or in the strip, or
  Esc in the composer) removes the slot, the card returns to the bottom,
  the point offers Fork here again and nothing is dimmed.
  **Placement.** Fork points (and so the slot) stand only between
  top-level rows (`beforeRow`), never inside one: an agent question's card
  (prompt, choices, answer field, Send) is one row. In Executive, a finished turn's
  unfolded entries (FST-B-19) are inside that turn's row: their list has
  no `beforeRow`, so no fork point stands between them. The feed's root is
  its own stacking context (`isolate`), so a point (z-20) never paints or takes
  the pointer over the question strip growing over the feed. The operator,
  2026-11-25: "There is an issue within the dialogs. The "fork here" UI
  appears when the mouse is on the line that separates the content/choices
  from the submit button": a feed point under the open question had won the
  strip's z-20 by document order.
  _Check:_ `ActivityFeed.test.tsx` (the slot after its card, moved,
  cleared; the question is one row, the feed isolated),
  `fork-composer.test.ts` (the edge from geometry), `activity-feed.test.tsx`
  (an expanded Executive turn has no fork point between its entries), `task-details-questions.test.tsx` (no fork
  point in an open question, the custom form included),
  `BranchInsertionPoint.test.tsx`, `task-details-fork.test.tsx` (the card moves in and out with its draft,
  caret and focus; the label only while stuck); stories
  `pages-taskdetails--card-fork-mode` (inline), `--card-fork-stuck-top`,
  `--card-fork-stuck-bottom` and `--card-fork-dismissed`.

## 4. Anti-patterns (in addition to FEED §8)

- A style that wins vertical economy by hiding facts (AFP-REQ1) or by
  shrinking text below 11 px.
- Bubbles for every agent tool call (chat style); margins that eat the
  measure below 560 px (document style); rails as the only author cue
  (compact log).
- Author tints above 8 %, or author hues borrowed from status colours.
- A model mark that changes size between kinds or overlaps text.

## Appendix A. Decisions and history

The feed was chosen over two other proposals, both dropped: **style A,
"compact log"** (one dense line per event, rails as the author cue;
dropped in round 3) and **style C, "document"** (the session as a
written report, margins and headings; dropped with the choice of the
chat style). Their requirements (`FST-A-*`, `FST-C-*`) are retired.

### A.1 The operator's requirements (2026-11-21, verbatim)

"Ideally, we'll make efficient use of the vertical screen - right now the
rows that name the model consume a lot of space. The model can be reduced to
an avatar-like icon floating in the upper right corner of the event for
example. Color coding can be used to distinguish between user messages and
agent messages, etc (including different colors for messages sent by other
operators)."

### A.2 Round 4: the operator's corrections (2026-11-22, verbatim)

"OK, the "Chat" family is emerging as the winner so far, but I'd like to
make few corrections to it: 1) The collapsing behavior goes a bit too far
right now. The information that's currently displayed in DETAILS and RAW
EVENTS should really be accessible only through the RAW LLM interface. The
first level of collapsing that contains real task-specific content is
good. 2) The user messages baloons seem to have maximum width which is not
OK. The invariant in the design that should exist is that the avatar icons
for users and agents should be horizontally aligned (positioned near the
right edge of the central column). 3) I think we can put a bit more
emphasis on the agent prose by slightly dimming the contrast of Read,
Edit, etc events. The expanded content doesn't have to be dimmed, because
the user has clearly indicatd interest in reading it. 4) The demonstrated
scenarios don't include example of coalescing across event types (read 3
files, execued 5 tools). I'd like to see that. 5) pipeline commands should
be first displayed in the way that the current feed displays them (as a
single line mimicing how a shell command might look, with syntax
highlighting, color coding of successful/failed/not-executed and still
running commands, with the byte counters displayed after the pipes, etc -
it's all in the spec, right?). I expand the details about a particular
command by clicking on it. Clicking the byte counter expands the bytes
that have flown through the pipe. if they are text only, they expand as
text. If they are binary, they expand as a hex dump plus text column. 5)
Care should be taken to ensure that expanding an event doesn't move its
text around - right now it moves because line numbers are displayed when
expanded and they are not displayed when not expanded. I suggest
displaying them in both modes. 6) Let's assign labels to the GUI styles -
Executive, Compact (cross-event coalescing), Detailed, Full. The GUI
button will be drawn like [GUI [E]] where the E is a nested slightly
tinted box which when clicked shows the popup menu for selecting the GUI
style. […]"

The rest of point 6 (the Executive style's HTML turn summary written by
the manager) is specified separately; here only its place in the feed is
shown (FST-B-19). Consequences: the chat style (§3) is the direction; the
document style (§4) and the compact log (§2) stay as they are, for
reference. The requirements below bind the chat style and supersede, for
it, FST-24's steps 3–4 (details, raw), FST-25's "reachable from the entry"
for the facts listed there (they are reachable through LLM instead),
FST-B-9's details/raw nesting, FST-B-10's "no line numbers at Default",
FEED-24's "gutter only when expanded" and the TUI PRD's "clicking the byte
indicator opens the Output Inspection Modal". Each is testable as its
_Check:_ line says.

### A.3 Round 3: the operator's review of round 2 (2026-11-21)

#### A.3.1 The operator's words (verbatim)

"I think the chat and the document are promising directions, but I would
suggest few things to be visible: 1) the time of the last message should be
visible without mouse over. The time of the previous entries can be show on
mouse over. Eveything should be expandable to the nitty gritty details as I
have requested. The advanced way we show pipelines should be there
information-wise, when the respective entries are expanded. The designs are
also perhaps not visually compelling enough. They need to be evaluated in
the context of the full task details page."

Consequences: style A (compact log, §2) is dropped; styles B (chat, §3) and
C (document, §4) are developed further. The requirements of the first
round (the model mark at the event's top-right with its name in the
tooltip, FST-6..11; colour by author with distinct stable colours for other
operators, colour-blind safe, FST-1..5; vertical economy, FST-15..17) still
hold. The requirements below are added; each is testable as its
_Check:_ line says.

#### A.3.2 Times

- **FST-21 The newest entry's time is always visible.** The newest entry
  (the last top-level row that has a time and is not a system row) shows
  its time without hover, in the format the feed uses for times: the
  production feed's 24-hour `HH:MM:SS` (`formatTimestamp` in
  `ActivityTimeline.tsx`; the activity-feed brief sets no other format,
  only ≥ 11 px and tabular figures, FEED-66/69), `--text-secondary`
  (≥ 4.5:1), the full local date and time in its tooltip. When a newer
  entry arrives, the time moves to it.
  _Check:_ the `rest` capture shows the time on the last entry; in the DOM
  the newest row's `[data-testid=fd-time]` is visible (opacity 1) with no
  hover or focus.
- **FST-22 Earlier entries show their time on hover and on keyboard
  focus.** The time of every other entry is revealed while the pointer is
  over the entry and while the entry or anything inside it has keyboard
  focus (`:focus-within`; every entry is reachable with Tab or the feed's
  arrow keys, FEED-48). The time sits in a fixed slot that exists at rest
  (it changes opacity only), so revealing it moves nothing: 0 px layout
  shift. The reveal fades in ≤ 120 ms, instantly with
  motion off (Design-System.md § Motion).
  _Check:_ the bounding boxes of the entry's text are identical before
  and during hover; Tab onto an earlier entry shows its time; the `hover`
  capture shows an earlier entry's time.
- **FST-23 Where the time sits** is per style (FST-B-8, FST-C-8) and never
  overlaps the model mark, the hover actions or text.

#### A.3.3 Full expandability

- **FST-24 Every entry expands, step by step.** Every entry of every kind
  (group members included) has a disclosure: a real button with a ≥ 24 ×
  24 px target, `aria-expanded`, Enter / Space to step, Escape to
  collapse. Each step reveals more, locally to that entry (AFP-REQ1):
  1. **rest**: the entry as the level shows it (clamped output, one-line
     group, one-line thought);
  2. **open**: the full text: the full message or thought, the full
     output, the full diff, every member of a group, a pipeline's stages
     (FST-27);
  3. **details**: the entry's facts (FST-25) as a compact definition list,
     with the actions Full output (the production output inspector), Copy
     and, for LLM requests, Open in LLM;
  4. **raw**: the raw wire event(s) behind the entry, as formatted JSON,
     with Copy.
     The step is visible on the entry (`data-fd-level`, and the disclosure's
     label says what the next step shows: "Show details", "Show raw event").
     _Check:_ in each recording, stepping every entry to raw reaches every
     event of the session (the AFP-REQ1 completeness test); the `expanded`
     capture shows one entry at details + raw.
- **FST-25 Nothing the production feed can reveal becomes unreachable.**
  The facts of an entry include, whenever the events carry them: the tool
  name and its full input (formatted JSON), the command, the working
  directory, the exit code, the duration and the start and end times, the
  output size in bytes and lines and its stderr lines, the diff in full,
  the model (friendly name and raw id), the author's identity, the
  sub-agent's name and id, the source event types and count (production's
  level-3 list), and for technical rows the LLM request's model, tokens
  and cost. Everything the production feed shows at its highest verbosity
  (Everything: technical rows inline, full outputs, source events), in
  any card, tooltip or modal (the output inspector's full output with
  stderr marks, byte total and exit code; Copy; Open in LLM; hidden
  events) is reachable from the entry.
  _Check:_ for each production card field, a reviewer finds the same fact
  at some step of the same entry (a checklist per row kind in the review).
- **FST-26 Expanded content stays in the column.** Long values and JSON
  scroll inside their own box (details ≤ 320 px high, raw ≤ 420 px), code
  wraps or scrolls horizontally inside its block, never the page; an
  expanded entry is visibly one unit (a contained surface or a continuous
  rail), so the reader sees where it ends.

#### A.3.4 Pipelines and command chains

- **FST-27 Same information as production's pipeline rendering.** A
  command that is a shell pipeline or a chain (`|`, `&&`, `||`, `;`)
  shows, when its entry is open, the information of production's
  `RanCard` / `PipelineCommandDisplay`
  (`webui/shared/src/components/task-details/cards/RanCard.tsx`, FEED-23):
  - every stage's command, syntax-highlighted;
  - every stage's status in colour **and** text (`ok`, `exit N`,
    `skipped`, `running`; colour is never the only cue, FEED-1);
  - the operator between stages;
  - the bytes on each pipe (`1.2K`, the exact byte count in the tooltip);
  - skipped stages muted and labelled;
  - the overall exit code, the output with its stderr marks and
    `… +N lines`, the full output in the inspector, Copy, and Stop while
    running.
    At rest the command is one line coloured per stage, as production's
    inline grammar; open, one row per stage (index, command, status, bytes).
    The look may differ from production; no fact may be missing.
    _Check:_ the `pipeline` capture of the multi-author session shows a
    four-stage pipeline with bytes, a failing middle stage and a chain with
    a skipped stage; a reviewer ticks each bullet above.
- **FST-28 Unreported stages are not invented.** When the agent reports no
  per-stage results (the three recordings carry no `pipeline_stages`),
  the stages are parsed from the command, unreported statuses show `—`,
  the overall exit is shown on the last stage, and one quiet line says
  "stage results not reported by the agent". The synthetic session carries
  real per-stage results.

#### A.3.5 Visually compelling

- **FST-29 A confident hierarchy.** At most three levels of emphasis per
  entry (primary prose, secondary work lines, tertiary metadata), with
  one deliberate type scale shared by both styles: prose 15 px / 1.6
  (document) or 14 px / 1.55 (chat); work-line headers 13 px (verb
  medium); code and output 12.5 px mono / 1.5; metadata 12 px (11 px only
  for times and margin labels). Spacing on a 4 px rhythm (4, 8, 12, 16,
  24): one value between lines of a turn, one between turns, one inside
  surfaces.
- **FST-30 Refined author colours and surfaces in both themes.** The
  author hues (FST-3) are re-tuned on the real page backgrounds; humans'
  surfaces are tints ≤ 8 % or a raised surface one step above the page,
  with a 1 px edge ≥ 1.4:1 in light and dark; light is designed, not a
  dark inversion (FEED-80..82); no author hue reads as a status hue next
  to warning or error frames (§6 finding: the olive operator hue).
- **FST-31 Polished details.** Avatars (person marks with legible initials
  — two initials need ≥ 20 px; model marks per FST-6/7, the small-tier
  ring visible at ≥ 3:1), rails, bubble and margin treatments, the hover
  state (a ≤ 4 % row tint and the actions at the top-right, FEED-46), the
  focus ring (FEED-48) and the expanded state (FST-26) are drawn with the
  same radii (6 / 10 / 12 px), hairlines and shadows as the rest of the
  page (task-details.md §4–5).
- **FST-32 Modern mainstream polish for professional developers**, judged
  against the feed sets of [benchmarks.md](benchmarks.md) (Claude Code
  web, Cursor, Windsurf Cascade, Devin, Codex, Linear's activity, Slack
  threads). Reviewers rate visual appeal explicitly, beside conformance.
  _Check:_ the review summary rates visual appeal ≥ 8.

#### A.3.6 Evaluation in the full task details page

- **FST-33 In the page.** Each style is shown and judged inside the real
  task details page (top bar, instruction card, view switch, right
  sidebar, status bar) on the real recordings `claude_code_all_events`,
  `codex_all_events`, `webui_feed_coverage` and the synthetic multi-author
  session: Storybook `Prototypes/Feed Styles/In Page`, story ids
  `prototypes-feed-styles-in-page--<style>-<recording>` (`current`,
  `chat`, `document`). Captures at 1280, 1600 and 1920 wide, both themes,
  in four states: `rest` (the page at the newest entry), `hover` (an
  earlier entry's time), `expanded` (one entry at details + raw),
  `pipeline` (a pipeline open); one full-page composite per style.
  Reviewers rate the whole page against [task-details.md](task-details.md)
  and this document, visual appeal included.
- **FST-34 Prototype-only harness.** The page's feed takes the style from
  `ActivityFeedOverrideContext`, which only the In Page stories set; with
  no override the page renders the production `ActivityTimeline`
  unchanged.

### A.4 Captures and review (round 4)

- **FST-B-26** Captures in `~/.cache/ah/design-captures/feed-styles-r4/`:
  chat and current, In Page, 1280/1600/1920, dark and light, states
  `rest`, `group` (a cross-type group open), `pipeline` (at rest),
  `stage` (a stage open), `binary` (a binary pipe open), `shift` (a
  before/after overlay per FST-B-24), `gui-popup` and `executive`; one
  composite. Reviewers rate the whole page with the chat style against
  this document and [activity-feed.md](activity-feed.md), visual appeal
  explicitly; target ≥ 8, at most three iterations.

### A.5 Measured vertical economy

Measured with `feedStyle` × recording at 1280 (feed column 495 px), dark,
Default verbosity, nothing expanded; px = the feed's content height
(`scrollHeight`, or the content's own height when shorter than the
viewport); % of `current`, measured in the same frame. The brief's "today"
(3148 / 3850 / 1580 px, FEED-59) predates two production changes
(script-written files as edit cards; `rm` folded into a group), so
`current` now measures lower on two recordings.

| Recording                | current | compact-log r1 / r2       | chat r1 / r2              | document r1 / r2          |
| ------------------------ | ------- | ------------------------- | ------------------------- | ------------------------- |
| `claude_code_all_events` | 3128    | 1758 (56 %) / 1927 (62 %) | 1771 (57 %) / 1875 (60 %) | 1649 (53 %) / 1738 (56 %) |
| `codex_all_events`       | 3490    | 2164 (62 %) / 2258 (65 %) | 2163 (62 %) / 2205 (63 %) | 2089 (60 %) / 2134 (61 %) |
| `webui_feed_coverage`    | 1454    | 846 (58 %) / 814 (56 %)   | 847 (58 %) / 851 (59 %)   | 769 (53 %) / 772 (53 %)   |

Round 2 capped prose at ≤ 75 real characters (FEED-63, FST-17), which
costs height on the prose-heavy recordings; every style still passes the
FEED-59 gate (≤ 65 %; compact-log on `codex_all_events` by 0.3 %). Only
the document style reaches the ≤ 55 % target, on one recording. The
per-style targets of FST-A-8 (45 %), FST-B-7 (55 %) and, on two
recordings, FST-C-7 (60 %) were not reached: agent prose is about 770 px
of `claude_code_all_events` in every style, and the recordings' messages
carry hard line breaks that the shared markdown renderer keeps. Every row
kind meets its FEED §3.1 budget in all three (one-line tool, edit, group
and thought rows 20–26 px against 28; a command with one output line
39–44 px against 56; hidden markers 16–20 px; the model-name row 0 px).

#### Round 3: in the full task details page

Measured in the page (`Prototypes/Feed Styles/In Page`, `measure-page`)
at 1280 (feed column 492 px), dark, Default verbosity, nothing expanded,
the feed scroll container's `scrollHeight`; frame-story values (FST-15) in
brackets, against the frame's `current` 3128 / 3490 / 1454.

| Recording                | current (page) | chat r3                    | document r3                |
| ------------------------ | -------------- | -------------------------- | -------------------------- |
| `claude_code_all_events` | 3148           | 1893 (60 %) [1893, 60.5 %] | 1744 (55 %) [1744, 55.8 %] |
| `codex_all_events`       | 3850           | 2222 (58 %) [2222, 63.7 %] | 2151 (56 %) [2151, 61.6 %] |
| `webui_feed_coverage`    | 1580           | 888 (56 %) [888, 61.1 %]   | 790 (50 %) [772, 53.1 %]   |
| multi-author synthetic   | 3068           | 1911 (62 %)                | 1716 (56 %)                |

Both styles pass FEED-59 (≤ 65 %) on every recording with the round-3
additions (times, disclosures, pipelines at rest); the document style
folds its margin below 560 px of column (all of 1280).

#### Round 4: the chat style after the operator's corrections

In the page at 1280, dark, the Compact GUI style (cross-type groups),
nothing expanded, after the final iteration: `claude_code_all_events`
1801 px (57 % of 3148), `codex_all_events` 2214 (58 % of 3850),
`webui_feed_coverage` 865 (55 % of 1580), the multi-author session 2135
(70 % of round 3's `current` 3068; the session gained the cross-type run,
three pipelines with stage output and the binary pipe). Previews at rest
show at most two lines (FST-B-24 keeps their gutter).

### A.6 Review of the proposals

- **FST-18 Group.** `feed-styles` (README catalogue): each style ×
  the three recordings × 1280 and 1600 × dark and light, top and middle
  scroll positions, plus the synthetic multi-author story
  (`…--authors-and-models-<style>`) and one composite per style. Captures:
  `~/.cache/ah/design-captures/feed-styles-r<N>/`.
- **FST-19 Rating.** Each style is rated on its own against
  [activity-feed.md](activity-feed.md) (summary + 1–10); a style below 7
  gets one more round. **Target ≥ 8** (FEED §9). The styles are not ranked
  against each other: the operator chooses.
- **FST-20 Stop.** A style stops iterating at ≥ 8 with only minor notes, or
  after 4 rounds (escalate with screenshots).

#### Review results (rated against activity-feed.md, not ranked)

Rounds 1–2 rated the feed alone in a frame; round 3 rated the whole task
details page with the style in it (FST-33), visual appeal separately
(VISUAL), in three iterations; the round-3 stop rule was ≥ 8 or three
iterations.

| Style       | r1   | r2   | r3 it. 1 (visual) | r3 it. 2 (visual) | r3 it. 3 (visual) |
| ----------- | ---- | ---- | ----------------- | ----------------- | ----------------- |
| compact-log | 6/10 | 7/10 | dropped           | —                 | —                 |
| chat        | 7/10 | 7/10 | 7 (6)             | 7 (7)             | 7 (7)             |
| document    | 6/10 | 8/10 | 7 (7)             | 7 (7)             | 7.5 (7)           |

Round 3 met the operator's asks in both styles: the newest time at rest,
earlier times on hover and focus with no shift (FST-21/22); every entry
steps to details and raw (FST-24/25); open pipelines tick every FST-27
bullet on the synthetic session's wire stages (4-stage failing pipeline
with bytes on every pipe, a chain with a skipped stage), the recordings
show the parsed fallback (FST-28). Fixed from §6 of round 2: `new` on
edits, the olive operator hue (palette re-planned, FST-3), Default line
numbers, the repeated error, crowded inline labels, `· N hidden events ·`,
the faint small-tier ring, the 20 px person mark, the answer shown twice.

Open findings after round 3 (for Phase 2):

- **chat:** three right edges at 1600/1920 (prose ≈ 730 px, marks ≈ 750,
  work-line metadata and pipeline boxes ≈ 1000) leave a ragged band; the
  `self` bubble reads left-aligned at 1920; the person mark sits apart
  from an operator's bubble; a recovered chain's `ok · stage 1 failed`
  in amber is ambiguous; prose and work lines too close in emphasis
  (FST-29).
- **document:** at 1920 the text block stops ≈ 250 px short of the column
  edge (centre it or pin the marks to the column edge); the open stage
  table shows bytes twice (pipe and output size) and 11 px status text;
  a failing middle stage under an overall `exit 0` needs an amber note;
  opened output clips mid-word; an open entry's header scrolls away;
  "Raw event" does not toggle its label; full names at 1280 vs first
  names at 1920; the light "Agent" chip edge is weak.
- **page (production, outside the feed):** the centre column is 492 px at
  1280 (TDP-17), which folds the document margin and squeezes pipelines;
  the right sidebar's light theme has dark diff blocks (TDP-42);
  `OutputInspectionModal` reads `isOpen` once, so RanCard's Inspect never
  opens (the prototype's details mount it only while open).

Round 4 (chat only, §R4; two independent reviewers per iteration,
the whole page, VISUAL / RATING): iteration 1 7/7 and 7/7; iteration 2
7/7 and 8/8; iteration 3 (final) 8/8 and 8/8. The before/after
measurements of FST-B-24 pass at 0 px for a read, a command and a
cross-type group at every width and theme (expanding now leaves follow
mode, which had pinned the bottom and moved the text).

Open findings after round 4 (chat):

- Executive: the opened turn's events appeared above the summary; the
  operator chose below (2026-11-23, FST-B-19), fixed after the round.
- A recovered chain (`cargo build … || echo failed`, overall exit 0) has
  a green status dot beside "stage 1 failed": a warning dot or "exit 0"
  in text is needed.
- At 1280 the pipeline line can wrap between arguments, not only at
  operators; the overall size can read as a pipe counter; "running" can
  drop to its own line. Meta belongs in a fixed slot.
- Stage output is clipped at the panel's right edge with too faint an
  affordance; soft-wrap with a hanging gutter instead.
- The time slot (≈ 70 px) between text and avatars is mostly empty; the
  model marks are faint in light.
- An opened group gains a border and fill (no text moves, but the card
  appears).
- Page (production): the right sidebar takes ≈ 800 px at 1920; the light
  sidebar's dark diff blocks (TDP-42).

After the operator's second review (3.8, 3.9; two passes of two
reviewers): 7/7 and 7/7, then 7 (visual 8) and 7 (visual 7). Decisions
and results:

- FST-B-27: Open in LLM only in the context menu (right click, the
  ContextMenu key, Shift+F10); no hover button, none in the Executive
  summary.
- FST-B-28: no time slot; the text column ends 10 px from the avatar
  column; a time shows on the hovered or focused entry (and the newest)
  in the avatar column. Chat shows `HH:MM` (the TUI Control Box format;
  `HH:MM:SS` collided with work-row sizes), seconds and date in the
  tooltip: this deviates from FST-21's `HH:MM:SS`.
- FST-B-29: chat renders production's `PipelineCommandDisplay` (exported
  from `RanCard.tsx` with additive props), counters `|3.0K|` (production
  now reads `K` as the TUI PRD writes it, was `KB`), only `exit N` or
  `running` after the line; a counter opens the Output Inspection Modal
  (new bytes mode: hex with an ASCII column, zero bytes muted, `*` for
  repeated rows); the modal follows `isOpen` (RanCard's Inspect opens
  it; `output-inspection-modal.test.tsx`).
- FST-B-30: the sticky message (32 px) sits under the question rows,
  mirrors a bubble with its avatar in the avatar column, swaps as the
  next human message passes the top.
- FST-B-31: cause: a chat rule gave a turn's first paragraph weight 520
  and the heading colour, and `reflow` merged the whole first message into
  that paragraph; removed. The recording has no `**Title**` lines;
  production's Codex feed was not affected. (The check's ≥ 600 threshold
  would not have caught 520: read it as "> the prose weight".)

Open findings after the second review (for the operator):

- Light theme: production's pipeline token colours (flags amber, running
  cyan, counters violet, the stop glyph) are about 2–2.5:1 on white, and
  the light success colour reads blue next to the not-executed muted
  colour; the same in production's RanCard (fix the tokens there).
- At rest a failing stage is said only by colour plus the trailing
  `exit N` (production's grammar); a reviewer asks for a per-stage text
  cue.
- Production's command line sits on its own code surface without a
  status dot and has an `Inspect · 44B • 3 lines` footer; chat keeps its
  row dot and opens the inspector from the counters and the context menu.
- The sticky message is recomputed on scroll only (missing after an
  Executive turn opens until the next scroll); a sliver of the row below
  can show under it.
- Stage output wraps without a hanging indent; an Explore row's hover
  time can drop under its status text; an answer bubble folded into a
  question is left-indented while top-level bubbles end at the right.

After 3.10 (FST-B-32..38), measured and reviewed (one reviewer per
variant; the operator chooses):

- FST-B-32/33: one renderer (`webui/shared/.../cards/CommandLine.tsx`)
  and one formatter (`formatBytes` in `lib/pipe-bytes.ts`, 1024-based)
  replace three pipeline renderers and about ten byte formatters (RanCard,
  the inspector, attachments, the LLM traffic table, the admin and
  portal usage views, the prototype); a guard test
  (`one-pipeline-renderer.test.ts`) fails on a second one. Counters are
  dim inlay hints (`| ~2.1 KB sort`). Reviewers: the hint's pill
  background is a little heavy; drop it to text only or a fainter tint.
- FST-B-34/36: avatars only where the author or model changes, floated;
  continuation text gains 34 px (434 → 468 at 1280, 594 → 628 at 1600).
- FST-B-35: gutter as wide as the digits, 11 px, hairline: 28 px less
  left indent in the prototype's output, 30 px in RanCard's output; the
  same in DiffViewer.
- Usable width per variant, continuation / first line of a run (1280;
  1600): T1 468 / 404 (628 / 564); T2 428 / 428 (588 / 588); T3 468 / 436
  (628 / 596); T4 about 432 then 468 / 404 (592 then 628 / 564).
- Ratings (RATING, VISUAL): **T1** hover chip + run header 7, 7 (the
  chip can cover a row's byte size; the run header crowds "Done · 8s
  03:04"); **T2** avatar slot 5, 7 (still a reserved 40 px band, 6 px
  less than before); **T3** dividers + tooltip 5, 7 (no visible time on
  hover or focus; the < 1 min recordings show no gap divider); **T4**
  inline 5, 6 (times right-aligned, a column of identical times).
- The document style and compact log are removed (FST-B-38); the only
  folder under `stories/prototypes/` is `feed-styles`.

Captures (not in git): `~/.cache/ah/design-captures/feed-styles-r3/`
(`<style>-<recording>-<width>-<theme>-<state>`, 1280/1600/1920 × dark/
light × rest/hover/expanded/pipeline) and one full-page composite per
style, `composite-{current,chat,document}.jpg`; round 2 in
`feed-styles-r2/`.

### A.7 Open questions of the proposal rounds

- Which style (or which mix: e.g. A's line grammar for work inside B's
  turns)?
- Provider marks: plain glyphs/monograms (the prototype default, consistent
  with AL44's "never a provider's logo") or the providers' own logos (as
  TDP-REQ23 says; licensing / brand guidelines)? One decision for every
  surface (feed, model chip, account limits).
- Should model tier (Opus/Sonnet/Haiku) be visible on the mark (ring,
  tick), or only in the tooltip?
- Should `self` messages be right-aligned (chat) in every style?
