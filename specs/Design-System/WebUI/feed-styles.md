<!-- cspell:words AREQ AREQs coalesced deuteranopia protanopia tritanopia achromatopsia monogram OKLCH oklch signifiers -->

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
prototype-only `feedStyle` story arg (`current`, `compact-log`, `chat`,
`document`). Production (`ActivityTimeline`) is not touched; Phase 2 turns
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

## 1. Shared foundations (all three styles)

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
  - `subagent` 305 (violet);
  - `system` neutral (chroma 0), shown only as quieter type (FEED-7);
  - `operator-0..7`: hues 345, 325, 175, 115, 345, 325, 175, 115 — four
    hues at two lightness tiers (115 olive replaced 228, which read as the
    brand cyan in dark and as `self`'s blue in light; text contrast 10.3 /
    7.2 dark, 5.3 / 8.2 light) (tier 2: L −0.10 in both themes, 0.68 dark / 0.42 light — a lighter light-theme tier fails 4.5:1) so
    eight operators stay distinct, each paired with its initials (FST-5).
- **FST-4** Other operators' colour index = a stable hash (FNV-1a 32-bit)
  of the operator's identity (account id; the display name only when no id
  exists) modulo 8; a second operator in the same session that hashes to a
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

| Style       | r1   | r2   | Open findings after r2 (for Phase 2)                                                                                                     |
| ----------- | ---- | ---- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| compact-log | 6/10 | 7/10 | an answer shown twice (Answered row + the operator's message); a clipped multi-line command header; `−0`, `+1 lines`; codex at 64.7 %    |
| chat        | 7/10 | 7/10 | an edit of an existing file labelled `new`; the olive operator hue near the warning frame; line numbers in Default output                |
| document    | 6/10 | 8/10 | failed tools repeat the error in the header detail; the inline margin label crowds the sub-agent task at 1280; `· 12 ·` without "hidden" |

Shared findings: the dashed (small-tier) ring is too faint at 40 % to
separate a Haiku sub-agent from its parent (FEED-15); two initials crowd
the 18 px person mark; no pipe byte counts (the recordings carry none);
no 900 px or colour-blind captures yet. Captures and one composite per
style: `~/.cache/ah/design-captures/feed-styles-r2/composite-<style>.jpg`
(r1 in `feed-styles-r1/`).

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
