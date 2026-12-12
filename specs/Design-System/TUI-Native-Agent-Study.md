<!-- cspell:words opencode Codex catppuccin crush Charm minimax Mcode qwen asciicast asciicasts castframes xterm DECRQM DECSTBM truecolor gradiented braille knight's Tokyo whimsical dither dithered goose's grok's codex's crush's opencode's amp's minimax's qwen's gemini's wordmark screenshotting COLORTERM XTVERSION -->

# Native agent TUIs — a study

Status: research (2026-12-08), input to
[TUI-Activity-Design-Directions.md](TUI-Activity-Design-Directions.md) §8–§12.
The operator asked for more designs after looking at the first round:
"First render all agents, get to understand their animations, etc, and then
propose a design that's more original. I personally think grok and opencode
have more attractive designs than Claude Code. Crush is an agent that is
aiming to have a particularly fancy UI".

**Sources.** Real-time asciicast v2 recordings (120x40) of twelve agents'
own TUIs, driven through the scenario proxy: a full scenario session and an
idle cast (welcome screen, a prompt typed slowly, the first reply streaming).
They play in Storybook under `TUI/Native Agents` (one story per cast) from
`webui/app/src/stories/tui/native-casts/<agent>[-idle].cast.gz`.

**Method.**

- Frames rendered with xterm.js at chosen times (`castframes`, a playwright
  page writing the cast into a terminal and screenshotting it). Paths below
  are `frames/<agent>[-idle]-<seconds>.png` in the study's cache directory;
  any of them can be reproduced by scrubbing the story to that time.
- Raw SGR decoded from the cast JSON: which colour forms each agent writes
  (truecolor `38;2`/`48;2`, 256-colour `38;5`, the 16 ANSI colours), which
  attributes, which DEC modes and OSC sequences, which non-ASCII glyphs.
- Motion measured by replaying each cast through a terminal model (pyte) and
  tracing the cells that change: which glyphs cycle, at what interval, which
  colours interpolate. Intervals are medians; the recordings ran under load,
  so single steps jitter by ±30 ms.

**Recording caveats.** The proxy's terminal reported `TERM=xterm-256color`,
set no `COLORTERM` and did not answer colour queries (OSC 10/11/4). Copilot,
Gemini and Qwen therefore drew in monochrome and Claude Code in 256-colour
greys: judge their layout and motion, not their colour. Amp's full cast is
mostly its welcome tour; opencode's stalls after an edit; Qwen's run failed
against the proxy. There is no recording of agy.

## 1. Per agent

### Grok (Grok Build 0.2.82) — `grok`, `grok-idle`

- **Layout.** A top line (branch left, `150 / 200K` context right between
  `│` dividers); the turn's prompt **pinned at the top** as a raised slab with
  its time on the right (`frames/grok-28_7.png`); the transcript; a status row
  (`⠋ Waiting for response… 3.0s` left, `16s ↓150 [stop]` right); a composer;
  a hint row (`Shift+Tab:mode │ Esc:cancel │ Ctrl+x:shortcuts`, bold keys and
  grey labels).
- **Chrome.** The composer is a rounded box (`╭ ╮ ╰ ╯`) with the mode written
  into its bottom border (`grok-build ◆◆ always-approve`). The welcome screen
  is a boxed card with a braille-art logo, changelog and shortcut menu
  (`frames/grok-idle-7_4.png`).
- **Separation.** Background only: the prompt slab is a lighter grey; prose
  and tool rows sit on the page with one blank row between.
- **Colour.** Grok **paints its own background**: every cell carries
  `48;2;20;20;20` (`#141414`), whatever the terminal's palette. Text `#c8c8c8`,
  secondary `#6c6c6c`, bold `#e1e1e1`; syntax in a Tokyo-Night set (`#9ece6a`,
  `#89ddff`, `#bb9af7`, `#9abdf5`); diff rows on full-width `#063806` / `#420e14`.
