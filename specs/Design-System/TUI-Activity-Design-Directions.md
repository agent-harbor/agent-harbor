<!-- cspell:words AREQ Codex catppuccin ratatui xterm asciicast asciicasts lazygit opencode grok minimax truecolor braille DECSTBM castkit wordmark Menlo Cascadia Iosevka Noto -->

# Agent Activity TUI — design directions

Status: proposal, round 3 (2026-12-08). Nothing here is implemented; the
mockups are hand-authored, not captures. Round 1 (§1–§7, 2026-12-07) proposed
Gutter, Feed and Slabs; round 2 (§8–§14) proposes Tide, Ribbon and Dock as
animated casts after a study of twelve agents' own TUIs
([TUI-Native-Agent-Study.md](TUI-Native-Agent-Study.md)), and its
recommendation (§14) replaces §7. Round 3 (§16–§22) builds on round 2 with
Agent Harbor's own indicator vocabulary, the GUI themes in true colour, and
two versions of the TUI (nested, and the native multiplexer that replicates
the WebUI's task details page); its recommendation (§22) replaces §14. Round 1
answered the operator's review of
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

## 7. Recommendation (round 1, superseded by §14)

Adopt **A (Gutter)** as the default card style, replacing `bands`: it is the
only direction that stays equally good on RGB themes, dark and light terminal
palettes, and it keeps the operator's requirement (user and agent separated
by background, no borders) where palettes allow it. Keep B's turn surfaces as
the RGB-theme variant of the `bands` style if the WebUI likeness matters more
than density; take C's event strip for the title bar in either.

## 8. Round 2: why, and what changed

The operator on round 1: "I think you need to look at more designs. First
render all agents, get to understand their animations, etc, and then propose a
design that's more original. I personally think grok and opencode have more
attractive designs than Claude Code. Crush is an agent that is aiming to have
a particularly fancy UI". Earlier requests stand: fewer borders; user and
agent separated by background; collapsed, expandable details; readable under
every theme and palette; the session's motion and evolution matter, not only
static screens.

The study ([TUI-Native-Agent-Study.md](TUI-Native-Agent-Study.md)) recorded
twelve agents and measured their colour techniques and motion. What round 2
takes from it: depth from two or three surfaces instead of lines (opencode,
grok); prose without marks and one quiet row per tool; one small moving thing
per region at 12–60 fps (spinner, scanner, shimmer, scramble, pulse); a
gradient as identity, used sparingly (crush); and something none of them has:
the turn as a whole over time, and a separation of what runs now from what
already happened.

**Mockups:** Storybook `TUI/Design Directions 2` (stories `Tide`, `Ribbon`,
`Dock`), each a cast of the `claude_code_all_events` session at 120x40 playing
beside the native agent it draws from; every native recording plays under
`TUI/Native Agents`. The casts are written by
`webui/app/src/stories/tui/design/generate.py` (`castkit.py` the screen model,
diff writer and colour roles; `session.py` the shared timeline; `tide.py`,
`ribbon.py`, `dock.py` the directions) into
`design/<direction>/<variant>[-reduced].cast.gz`. **Check:**
`webui/app/src/stories/tui/__tests__/design-directions-2.test.ts`.

Each cast plays the same 42 s: the composer idles, the prompt is typed and
sent, the agent thinks, writes and runs 11 tools (two fail), dispatches a
sub-agent that works in the background while the reply streams, the turn
ends; then the operator moves the selection up to the Update card, opens it,
closes it and types `/exit`. The scrubber carries marks for each step.

## 9. Ground shared by D, E and F

**Colours are derived from the terminal, then solved for contrast.** A TUI
that gets answers to OSC 10/11/4 (opencode, codex, cursor, minimax and Amp
ask) and has truecolor builds its roles from the terminal's own colours:

- surfaces are mixes of its background and foreground (a raised sheet 7.5 %
  toward the foreground, 10.5 % on light palettes; a sunken well 32 % toward
  black on dark palettes, 5 % toward the foreground on light ones and on a
  pure black background); the selection is 20 % (14 %) of its blue; the user's
  tint 13 % (10 %) of one accent; diff rows 17 % of green or red (14 % and
  12 % on light palettes);
