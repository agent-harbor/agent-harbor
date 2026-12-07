<!-- cspell:words AREQ Codex catppuccin ratatui xterm asciicast lazygit -->

# Agent Activity TUI — design directions

Status: proposal (2026-12-07). Nothing here is implemented; the mockups are
hand-authored ANSI frames, not captures. It answers the operator's review of
the TUI stories:

- "aim for something that uses less borders, more background colors as logic
  separators of cards/content … collapsed, but expandable event details like
  in the WebUI version"
- "user and agent activity cards separated purely by terminal background, not
  borders"
- "The TUI designs don't look good at all. They are readable only under some
  of the themes/terminal choices. They are not attractive at all as well.
  Typically third-party agents have much fancier UIs."

**Mockups:** Storybook `TUI/Design Directions` (stories `Gutter`, `Feed`,
`Slabs`; files in `webui/app/src/stories/tui/design/<direction>/`), the same
`claude_code_all_events` session as the TUI/Agent Activity captures, beside the
recorded Claude Code TUI. **Check:**
`webui/app/src/stories/tui/__tests__/design-directions-contrast.test.ts`.

Inherits [Agent-Activity-TUI-PRD.md](../Agent-Activity-TUI-PRD.md) (AAT-AREQ1..4),
[TUI-Color-Theme.md](../TUI-Color-Theme.md) (TCT-AREQ2),
[WebUI/activity-feed.md](WebUI/activity-feed.md) (FEED-1..9, FEED-60..74).

## 1. Findings

### What the native agents do (recorded Claude Code 2.1 and Codex, 120x36)

- **A glyph gutter, one text edge.** Every item starts with a one-cell mark
  in column 0 (`●` message or tool call, `❯` the user, `✻`/`✶` the live
  spinner, `•` in Codex); text starts at column 2 for all of them. Bodies
  hang under a `⎿` (Codex `└`) at column 2 with text at column 5. The eye
  scans the gutter; nothing else frames an item.
- **Colour only on marks and data.** Claude paints with five colours: the
  default foreground, one grey (256-colour 242) for hints, green for success
  marks and added lines (a dark green background, 256-colour 22), red/pink
  for keywords and errors, and reverse video for the cursor. Codex is the same
  plus bold verbs (`Ran`, `Explored`, `Spawned`), dim secondary text and a
  syntax-coloured command line. Text the reader reads is always the default
  foreground.
- **Sentence-case verbs and the subject in the header.** `Update(src/utils.rs)`,
  `Ran python3 -c …`, `Read 1 file`. No uppercase labels, no timestamps per row.
- **Collapsed by default, with a counted affordance.** `Thought for 3s (ctrl+o
to expand)`, `… +3 lines`, `Added 7 lines`: the summary is a sentence and
  says how much is hidden.
- **Rhythm.** One blank row between items, none inside one; prose wrapped at
  about 64–76 characters; full width only for code and diffs.
- **Chrome is minimal and fixed.** An input line, a one-line status
  (`⏵⏵ bypass permissions on · esc to interrupt`), a spinner row with an
  elapsed time and token count. Claude's input sits between two hairlines;
  Codex separates turns with one hairline. Neither boxes anything else.

### Why ours looks worse (captures of `claude_code_all_events`, bands style)