- **Typography and glyphs.** `◆ Run the full test suite`: a diamond coloured
  by result (green, red), a bold verb, the subject in grey; prose carries a
  right-aligned `4:42 AM`; plans as numbered lists with grey numbers;
  syntax-highlighted diffs with line numbers (`frames/grok-38_2.png`).
- **Animation.** Braille spinner `⠋⠙⠹⠸⠼⠴⠦⠧`, 8 frames, median 137 ms. The
  elapsed time ticks in tenths and a token counter climbs. A running tool's
  `◆` and a `┃` beside it **pulse by truecolor interpolation**
  (`#5f5079` → `#463c59` → … → the background → back) at 14–20 ms per step,
  about 60 fps. Text streams 3–5 characters every ~10 ms (~400 chars/s).
  The welcome logo's braille cells twinkle through grey levels every
  ~120–150 ms. Every frame is wrapped in synchronized output (`?2026`, 1861
  times in the full cast) and the window title carries the spinner (OSC 0).
- **Attractive:** one consistent dark surface; quiet greys; the pinned
  prompt; timestamps; real diffs; the pulse is the smoothest motion of all.
  **Not:** it ignores the terminal palette (a light terminal gets a black
  rectangle); the boxed composer; a `┃` bar as the running cue.

### opencode (1.14.31) — `opencode`, `opencode-idle`