- marks are its own ANSI accents (1–6), each moved toward white (dark) or
  black (light) just far enough to reach 3:1 on every surface it can sit on;
  inks (accent-coloured text) the same to 4.5:1, or the palette's own
  foreground contrast where that is lower;
- secondary text is the foreground moved toward the background as far as
  4.5:1 on every surface allows; on a surface it may need the solved ink.

So the same rules produce a light design on a light terminal and keep
Solarized's low-contrast foreground readable on its bands. The casts show it
for all five palettes of `terminal-palettes.ts`.

**Without answers or truecolor**, roles come from the 16 ANSI colours: on
dark palettes a band is ANSI 0 with ANSI 7 text, secondary text is ANSI 7 +
faint on the page only, marks are 1/2/3/5/6 (blue fails on xterm); on light
palettes no band carries text, so there are none, secondary text is the
default foreground and marks are 0/1/4/8. Reverse-video chips are drawn over
the default background (`49`) even on a band. Structure is carried by glyphs,
indentation and blank rows, so it survives a band that vanishes (xterm's
ANSI 0 is its background).

**Motion** follows `ui.motion` and `ui.motionSpeed` (TUI-Color-Theme.md →
Spinners): every effect's interval is scaled ×1.5 / ×1 / ×0.6 and snapped to
a 20 ms grid; `reduced` keeps data arriving (streaming text, ticking clocks,
counters) and drops decoration (spinners become their static mark, no
sweeps, glints, fades or unrolling); `off` also stops the cursor blinking.
Each frame is one synchronized update (`?2026`); a moving transcript is
scrolled with a scroll region (DECSTBM + SU/SD) instead of redrawn. Text
streams in 3-character tokens; tool rows enter with their state (running,
then done or failed); opening a card moves nothing above it.

**Kept from §2:** text in the default colours with colour on marks (rules 1,
2), headers as sentences with the hidden amount (4), selection as a surface
plus a `›` pointer (5), one composer and one status row (7). Changed: bands
follow the derived surfaces above rather than ANSI-only rules (3); motion is
per direction (6).

## 10. Direction D — Tide (from opencode)

- **Principle:** surfaces, not lines. Three depths and nothing else: the page
  (the agent's work), raised sheets with half-row soft edges (`▄` above and
  `▀` below, drawn in the sheet's colour, as opencode does) for the user's
  turns and the composer, and a sunken well with the same edges for an opened
  card. What you type becomes a user sheet.
- **Anatomy:** prose has no mark at all; a tool is one row `→ Read
project.toml … 8 lines ▸` with a kind glyph (`→` read, `✱` search, `+`
  write, `±` update, `$` run, `◇` agent), the verb in secondary text, the
  subject in body text; a failure is a red `✗` and its reason in italics on
  the next row; a running command shows its output live and collapses to
  `2 lines ▸` when done; a running sub-agent shows its last three events, then
  one summary row.
- **Motion:** running tool: braille spinner, 80 ms (12.5 fps); thinking: the
  `card_running` star spinner, 120 ms, with the thought streaming as a
  one-row ticker; status row: an 8-cell comet scanner (head + 4-cell fading
  tail, bouncing), 60 ms a step (16.7 fps); a new tool row rises from the
  background in 3 steps over 120 ms; a card unrolls in its well over 160 ms
  and rolls up over 120 ms; the composer's sheet fades out over 160 ms when
  the transcript takes focus; cursor blink 530 ms.
- **Degrades:** ansi-dark keeps the sheets (ANSI 0); ansi-light has none, and
  the user's turn gets a `❯` in blue; the scanner becomes a static track.
- **Versus opencode:** its depth and calm without its fixed near-black or the
  blue left bar; denser (one row per tool), and every card opens in place.

## 11. Direction E — Ribbon (from crush)

- **Principle:** identity through gradient, tools as chips. Each turn opens
  with a ribbon: the author's chip (`◆ Claude`, `You`) and a trail of
  background fading from the agent's gradient (its magenta → blue → cyan
  marks) into the page; while the turn is live a glint runs along it. Before
  the first prompt the transcript shows the wordmark in half blocks with the
  gradient across it.
