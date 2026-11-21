<!-- cspell:words AREQ AREQs coalesced deuteranopia protanopia tritanopia achromatopsia monogram OKLCH oklch signifiers Eveything -->

# The central column's alternative feed styles — design proposals

**Prefix:** `FST` (shared), `FST-A`, `FST-B`, `FST-C` (per style) ·
**Status:** design-first proposals for the operator to choose from; nothing
here changes production rendering. · **Yardstick:**
[activity-feed.md](activity-feed.md) (`FEED-*`): every style must pass it,
including its hard gates (FEED-1, FEED-10, FEED-23, FEED-58/59, FEED-63,
FEED-65, FEED-66, FEED-70). · **Prototypes:** Storybook
`Prototypes/Feed Styles` (`webui/app/src/stories/prototypes/feed-styles/`),
rendered on the real recordings `claude_code_all_events`,
`codex_all_events` and `webui_feed_coverage` through the production
presentation rows (`presentActivity`, AFP-AREQ1..6), behind a
prototype-only `feedStyle` story arg (`current`, `chat`, `document`;
`compact-log` was dropped in round 3, §0), and inside the real task
details page (`Prototypes/Feed Styles/In Page`, FST-33). Production (`ActivityTimeline`) is not touched; Phase 2 turns
the chosen style(s) into a `data-feed-style` attribute with tokens and a
toolbar global / app setting
([design campaign](../WebUI-Design-Brief.md#review-groups)).

## The operator's requirements (2026-11-21, verbatim)

"Ideally, we'll make efficient use of the vertical screen - right now the
rows that name the model consume a lot of space. The model can be reduced to
an avatar-like icon floating in the upper right corner of the event for
example. Color coding can be used to distinguish between user messages and
agent messages, etc (including different colors for messages sent by other
operators)."

## 0. Round 3: the operator's review of round 2 (2026-11-21)

### 0.1 The operator's words (verbatim)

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

### 0.2 Times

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
  shift. The reveal fades in ≤ 120 ms, instantly under
  `prefers-reduced-motion`.
  _Check:_ the bounding boxes of the entry's text are identical before
  and during hover; Tab onto an earlier entry shows its time; the `hover`
  capture shows an earlier entry's time.
- **FST-23 Where the time sits** is per style (FST-B-8, FST-C-8) and never
  overlaps the model mark, the hover actions or text.

### 0.3 Full expandability

- **FST-24 Every entry expands, step by step.** Every entry of every kind
  (group members included) has a disclosure: a real button with a ≥ 24 ×
  24 px target, `aria-expanded`, Enter / Space to step, Escape to
  collapse. Each step reveals more, locally to that entry (AFP-AREQ1):
  1. **rest**: the entry as the level shows it (clamped output, one-line
     group, one-line thought);
  2. **open**: the full text: the full message or thought, the full
     output, the full diff, every member of a group, a pipeline's stages
     (FST-27);
  3. **details**: the entry's facts (FST-25) as a compact definition list,
     with the actions Full output (the production output inspector), Copy
     and, for LLM requests, Open in RAW LLM;
  4. **raw**: the raw wire event(s) behind the entry, as formatted JSON,
     with Copy.
     The step is visible on the entry (`data-fd-level`, and the disclosure's
     label says what the next step shows: "Show details", "Show raw event").
     _Check:_ in each recording, stepping every entry to raw reaches every
     event of the session (the AFP-AREQ1 completeness test); the `expanded`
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
  stderr marks, byte total and exit code; Copy; Open in RAW LLM; hidden
  events) is reachable from the entry.
  _Check:_ for each production card field, a reviewer finds the same fact
  at some step of the same entry (a checklist per row kind in the review).
- **FST-26 Expanded content stays in the column.** Long values and JSON
  scroll inside their own box (details ≤ 320 px high, raw ≤ 420 px), code
  wraps or scrolls horizontally inside its block, never the page; an
  expanded entry is visibly one unit (a contained surface or a continuous
  rail), so the reader sees where it ends.

### 0.4 Pipelines and command chains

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

### 0.5 Visually compelling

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

### 0.6 Evaluation in the full task details page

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

## 1. Shared foundations (both styles)

### 1.1 Author roles and colours

- **FST-1** Five author roles, as in FEED-1..9: `self` (the viewer),
  `operator` (another human), `agent`, `subagent`, `system`. Each row has
  exactly one; the prototype derives it from the event (`user_input` with no
  `userName` or the viewer's own id → `self`; with another `userName` /
  identity → `operator`; sub-agent rows and their members → `subagent`;
  technical, hidden, orchestration, starting point → `system`; everything
  else → `agent`).
- **FST-2** Author colour tokens, both themes, defined once
  (`--author-self`, `--author-agent`, `--author-subagent`,
  `--author-system`, `--author-operator-0..7`), in OKLCH so lightness is
  constant across hues:
  - dark: marks/rails L 0.78 C 0.13; name text the same (≥ 4.5:1 on
    `--surface-page` #05070d);
  - light: marks/rails L 0.52 C 0.15 (≥ 4.5:1 on #ffffff as text, ≥ 3:1 as
    a mark).
- **FST-3** Hue plan (degrees, OKLCH), chosen so no author hue is a status
  hue (FEED-3: success ~145, running/active ~50, warning ~90, error ~25) and
  none is the brand cyan (~200, reserved for links, focus and running —
  FEED-81):
  - `self` 262 (blue);
  - `agent` 250 at chroma 0.03 (a cool neutral: the agent writes most rows,
    so its cue is the mark and the rail, not a hue);
  - `subagent` 290 at low chroma (a greyed violet, dark L 0.74 C 0.05,
    light L 0.48 C 0.05): it is always paired with its own model mark and
    a dashed rail, which frees the violet band for operators (round 3);
  - `system` neutral (chroma 0), shown only as quieter type (FEED-7);
  - `operator-0..3` (round 3; dark L/C, light L/C): rose 350 (0.76/0.15,
    0.54/0.18), orchid 312 (0.72/0.17, 0.48/0.19), lilac 295 (0.87/0.07,
    0.40/0.15), steel blue 235 (0.70/0.11, 0.44/0.09); `operator-4..7` the
    same hues at the other lightness, used only from a fifth operator on.
    Every author hue is ≥ 35° from the status hues and brand cyan (olive
    115 read as warning next to the question callout in round 3); text
    contrast ≥ 7:1 dark, ≥ 5.6:1 light; the closest pair among `self`,
    `subagent` and `operator-0..3` is ΔE OK 0.098 dark / 0.084 light (≥
    0.08 required). Each operator is also paired with initials (FST-5).
- **FST-4** Other operators' colour index = a stable hash (FNV-1a 32-bit)
  of the operator's identity (account id; the display name only when no id
  exists) modulo 4 (round 3; was 8); a second operator in the same session that hashes to a
  taken index takes the next free one (FEED-4). Same operator, same colour
  on every page and in both themes.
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
  variants:** the specs disagree on brand artwork (TDP-AREQ23 asks for "the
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
  events name one. No hard-coded names (TDP-AREQ24).

### 1.3 Row kinds every style styles

Every style renders each kind below, at each verbosity (Summary, Default,
Detailed, Everything; AFP-AREQ4) — the prototypes take `verbosity` as an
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

- **FST-12** Every kind keeps every fact of today reachable (AFP-AREQ1):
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

## 2. Style A — "Compact log"

**Dropped in round 3** (the operator, 2026-11-21: "the chat and the
document are promising directions"). Kept for the record; FST-A-\* no
longer bind, and the prototype no longer renders it.

A dense, single-column log in the spirit of Claude Code's TUI and a CI log,
for the power user who scans: one line per fact, a left author rail, marks
at the right.

- **FST-A-1 Grid.** Every row is `[3 px rail · 8 px] [16 px state glyph ·
6 px] [text] [right detail] [18 px mark]`; one left text edge for all
  kinds (FEED-64). Header lines are 24 px (13 px Manrope, the verb medium);
  output lines 18 px (12 px JetBrains Mono).
- **FST-A-2 Author rail.** A 3 px rail runs the full height of an author
  run, in the author colour; its **pattern** carries the role without hue:
  `agent` solid, `subagent` dashed (4/3), `self` double (two 1 px lines),
  `operator` dotted, `system` none. A new run starts with the mark (FST-9)
  and a 6 px gap; rows inside a run are 2 px apart.
- **FST-A-3 Messages.** Agent prose at 14 px / 1.5 directly in the row
  (no header line), measure ≤ 75 real characters (`50ch`, round 2); a one-line message is 28 px. Human
  messages: the name ("You", "Alice") inline at the start of the first line
  in 12 px semibold author colour, then the text; a 6 % author tint behind
  the whole message block (≤ 8 %, FEED-8).
- **FST-A-4 Tools and commands.** `● Read src/lib.rs` + muted right detail
  (`120 lines`, `2.1 s`); output under a `⎿` connector, ≤ 4 lines at
  Default, `… +N lines` appended to the last line. A command is
  `$ cargo test` in mono with the exit-coloured bullet and `exit 1` in text
  when non-zero; stderr lines prefixed by a muted `!` gutter mark.
- **FST-A-5 Edits.** `✎ src/utils.rs  +13 −1` one line; at Detailed an
  inline diff ≤ 12 lines in the diff tokens.
- **FST-A-6 Groups, thoughts, hidden, technical.** Group header one line
  with `▸`/`▾`; members indented 16 px with a 1 px guide. Thought:
  `✻ first sentence…  +N lines` italic `--text-secondary`, 24 px. Hidden:
  `· 12 hidden ·` 18 px, centred on the text column. Technical: 18 px mono
  muted.
- **FST-A-7 Questions.** A 3 px warning rail (solid, plus the label
  "Question" in text), choices as 32 px buttons; answered collapses to
  `✓ Answered: <choice>` in the answerer's colour.
- **FST-A-8 Target.** ≤ 45 % of today's transcript height (3148 → ≤ 1417
  px for `claude_code_all_events` at 1280).

## 3. Style B — "Chat"

A conversation in the spirit of Slack threads and Claude.ai: humans speak
in bubbles, the agent answers in open blocks, its work folded into a quiet
"work" strip inside the turn.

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
- **FST-B-10 Round-2 findings fixed (§6).** An edit of an existing file is
  never labelled `new` (only a file the session created); the operator hues
  are re-tuned away from the warning hue (FST-30); output at Default has no
  line numbers (FEED-24: a gutter only when expanded past the clamp).

## 4. Style C — "Document"

A prose-first document in the spirit of Linear's issue activity and a
well-set changelog: the agent's reasoning reads as paragraphs, tool work
becomes footnote-sized lines, authors live in a left margin.

- **FST-C-1 Margin.** An 88 px left margin column (64 px in round 1: labels wrapped) (≥ 560 px column; below,
  the margin folds into an inline 12 px label before the first line) holds
  the author label for the first row of a run: the person mark or the role
  word ("Agent", "Sub-agent: Explore") in 11 px uppercase tracking 0.04 em
  in the author colour, and the time (11 px tabular, `--text-secondary`).
  The model mark floats at the top-right of the run's first paragraph
  (FST-6).
- **FST-C-2 Prose.** Messages and completion summaries at 15 px / 1.6,
  measure `29em` (≈ 66 real characters), 8 px paragraph spacing; human messages as a block quote
  with a 3 px author rail, the name in the margin.
- **FST-C-3 Work as footnotes.** Tool calls, commands, edits and groups are
  12.5 px lines (20 px) in `--text-secondary` with a small state glyph, set
  as a tight list under the paragraph they follow; outputs 12 px mono,
  16 px lines, ≤ 3 lines at Default with `… +N lines`. Failures switch the
  line to `--text-primary` with the error glyph and `exit N`, so failures
  stand out of the quiet footnotes (workflow 2).
- **FST-C-4 Thoughts.** An italic one-line aside `✻ thinking: …` in the
  footnote size, expandable.
- **FST-C-5 Questions.** A boxed callout (1 px warning edge, 6 % warning
  tint), label "Question" in the margin, 32 px buttons.
- **FST-C-6 System rows.** Margin-only notes (hidden marker as `· 12 ·` in
  the margin plus a hairline), technical rows as footnote lines.
- **FST-C-7 Target.** ≤ 60 % of today.
- **FST-C-8 Time (round 3).** The time sits in the margin under the
  author label (the run's first entry) or, for later entries of a run, in
  the margin at the entry's first line, in the FST-21/22 slot.
- **FST-C-9 Expansion (round 3).** A footnote line steps through the FST-24
  ladder in place; open, it becomes an indented panel under the line,
  with a hairline rule on its left continuing the footnote's glyph column.
- **FST-C-11 Run label (round 3).** Entries are grouped into author runs;
  the run's label is one style for every author (a 12 px semibold
  sentence-case chip in the author colour on its tint, beside the 20 px
  mark). In the wide form (column ≥ 560 px) the label is sticky in the
  margin while its run scrolls (20 px high, top 4 px: within FEED-53's
  ≤ 24 px); in the folded form (< 560 px, e.g. 1280) it sits before the
  run's first line and is not sticky, since it would cover the text.
- **FST-C-10 Round-2 findings fixed (§6).** A failed tool says its error
  once (on the result line, not again in the header detail); the inline
  (narrow) margin label never crowds a sub-agent's task at 1280 (it moves
  to its own 16 px line or truncates with the full text in the tooltip);
  hidden markers say "hidden" (`· 12 hidden ·`).

## 5. Measured vertical economy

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

### Round 3: in the full task details page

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

## 6. Review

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

### Review results (rated against activity-feed.md, not ranked)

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

Captures (not in git): `~/.cache/ah/design-captures/feed-styles-r3/`
(`<style>-<recording>-<width>-<theme>-<state>`, 1280/1600/1920 × dark/
light × rest/hover/expanded/pipeline) and one full-page composite per
style, `composite-{current,chat,document}.jpg`; round 2 in
`feed-styles-r2/`.

## 7. Anti-patterns (in addition to FEED §8)

- A style that wins vertical economy by hiding facts (AFP-AREQ1) or by
  shrinking text below 11 px.
- Bubbles for every agent tool call (chat style); margins that eat the
  measure below 560 px (document style); rails as the only author cue
  (compact log).
- Author tints above 8 %, or author hues borrowed from status colours.
- A model mark that changes size between kinds or overlaps text.

## 8. Open questions for the operator

- Which style (or which mix: e.g. A's line grammar for work inside B's
  turns)?
- Provider marks: plain glyphs/monograms (the prototype default, consistent
  with AL44's "never a provider's logo") or the providers' own logos (as
  TDP-AREQ23 says; licensing / brand guidelines)? One decision for every
  surface (feed, model chip, account limits).
- Should model tier (Opus/Sonnet/Haiku) be visible on the mark (ring,
  tick), or only in the tooltip?
- Should `self` messages be right-aligned (chat) in every style?