- **Layout.** Start screen: a centred two-tone block logo (`open` grey, `code`
  white) above a prompt panel (`frames/opencode-idle-32_1.png`). Session: the
  user's message in a panel; prose at the text edge with no mark; tools as
  single grey rows (`✱ Glob "src/**/*.rs" in . (4 matches)`,
  `→ Read Cargo.toml`); a written file as a full panel with syntax colours
  (`frames/opencode-204_3.png`); `▣ Build · test-model` closing a turn; the
  composer panel; a status row (`■■■⬝⬝⬝⬝⬝ esc interrupt … 150 (0%)
ctrl+p commands`).
- **Chrome.** No boxes. Panels are background fills whose top and bottom are
  **half-block rows** (`▄` / `▀` in the panel's colour), so they have half a
  row of padding and look soft; a blue `┃` marks the composer and the user's
  message.
- **Separation.** Three greys: page `#0a0a0a`, panels `#141414` and `#1e1e1e`.
- **Colour.** Queries OSC 10/11/4 and probes `?2026`, `?2027`, `?2031`,
  `?1016`, then paints its own page anyway. Text `#eeeeee`, secondary `#808080`,
  accent `#5c9cf5`; code in One-Dark-like colours.
- **Animation.** A **comet scanner** (knight's rider) in the status row: 8
  cells, a `■` head in `#5c9cf5` and a five-step tail (`#61a2e7` `#3f69a3`
  `#2d486e` `#21324b` `#192434`) over a `⬝` track, one step per ~50 ms (16–20
  fps), bouncing; between sweeps the track dims and the scanner rests. A
  braille spinner (`⠋…⠏`, ~135 ms) while loading. The logo is static.
- **Attractive:** depth from three greys; no marks on prose; soft half-block
  edges; the scanner. **Not:** fixed near-black surfaces; the `┃` left bar;
  very sparse (a short session needs a lot of scrolling).

### Crush (0.62.1, Charm) — `crush`, `crush-idle`

- **Layout.** A header with a gradient block-letter wordmark and `╱` hatching
  across the width (`frames/crush-idle-12_6.png`); LSPs / MCPs / Skills
  columns. Once the session runs, a 30-column **sidebar** on the right
  (wordmark, session title, model, cost, Modified Files with `+15`, sections
  titled with trailing `────` rules) (`frames/crush-23_1.png`).
- **Chrome.** `>` prompt with a painted pink cursor (`#ff60ff` background) and a
  green `:::` gutter; key hints joined with `•`.
- **Separation.** Tool output on a raised block (`#2d2c35`); prose on the page.
- **Colour.** Truecolor foregrounds on the terminal's own background (it
  asks OSC 11): text `#dfdbdd` / `#bfbcc8`, secondary `#858392` / `#605f6b`, a brand
  gradient `#6b50ff` → `#ff60ff`, green `#12c78f`, blue `#00a4ff`, lime `#e8fe96`.
  Inline code as **chips** (pink on a dark grey).
- **Typography and glyphs.** `✓ Bash grep -n …` (green check, blue tool name,
  grey arguments); diffs with old/new line numbers and a tinted added row;
  `… (5 lines hidden) [click or space to expand]`; a turn footer
  `◇ Scenario model via Scenario model 9s ───`.
- **Animation.** The **scramble spinner**: 15 cells of random glyphs and dots,
  coloured by the brand gradient, which shifts one cell per frame; ~50 ms
  (20 fps), shown in a waiting tool row and as "thinking"
  (`frames/crush-16_1.png`).
- **Attractive:** a confident identity (gradient, chips, sidebar); clear tool
  rows; diffs. **Not:** hatching and section rules are box drawing; the
  sidebar costs a quarter of the width; the scramble is noisy to read beside.

### Claude Code (2.1.322) — `claude`, `claude-idle`

Recorded in 256-colour greys (231 white, 242 grey, 77 green, 197 pink; a 22
green background on added lines). `●` gutter, `⎿` hanging bodies, the
composer between two `─` hairlines, a `⏵⏵ bypass permissions` status line, a
block mascot. Spinner `✻ ✶ ✽ ✢ · *` at ~120–200 ms with a playful verb
(`Coalescing… (19s · ↓ 223 tokens)`). Calm and fast to scan; the most
conventional of the set (`frames/claude-29_3.png`).

### Codex — `codex`, `codex-idle`

Asks OSC 10/11 and derives a ladder of greys from the answer (`#f2f2f2`
`#e7e7e7` `#cacaca` `#a7a7a7` `#8a8a8a` `#808080`) plus pastel accents (`#9cded3`,
`#f6e2b7`, `#abdfa7`). `•` gutter, `└` bodies, bold past-tense verbs (`Ran`,
`Explored`, `Spawned`), a `─` hairline between turns and
`─ Worked for 1m 18s ───` at the end. The **shimmer**: a highlight sweeps the
`Working` label through those six greys, ~70 ms per step. Tool calls spin a
teal braille glyph (~100 ms). Output arrives line by line (median event gap
5 ms). Legible and quietly animated (`frames/codex-62_4.png`).

### Copilot CLI — `copilot`, `copilot-idle`

Monochrome in this recording. `●` gutter, `│ └` tool bodies with
`└ 16 lines...`, `◉ Thinking (Esc to cancel · 975 B)` whose `◉ ◎` pulses
and byte counter ticks, the composer between two hairlines, an exit summary
beside a block mascot.

### Gemini CLI — `gemini`, `gemini-idle`

Monochrome in this recording. `✦` before prose; a tool call in a rounded box
(`╭ Shell Run the full test suite`); the input between half-block bars (`▀`
above, `▄` below, inverse); a four-column footer (workspace, branch, sandbox,
model). Braille spinner ~85 ms; `⊶ ⊷` toggling every ~285 ms beside
`Thinking... (esc to cancel, 7s)`.

### goose — `goose`, `goose-idle`

ANSI 16 colours and dim only (white, cyan, green, magenta). Tool calls as
`▸ shell` / `command: …`, a JSON "Tool approval request", `◇` prompts, a
`╌╌╌ 0% 150/128k` context bar. Its status line types out whimsical messages
one character per ~80 ms.

### Cursor agent — `cursor`, `cursor-idle`

Asks OSC 11. The input is a band (`#151515`) with a `→` prompt and
`ctrl+c to stop`; prose plain, without marks; a two-cell green braille
"worm" (`⠞⠜⠰⠤⠆⠣⠳⠛`) at ~250 ms beside a bold `Working`; a footer with the
model, files edited, path and branch.

### Qwen Code — `qwen`, `qwen-idle`

Monochrome in this recording; a shadowed block-letter banner and an info
box; `◆` before prose, `x` before failed tools with raw JSON arguments; input
between hairlines; braille spinner 65–105 ms.

### MiniMax Code (0.7.6) — `minimax`, `minimax-idle`

Truecolor: blue `#68c0ff`, teal `#1ccdd2`, text `#adadad`, secondary `#666666`, red
`#ff5e6c`. A blue-gradient block logo, a tips box, the user's prompt on a
raised band (`#262626`) with `›`, `●` prose and `└ • Read (hello.py)` with bold
verbs, `Completed in 5s · ⚡ 1278 tok/s`, a footer of `│`-separated segments
(branch, `Full access` in red, model, context left). Blue braille spinner
~80–110 ms.

### Amp — `amp`, `amp-idle`

The welcome tour is an animated dithered orb of `· : •` in oranges
(256-colour and truecolor `#953508` … `#d39a3f`) with yellow bold titles and
OSC 8 hyperlinks. In the session: the prompt in green italics behind a green
`┃`, a composer box whose border carries labels. Amp probes the most
capabilities: OSC 10/11/12/4, DECRQM for `?2026 ?2027 ?2031 ?1016`,
XTVERSION and kitty text sizing (OSC 66).

## 2. Synthesis

What the attractive ones (grok, opencode, crush; minimax and cursor nearly)
share, and what would make ours distinctive while staying readable on every
palette:

1. **Depth by surfaces, not lines.** Two or three background levels carry the
   structure: a raised surface for the user (prompt, composer), a sunken or
   raised one for code and output, the page for the agent. opencode's
   half-block edges make surfaces look padded and soft. Boxes survive only in
   the weaker designs (Gemini's tool box, Grok's and Amp's composers).
2. **Quiet transcript, loud marks.** Prose carries no mark (opencode, cursor)
   or one quiet mark; a tool is one muted row whose glyph or chip holds the
   kind and status colour (`◆`, `✓`, `→`, `✱`). Bold verbs (codex, grok,
   minimax) are the only emphasis in text.
3. **Ask the terminal, then mix — or fail on light palettes.** Grok and
   opencode paint fixed near-black surfaces; on a light terminal that is a
   black rectangle. Codex, opencode, cursor, minimax and Amp ask for the
   terminal's colours (OSC 10/11/4); codex derives its grey ladder from the
   answer. Our version: derive every surface as a mix of the terminal's own
   background and foreground, take the terminal's own ANSI accents for marks,
   and **solve** each ink toward the foreground until it meets the contrast
   floor on every surface it sits on. With no answer or no truecolor, fall
   back to roles from the 16 ANSI colours that every dark (or every light)
   palette keeps readable. The second-round casts do exactly this for five
   palettes.
4. **One moving thing per region, 12–60 fps, cheap.** A spinner (braille,
   80–140 ms), a scanner (opencode, ~50 ms), a shimmer (codex, ~70 ms), a
   gradient scramble (crush, ~50 ms), a colour pulse (grok, ~60 fps). Each
   touches 1–15 cells per frame; nothing else moves. Elapsed times tick in
   tenths (grok) or seconds; token counters climb. Every frame goes out as
   one synchronized update (`?2026`).
5. **Identity is a gradient, used sparingly.** crush, minimax and opencode
   brand with gradient or two-tone block letters, mostly on the welcome
   screen; crush keeps it on screen in the sidebar. A gradient as a thin
   accent (a ribbon, a wordmark) reads as designed without costing width.
6. **The session's evolution is visible.** Grok pins the running turn's
   prompt; crush's sidebar counts modified files; codex closes a turn with
   "Worked for 1m 18s"; Claude and grok tick time and tokens. None shows the
   turn as a whole over time, and none separates what runs now from what
   already happened: that is room for something original.
7. **Structure must survive monochrome.** Copilot, Gemini and Qwen fell back
   to no colour here and stayed usable because glyphs, indentation and blank
   rows carry the structure. Ours must too (the 16-colour light palettes
   allow no text on any band).

Candidates for ours, used by the directions: derived surfaces with soft
edges (from 1, 3), chips and a gradient ribbon (5), a live dock that
separates now from then, a score strip of the whole turn (6), and the cheap
motion vocabulary of 4, all following `ui.motion` / `ui.motionSpeed`.