- **Anatomy:** a tool is a soft chip (the kind's colour mixed 30 % into the
  background, its ink on top, 9 columns wide, so chips stack into a table),
  the subject in body text, the meta right-aligned; a failure is a red chip,
  `✗ failed`, and `↳ reason`; a sub-agent shows its members as `Read ✓ Write
+31 ✓ …`; inline code in prose (`src/utils.rs`, `format_greeting()`) gets a
  chip; the user's turns and the composer share a tinted band; selecting a
  card makes its chip solid; an opened card sits in a well with a header row
  (`src/utils.rs rust · +7 −0 … ⏎ full file y copy diff`).
- **Motion:** ribbon glint: a 6-cell highlight, one cell per 40 ms, every
  2.4 s, live turns only; running chip: the label decodes from scrambled
  glyphs over 8 frames of 40 ms (25 fps), then breathes (tint 30 % ↔ 44 %)
  every 400 ms; status: crush's scramble, 12 glyphs under a moving gradient,
  50 ms (20 fps); welcome: the wordmark fades out over 240 ms when the prompt
  is sent; cards unroll over 160 ms.
- **Degrades:** chips become reverse video (cyan, green, yellow on dark;
  black, red on light), the trail and glint disappear, the wordmark keeps
  one colour.
- **Versus crush:** its confidence and chips without the sidebar (no width
  lost), the hatching or the section rules; the gradient is a thin accent,
  not a banner, once the session runs. The fanciest of the three, and the
  most colour per screen.

## 12. Direction F — Dock (from grok and codex)

- **Principle:** now and then. What runs now lives in a raised dock above the
  composer: the running call with a shimmering label, its clock in tenths,
  a token counter and the tail of its output; the streaming thought; a
  sub-agent's progress (and a line for it while it runs in the background).
  When something finishes it lands in the transcript with a brief flash, so
  the session visibly moves from the dock into history. Under the title a
  **score strip** draws the whole turn over time, one cell per ~0.7 s,
  coloured by what the agent was doing (thinking, prose, each kind of tool, a
  failure in red); its head pulses while the turn runs and the selected
  card's span is raised on it.