- **Shouting labels and raw payloads.** `NATIVE-SESSION WROTE`, `RAN Task`,
  `USED 3 TOOLS` in bold role colours lead every row; the first row of a
  card often shows raw protocol text (`<task-notification>`,
  `<local-command-caveat>`, the Task tool's "internal metadata" notice).
  The natives show none of this.
- **Boxes inside boxes.** A `surface` band with an inset `code_bg` band inside
  it, both full width, reads as nested rectangles; with one blank row between
  every band the screen becomes stripes. Line numbers are glued to the code
  (`1//! Utility…`).
- **Right-edge noise.** `00:00 · 07:13 ▸` on every header, including a
  meaningless `00:00` duration.
- **Unselected cards are dimmed** in the open-one step: 47 % of the
  non-space cells fall below the floors of §5 under Catppuccin Mocha, down
  to 1.3:1.

### Where ours is unreadable

Measured with the rule of §5 on the `rest` step (the share of non-space cells
below its floor):

| Theme            | Palette          | Below floor | Main cause                                                            |
| :--------------- | :--------------- | ----------: | :-------------------------------------------------------------------- |
| catppuccin-mocha | (RGB)            |        11 % | grey labels on `surface` (4.4:1)                                      |
| solarized-light  | (RGB)            |        12 % | muted text on the cream bands (3.2–3.4:1)                             |
| terminal-dark    | Solarized dark   |        36 % | default fg on ANSI 0 bands (4.1:1); dim text (2.1:1)                  |
| terminal-dark    | xterm            |        31 % | ANSI 0 is the background: bands vanish; ANSI 8 bands under text (3.2) |
| terminal-light   | Catppuccin Latte |        57 % | ANSI 7/15 bands under text (3.7 / 4.4:1); dim (1.9:1)                 |
| terminal-light   | Solarized light  |        38 % | ANSI 7 bands (3.6:1); dim (1.9:1)                                     |

What the palettes allow, measured on their published colours:

- **Dim (SGR 2)** halves the foreground in xterm.js. The default foreground
  dimmed is 2.2:1 on Solarized dark and 2.3:1 on Latte. Dim ANSI 7 on the
  default background passes 3:1 on every dark palette (3.4–4.4).
- **ANSI 8 as text** is the background on Solarized (1.0:1).
- **Bands:** ANSI 0 is the background on xterm; on Solarized dark the
  default foreground is 4.1:1 on it but ANSI 7 is 10.6:1. On light palettes
  no ANSI background carries body text at 4.5:1 (Latte 7: 3.7, 15: 4.4).
- **Accents as text:** red fails on Solarized dark (3.2) and xterm (3.6);
  blue fails on xterm (2.2); every light palette's green and yellow fail even
  3:1 (Latte green 2.96, Solarized green 2.97).

## 2. Rules every direction keeps

1. **Text is the default foreground; colour goes on marks.** Status, author
   and kind are a coloured one-cell glyph (≥ 3:1) next to text in the default
   colours (FEED-1: colour is never the only cue, the glyph's shape differs
   too: `●` `✓` `✗` `◇` `✻` `❯`).
2. **Secondary text** is a distinct role: in RGB themes a grey ≥ 4.5:1 on
   every surface it sits on; on terminal-dark ANSI 7 + dim, only on the
   default background (never inside a band); on terminal-light the default
   foreground (dim and ANSI 8 are not readable there).
3. **Bands only from what the palette guarantees.** RGB themes: any surface.
   terminal-dark: ANSI 0 with ANSI 7 text, never dim. terminal-light: reverse
   video (the palette's own foreground/background pair). A band is never the
   only separator: a glyph and the blank row carry it where the band
   vanishes (xterm's ANSI 0).
4. **Headers are sentences:** a sentence-case verb and the subject
   (`Update src/utils.rs`), the hidden amount (`+7 −0`, `+8 lines`, `5
events · 8s`) and `▸`/`▾`. Protocol payloads are rendered (a finished
   sub-agent is `◇ Sub-agent finished`), never shown raw at rest.
5. **Selection** is the selected card's band (RGB, terminal-dark) and a `›`
   pointer in column 0 of its header row (every theme, the only cue on
   terminal-light). No borders, no left bar, nothing dimmed.
6. **Motion** follows `ui.motion` and `ui.motionSpeed`: a running card's mark
   is a new theme spinner, `card_running` (TUI-Color-Theme.md → Spinners:
   frames `✻ ✶ ✳ ✢ ·`, 120 ms, `color:warning`, Alt `✻`), its interval scaled
   by the speed factor (×1.5 / ×1 / ×0.6); its elapsed time ticks once a
   second. With motion off the mark is the static Alt and the time still
   updates. Opening a card moves nothing above it (AFP-AREQ8). (The mockups
   show a finished session, so no spinner is drawn.)
7. **One composer and one status row** at the bottom: the composer is a band
   in the user's colour (what you type becomes a user band), the status row
   is plain text with key hints right-aligned.

## 3. Direction A — Gutter (recommended)

- **Principle:** the native agents' conventions, so the view reads like the
  agent's own TUI, plus what they lack: every card collapses and opens in
  place, rows carry the hidden amount and status, and the user's turns are
  backgrounds.
- **Anatomy at rest:** `● Verb  subject` with meta right-aligned (`8 lines ▸`,
  `+7 −0 ▸`, `failed`); a failed call shows its one-line reason under `⎿`;
  agent prose is `●` + text wrapped at 84; a thought is `✻ Thought  <first
line>` in secondary italic with `+N lines ▸`.
- **Open:** the body hangs under `⎿` at column 6: output lines, or a diff
  with line numbers, `+` in green and added rows on a green-tinted band (RGB
  only; ANSI themes colour the sign and the text), ending `… +N lines ⏎ full
file  y copy diff`.
- **User vs agent:** the user's turn is a full-width band with padding rows
  (Mocha: a 10 % peach tint of `base`; terminal-dark: ANSI 0; terminal-light:
  reverse video). The agent's turn is the terminal's own background.
- **Colour roles:** Mocha: text `#cdd6f4`, secondary `#9399b2` (`#a6adc8` on
  bands), marks green/red/peach/teal. terminal-dark: default fg, dim ANSI 7,
  marks ANSI 2/1/3/6, band ANSI 0 + ANSI 7 text. terminal-light: default fg
  for all text, marks ANSI 4 (blue) and 1 (red), success `●` in the default
  colour, bands reverse.
- **Versus the natives:** matches their calm and scanning speed; beats them
  on disclosure (any card opens in place, not one global ctrl+o), on
  selection and on light terminals (Claude's grey hints and green diff
  backgrounds are 256-colour constants that do not follow the palette).

## 4. Direction B — Feed

- **Principle:** the WebUI feed: each turn is one surface, and turns are told
  apart only by background, as the operator asked.
- **Anatomy:** a turn header (`◆ Claude  Sonnet 4.5 … 07:13 · 1m 07s`, or `❯
You … 07:13`), then the turn's items with one left text edge (column 6,
  glyphs at 4, FEED-64): prose, and tool rows as an aligned table (`✓ Read
project.toml … lines 1–8 ▸`, verb column 9 wide). A sub-agent opens to
  its members, indented one step (FEED-6).
- **Open:** the body is an inset on `code_bg` inside the turn's surface, with
  a header row (`src/utils.rs … rust · ⏎ full file · y copy`).
- **User vs agent:** Mocha: page `crust`, agent turn `base`, user turn a peach
  tint, code `mantle`. terminal-dark: agent turns on the default background,
  user turns ANSI 0 (the only band a dark palette keeps readable); the turn
  headers carry the separation where the band vanishes. Not offered on
  terminal-light (reverse-video turns would be too heavy).
- **Versus the natives:** closest to the WebUI and the most "designed" on RGB
  themes; on ANSI themes it degrades to A with turn headers. Costs one row per
  turn for the header.

## 5. Direction C — Slabs

- **Principle:** bolder, closer to dashboards (lazygit, k9s): a time column,
  a name column (`You`, `Claude` where a turn starts, `●` for the agent's
  later messages, or the tool's verb as a coloured pill), then the text at
  column 17.
- **Anatomy:** pills are fixed-width reverse-video labels in the kind's
  colour (Read teal, Write/Edit green, Run blue, Agent yellow, a failed call
  red); the title bar carries an event strip (one coloured cell per event,
  the selected one highlighted) and a `✓ Done` pill; the status row is
  segmented. Open: a full-width code panel from column 17.
- **User vs agent:** the user's turn is a raised slab (`surface0` / ANSI 0)
  with a `You` pill; everything else is on the page background.
- **Colour roles:** pills are reverse video, so their contrast is the
  accent against the background (≥ 4.7:1 on every dark palette for teal,
  green, yellow; the failed pill is reverse default). Pills never sit on a
  band in ANSI themes.
- **Versus the natives:** the fanciest and most scannable by kind; the
  busiest, and it spends 17 columns on the name and time columns.

## 6. Readability check

The contrast test reads every mockup's SGR colours and checks each non-space
cell's foreground against its background (WCAG 2), RGB mockups as authored,
terminal-dark mockups under every dark palette of `terminal-palettes.ts`
(Catppuccin Mocha, Solarized dark, xterm), terminal-light ones under every
light palette (Catppuccin Latte, Solarized light):

- a letter or digit needs 4.5:1, or the palette's own default
  foreground-on-background contrast when that is lower (Solarized dark 4.75,
  Solarized light 4.13);
- a cell with the faint attribute (secondary text) needs 3:1, measured as
  xterm.js draws it (the foreground at half opacity);
- any other glyph (a mark) needs 3:1 (WCAG 1.4.11);
- no cell is a box-drawing character.

All 21 mockups pass.

## 7. Recommendation

Adopt **A (Gutter)** as the default card style, replacing `bands`: it is the
only direction that stays equally good on RGB themes, dark and light terminal
palettes, and it keeps the operator's requirement (user and agent separated
by background, no borders) where palettes allow it. Keep B's turn surfaces as
the RGB-theme variant of the `bands` style if the WebUI likeness matters more
than density; take C's event strip for the title bar in either.