- **Anatomy:** the transcript is a calm log in grok's manner: prose with its
  time right-aligned, calls as `◆ Verb subject … meta ▸` (the diamond in the
  kind's colour, red when it failed, the verb bold, the subject secondary),
  the user's turns on a tinted band; when the turn ends the dock shows
  `✓ Turn complete 1m 07s · 11 tools · +51 · ↓ 223 tokens` and the files
  changed.
- **Motion:** dock spinner: braille, 80 ms; label shimmer (codex): a 4-cell
  highlight sweeping the label, 60 ms per cell (16.7 fps); clock 100 ms;
  score head pulse `▃ ↔ ▅` every 200 ms; landing flash: the new row's
  background fades out of the selection tint over 400 ms in 40 ms steps;
  cards unroll over 160 ms.
- **Degrades:** on ansi-dark the dock is an ANSI 0 band; on ansi-light the
  dock and bands vanish, the dock's rows stay in place under a blank row, the
  user's turn gets a `❯`; the score strip keeps its colours (marks are 3:1).
- **Versus grok:** its calm transcript, timestamps and running pulse, without
  painting over the terminal's background; plus what no native has: the turn
  over time at a glance, and now kept apart from then.

## 13. Readability check (round 2)

`design-directions-2.test.ts` replays every cast through a small terminal
model (the writer emits only CUP, SGR, DECSTBM, SU, SD and ED) and checks the
settled frames (marks `welcome`, `rest`, `open`, `end`) with the rules of §6:
4.5:1 for letters and digits (or the palette's own baseline), 3:1 for faint
text (as xterm.js draws it) and for marks, no box-drawing cell. A block
element counts as a mark unless it is a surface's soft edge (its colour is
the background of the cell above or below). A cast named after a palette is
checked under that palette; `ansi-dark` / `ansi-light` under every dark /
light palette. Transient frames (fades, glints, a scanner mid-sweep) are not
checked. All 27 casts (3 directions × 7 variants, plus reduced motion for
Catppuccin Mocha and ansi-dark) pass. Gzipped, each is 10–46 KB; the 24
native casts are 0.3 MB (5 MB as text, one over the repository's 1 MB file
limit), so both are stored as `.cast.gz` and fetched by URL.

## 14. Recommendation

Adopt **F (Dock)** as the structure of the Activity view, with two pieces of
the others:

- **Why F:** it is the most original of the six (no native separates now
  from then or draws the turn over time), it answers "the session's
  evolution matters" directly, its transcript is the calm grok-like log the
  operator preferred, and it degrades cleanly: on a 16-colour light palette
  it is still a readable log with a live area. Its moving parts are small and
  in one place (the dock and the score head), so the transcript is quiet
  enough to read while the agent works.
- **From D (Tide):** the soft half-block edges for the dock, the user's
  bands and the opened card's well, and its derived-surface depths.
- **From E (Ribbon):** the welcome wordmark and the gradient as the TUI's
  identity (title row and score strip colours), kept out of the transcript.

Keep E as an "expressive" alternative if the TUI themes grow a per-theme
personality; its chips are the strongest kind cue of the three but cost the
most colour per screen. D alone is the safest, closest to opencode.

## 15. Colour: the account's theme in true colour

Operator, 2026-12-08: the TUI should take over the terminal's colours with
true-colour themes, by default the GUI's theme, with a TUI-only override
([TUI-Color-Theme.md TCT-AREQ3](../TUI-Color-Theme.md#tct-areq3-the-tui-follows-the-accounts-theme-in-true-colour-by-default)).
The chosen direction is therefore designed first in the GUI themes' colours,
with the page background painted on every cell. Deriving the colours from the
terminal's own palette (§13) applies only when `[tui]` `theme = "terminal"`
is chosen.

## 16. Round 3: why, and what changed

The operator on round 2: they liked it, and asked for more originality judged
by a designer's own sense, not by likeness to the natives: "steal their
principles without blatantly copying their indicators", "you can do better
than them", and, on indicators: "We should have indicators. I just meant that
you can invent them on your own". Nothing purely decorative: every element
carries information (activity, state, kind, progress, time, selection,
attention). And: align what is on screen with the WebUI's task details page
([WebUI-Task-Details-Page.md](../WebUI-Task-Details-Page.md),
[task-details.md](WebUI/task-details.md)), in two versions.

What changed from round 2:

- **Indicators are ours** (§17): none of braille spinners, `◆ ● ✻ ✦ •`
  marks, comet scanners, `⎿ └` hanging glyphs, gradient scrambles or label
  shimmers. Kept from the natives are principles only: surfaces over lines,
  one moving thing per region, a live area apart from history, the turn's
  shape over time, calm prose, quiet chrome.
- **Colour is the account's GUI theme in true colour** painting every cell
  ([TCT-AREQ3](../TUI-Color-Theme.md)); the roles are the theme's tokens
  (`base` ← `--surface-page`, …), with inks solved to the floors on every
  surface they sit on. The terminal palette is the fallback (`ansi-dark`,
  `ansi-light`).
- **The session is webui_feed_coverage**, the turn the WebUI's
  `Pages/TaskDetails` "Recorded feed coverage" stories show, so the two can be
  compared side by side.
- **The composer wraps and grows upwards** with its bottom edge fixed
  ([Design-System.md](Design-System.md#ds-composer-grow)); the casts type a
  long prompt.
- **Two versions** (§18, §19): (a) nested in another multiplexer, the session
  alone, clickable paths opening in the Context Sidebar; (b) the native
  multiplexer (`ah-mux-ah`) replicating the task details page, at 160x48 and
  120x40.

**Casts:** Storybook `TUI/Design Directions 3` (stories `Nested`,
`Multiplexer`, `Multiplexer120`, `GlyphTable`; a version, theme, motion and
"compare with" picker: the WebUI story of the same session, or grok, opencode
or crush). Written by `webui/app/src/stories/tui/design/generate3.py`
(`harbor.py` the vocabulary, roles and indicators; `gui_themes.py` the theme
tokens read from `webui/app/src/app.css`; `session3.py` the timeline;
`feed3.py` the shared feed, live area, tide strip, composer and diff;
`nested.py`, `mux.py` the versions). **Check:**
`webui/app/src/stories/tui/__tests__/design-directions-3.test.ts`.

The cast's 48 s: the composer idles; a long prompt is typed (the composer
grows to three lines, its bottom edge still); it is sent; the agent thinks,
reads, searches, writes, edits, runs a pipeline, fails a check (`exit 1`),
deletes a file and asks where the changelog entry goes, so the session waits
for the user; the operator selects the pipeline's card, opens and closes it,
points at `src/lib.rs` and clicks it, and its diff opens in the sidebar; the
operator answers, the agent writes `CHANGELOG.md` and the turn ends.

## 17. The vocabulary

Every glyph is East-Asian-width Neutral, never Ambiguous (an ambiguous glyph
such as `·`, `…`, `●`, `■`, `▀`, `─` or `→` is two cells wide in CJK locales
and breaks the grid), and is in JetBrains Mono, DejaVu Sans Mono (Menlo
derives from it), Cascadia Mono and Iosevka unless the table says otherwise
(checked against the font files; SF Mono could not be checked here, and most
terminals draw the block elements themselves). The table is also the
`GlyphTable` story, from `design/vocabulary.json`.

| Glyph   | Name           | Meaning                                                       | ASCII fallback  | Missing from               |
| :------ | :------------- | :------------------------------------------------------------ | :-------------- | :------------------------- |
| `◉`     | lamp, lit      | a session or turn is live; flashes its state's characteristic | `@`             | Liberation Mono            |
| `◦`     | lamp, eclipsed | the dark phase of a characteristic; at rest: idle             | `o`             |                            |
| `▘▝▗▖`  | the knot       | a call is running (see below)                                 | `- \ / -` turns | Liberation Mono            |
| `◂`     | read           | data flows in: a file read                                    | `<`             | Liberation Mono            |
| `▸`     | write          | data flows out: a file written                                | `>`             | Liberation Mono            |
| `▹`     | edit           | changes flow out (outline: partial)                           | `>`             | Liberation Mono            |
| `◃`     | delete         | a file removed (outline, inward)                              | `<`             | Liberation Mono            |
| `▿`     | search         | sounding: grep, find, a search                                | `v`             | Liberation Mono            |
| `▴`     | run            | a command launched                                            | `^`             | Liberation Mono            |
| `▻`     | sub-agent      | a sub-agent (a pilot boat) dispatched                         | `>>`            | Liberation Mono            |
| `◌`     | thought        | thinking (fog: not yet words)                                 | `~`             |                            |
| `✓`     | done           | a turn or step finished                                       | `v`             | Liberation, Noto Sans Mono |
| `✕`     | failed         | a call failed (non-zero exit, error)                          | `x`             | Cascadia, Liberation, Noto |
| `›`     | prompt, closed | the composer's prompt; a closed card; a crumb                 | `>`             |                            |
| `⌄`     | open           | an open card                                                  | `v`             | Cascadia, Liberation, Noto |
| `∙`     | separator      | between items of one line                                     | `.`             |                            |
| `▪ ▫` | priority pips  | priority as lit pips of three                                 | `* .`           |                            |
| `▐`     | waterline step | half a cell of a progress bar; a hull's side                  | `[##..]` bar    |                            |
| `▗▖▝▘`  | hull corners   | half-cell rounded corners of a surface                        | square corners  | Liberation Mono            |
| `−`     | minus          | lines removed                                                 | `-`             |                            |
| `⏎`     | enter          | the Enter key in hints                                        | `Enter`         | Liberation, Noto Sans Mono |

**The indicators** (base intervals; `ui.motionSpeed` scales them ×1.5 /
×1 / ×0.6 on a 20 ms grid; `ui.motion = reduced` keeps data and clocks and
drops the movement):

| Indicator      | What it tells                                   | How it is drawn                                                                                                                                                                                                           | Motion                                                                        | Reduced               |
| :------------- | :---------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------------------- | :-------------------- |
| **Lamp**       | a session's or turn's state                     | `◉` lit / `◦` eclipsed in the state's colour, flashing a lighthouse **light characteristic**: Fl(2) working, Q waiting for you, F (fixed) done, Oc failed. Shape alone (lit, eclipsed, rhythm) carries it without colour. | Fl(2): 0.2 s on, 0.2 off, 0.2 on, 1.8 off; Q: 0.5 / 0.5; Oc: 2.4 on / 0.6 off | steady `◉` (idle `◦`) |
| **Knot**       | a call is running now                           | one quadrant pixel tracing a figure-eight over two cells (`▖▘▝▗▝▘▗▖` positions)                                                                                                                                           | 8 frames × 90 ms                                                              | `▚` (both diagonals)  |
| **Kind marks** | what a call does                                | triangles pointing the way the data goes (in, out, down, up); outlines for partial or inward                                                                                                                              | none                                                                          | same                  |
| **Waterline**  | bounded progress: context used, deliverables    | a bar of background cells with a half-cell step (`▐` in the track's colour over the fill)                                                                                                                                 | grows with the value                                                          | same                  |
| **Tide strip** | the session over time                           | one row: each event's mark at its time on a track; the part that happened is lighter water; the head is the lamp; the selected card's event is inverted                                                                   | the head flashes Fl(2)                                                        | steady head           |
| **Live area**  | what runs now, and for how long                 | a raised hull above the composer: the knot, the call, its clock in tenths, the tail of its output; when nothing runs, the session's state (Ready, Writing with tokens, Waiting for you, Turn complete)                    | clock 100 ms                                                                  | clock only            |
| **Attention**  | the session waits for you                       | the live area turns the waiting tint with a Q lamp; the status bar's lamp flashes Q with the count                                                                                                                        | Q                                                                             | steady                |
| **Hulls**      | grouping (a bubble, a work strip, the composer) | surfaces with half-cell rounded corners (`▗ ▖ ▝ ▘` and `▐` sides), no lines                                                                                                                                               | none                                                                          | same                  |
| **Links**      | a path can be opened                            | underlined; pointed at, the link colour and a status-bar hint (Enter opens it in the sidebar)                                                                                                                             | none                                                                          | same                  |

Why a harbour's lights: a lighthouse identifies itself by its characteristic,
not its colour, so a sailor can read it at night; the TUI's states read the
same way in a monochrome terminal, and a sidebar of sessions flashing their
own characteristics is a fleet's states at a glance.

## 18. Version (a): Nested

Agent Harbor runs inside tmux, zellij or a terminal split, so the screen is
the session ([Agent-Activity-TUI-PRD.md](../Agent-Activity-TUI-PRD.md)),
120x40 in the casts:

- **Title bar** (the chrome surface): the session's lamp, its title, the
  workspace and agent; right: the working clock, tools run, files changed.
- **Tide strip** (row 2): the session over time.
- **Feed:** the user's messages as bubbles (hulls in the user's tint, time and
  author right), agent prose without marks (time and model on the first of a
  run), tool work between messages as a work strip (one hull of the card
  surface, one row per call: kind mark, verb, the subject with its path
  underlined or the command's name in its exit colour, the size or `+A −D`,
  `›`/`⌄`), a failure with `exit 1` and its stderr line after `!`, a thought
  as one muted line. Calls run in the live area and land in the strip when
  done; a card opens one level in place.
- **Live area** and **Instructions Card** (the composer, which grows upwards,
  and its bottom row: the view switch Activity / Native / LLM and Go or
  Pause Stop).
- **Status bar** ([Session-Viewer-Status-Bar.md](../Session-Viewer-Status-Bar.md)):
  the waiting lamp and count, Alt+] next, n new, ? keys, F2 context, F4 the
  agent's own TUI; right: model, cost, rate.
- **Context Sidebar** (F2): a clicked or Entered path opens in a side split
  (CLK-AREQ8): the session keeps the left part, the opened view (tabs:
  Context, then each opened file) takes 46 % on the right, the diff of the
  file this session changed at the line, with old and new gutters; Esc
  closes it.

## 19. Version (b): Native multiplexer

Agent Harbor owns the screen (`ah-mux-ah`,
[TUI-Multiplexers-Overview.md](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md))
and draws the task details page; 160x48, and 120x40 where the sessions
sidebar folds to a rail of lamps and the card drops its chips in the
WebUI's order:

- **Top bar:** `agent harbor › workspace › title`, the state lamp with the
  deliverables as a waterline and `N of M`, priority pips, the agent, and
  Ctrl+K search.
- **Activity strip** under it: the tide strip, the whole width.
- **Left sidebar:** fleet tiles (sessions, tok/s) and `+ New`; the filter;
  Conversations and Active branches, each row with its own lamp flashing its
  state, the selected one on a hull; History with its count.
- **Centre:** the feed, the live area and the Instructions Card as in §18,
  with the card's indicator chips (model, cost, rate, context as a
  waterline, halts prevented, changes recorded).
- **Right sidebar (Changes):** tabs Reqs, Specs, Impl, Tests, Code with count
  pills; the filter; the task's state lamp; `N files changed +A −D`; each
  file `A`/`M`/`D` with its counts; the context files; a clicked path opens
  its diff below, its file row selected.
- **Status bar:** the attention lamp (`1 waits for you`), Alt+] next in
  inbox, Ctrl+N new conversation, ? all shortcuts; right: hints for the
  focus (Enter send, Shift+Enter newline; Enter open, Esc back; the link's
  hint).

## 20. The WebUI's task details page, element by element

| WebUI element                                            | (a) Nested                                        | (b) Native multiplexer                                   |
| :------------------------------------------------------- | :------------------------------------------------ | :------------------------------------------------------- |
| Top bar: crumbs, title                                   | title bar: title, workspace, agent                | top bar: `agent harbor › workspace › title`              |
| Top bar: pie (state + progress)                          | title bar lamp                                    | lamp + deliverables waterline `N of M`                   |
| Top bar: priority chevrons                               | (not shown)                                       | `▪▪▫` pips                                            |
| Top bar: active agents                                   | title bar: the agent                              | the agent's name                                         |
| Top bar: search (⌘K)                                     | (the outer multiplexer's)                         | `Ctrl+K search`                                          |
| Activity strip (top edge, now marker)                    | tide strip, row 2                                 | tide strip, row 2, whole width                           |
| Left sidebar: tiles, + New, filter                       | (the outer multiplexer's)                         | tiles, `+ New`, filter                                   |
| Left sidebar: rows with pie rings                        | (none)                                            | rows with lamps flashing each state; rail at 120 columns |
| Question strip                                           | the live area's waiting state                     | the same                                                 |
| Feed: human bubble                                       | hull in the user's tint                           | the same                                                 |
| Feed: agent prose, model mark and time                   | prose without marks; time and model right         | the same                                                 |
| Feed: work strip with guide                              | a hull of the card surface                        | the same                                                 |
| Feed: tool row, state bullet                             | kind mark, verb, subject, size, `›`               | the same                                                 |
| Feed: command coloured by exit status, `exit 1`, `!`     | the name in the exit colour; `exit 1`; `!` stderr | the same                                                 |
| Feed: edit with clickable path and `+A −D`               | underlined path; `+A −D`                          | the same                                                 |
| Feed: thought stub                                       | `◌ Thought 2s …  +4 lines ›`                      | the same                                                 |
| Feed: running row with elapsed and Stop                  | the live area: knot, clock, Pause stop            | the same                                                 |
| Feed: expand one level in place                          | Enter opens, Esc closes; nothing above moves      | the same                                                 |
| Feed: task completed                                     | `✓ Done ∙ 1m 12s ∙ …`                             | the same                                                 |
| Instructions Card: composer (grows upwards)              | hull, grows upwards, bottom edge fixed            | the same                                                 |
| Card: view switch GUI / TUI / LLM                        | Activity / Native / LLM                           | the same                                                 |
| Card: chips (model, cost, rate, context, halts, changes) | in the status bar (SVSB)                          | on the card's bottom row, dropped in order as it narrows |
| Card: Go / Stop                                          | `⏎ Go` / `Pause Stop`                             | the same                                                 |
| Right sidebar: tabs with count pills                     | (Changes pane, F9; not in the cast)               | Reqs Specs Impl Tests Code, count pills                  |
| Right sidebar: changed files, `A`/`M`/`D`, `+A −D`       | (F9)                                              | the same, under the task's state lamp                    |
| Right sidebar: sticky file header and unified diff       | Context Sidebar view of the clicked file          | below the file list                                      |
| Right sidebar: context files                             | Context Sidebar's Context tab (F2)                | under the files                                          |
| Clickable identifiers (TLINK, CLK)                       | underlined; Enter or a click opens in the sidebar | the same, in the right sidebar                           |
| Status bar: bell, next in inbox, new, shortcuts          | lamp + count, Alt+], n, ?                         | lamp + count, Alt+], Ctrl+N, ?                           |
| Status bar: contextual hints                             | the link's hint                                   | send / newline, open / back, the link's hint             |

## 21. Readability check (round 3)

`design-directions-3.test.ts` replays every round-3 cast (GUI themes
Graphite, Nocturne, Solar Light and Figma Clean, and the `ansi-dark` /
`ansi-light` fallback, for both versions; reduced motion for Graphite; the
120x40 multiplexer in Graphite and Solar Light) and checks the settled frames
(`start`, `composer grown`, `rest`, `open`, `sidebar`, `end`) with the rules
of §13, where a block element counts as a shape when its foreground and
background are both surfaces of the frame (hull corners, waterline steps).
It also checks that a GUI-theme cast leaves no cell on the terminal's
default background, that no glyph is East-Asian-ambiguous, that every
non-ASCII glyph is in the vocabulary, and that the composer grows with its
bottom row fixed. The round-2 test shares the replay
(`webui/app/src/stories/tui/cast-contrast.ts`).

## 22. Recommendation (round 3; replaces §14)

Build both versions on round 3's vocabulary; they are one design at two
sizes, the nested one being the native multiplexer's centre column with the
title and status bars of a session viewer.

- **Why it is better than grok, opencode and crush** (compared side by side
  in the story): it keeps their calm (prose without marks, one quiet row per
  call, surfaces instead of lines, one moving thing per region) but carries
  more information in the same space: the turn over time (the tide strip),
  what runs now apart from history (the live area), the state of every
  session at a glance (the lamps' light characteristics, readable without
  colour), bounded progress (the waterline), and what changed (the Changes
  sidebar, clickable paths that open the diff). Grok and opencode paint a
  fixed near-black page and break on light terminals; crush spends a quarter
  of the width on a sidebar of mostly static facts. Ours paints the
  account's own theme on every cell and is checked readable in Graphite,
  Nocturne, Solar Light and Figma Clean and under every terminal palette.
- **Why it matches the WebUI:** every element of the task details page has a
  counterpart (§20), so a user moving between the browser and the terminal
  finds the same things in the same places.
- **Originality:** none of the indicators is a native's: the lamp's light
  characteristics, the knot, direction-of-data kind marks, the waterline,
  the tide strip and the hulls with half-cell corners are ours, built only
  from Neutral-width glyphs that the common fonts carry.

Round 2's Dock (§12) is the ancestor of the live area and the tide strip;
Tide's (§10) soft surfaces became the hulls.
