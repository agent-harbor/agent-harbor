# TUI Color Theme Specification

<!-- cspell:words COLORFGBG COLORTERM terminfo -->

This document defines the shared color theme and semantic color mappings used across all Agent Harbor TUI components (Dashboard, Agent Activity, SessionViewer).

## Notation

In design specifications, colors are referenced using the semantic notation **`color:semantic`**.

- **Semantic**: The role or meaning (e.g., Primary, Success, Error).

Example: `color:primary`, `color:success`, `color:error`.

The mapping from Semantic roles to actual colors is defined in the [Color Palette](#color-palette-catppuccin-mocha) section.

## Choosing a Theme

<a id="tct-areq1-themes-are-chosen-by-name-or-by-file"></a>

### TCT-AREQ1: Themes are chosen by name or by file `[status:proposed]`

The `theme` setting of the `[tui]` table names a bundled theme or a TOML file:

```toml
[tui]
theme = "solarized-dark"            # a bundled theme
# theme = "path/to/my-theme.toml"   # or a file: its roles override the default theme's
```

| Name                              | What it is                                                                         |
| :-------------------------------- | :--------------------------------------------------------------------------------- |
| `account`                         | The default: the GUI's theme, in true colour (TCT-AREQ3).                          |
| `catppuccin-mocha`                | The palette [below](#color-palette-catppuccin-mocha).                              |
| `solarized-dark`                  | The WebUI's `solar-dark` theme, from its tokens (the table below), so both match.  |
| `solarized-light`                 | The WebUI's `solar-light` theme, the same way.                                     |
| `high-contrast`                   | The existing high-contrast palette (also `high_contrast = true`).                  |
| `terminal`                        | Every role is one of the terminal's 16 colours or its default colours (TCT-AREQ2). |
| `terminal-dark`, `terminal-light` | `terminal` with its dark or light mapping forced.                                  |

A TOML file's roles override the default theme's, as before. The Solarized
themes map the WebUI tokens of `webui/app/src/app.css` to the roles:
`base` ← `--surface-page`, `surface` ← `--surface-card`, `surface_selected` ←
`--surface-hover`, `surface_raised` ← `--surface-elevated`, `code_bg` ←
`--surface-inset`, `text` ← `--text-primary`, `muted` ← `--text-muted`,
`border` ← `--border-default`, and the status roles from the status tokens
(`primary` and `border_focused` ← `--status-active`, `accent` and `success`
← `--status-success`, `warning` ← `--status-warning`, `error` ←
`--status-error`); a test compares the two so the pair cannot drift. The
roles the WebUI has no token for are mixed from these: `surface_attention`
is `--status-waiting` at 16% over `--surface-card`, the dim roles are their
colour towards `--surface-page`, and the diff and search backgrounds are
their status colour over the page.

- _Observed by:_ a unit test that each bundled name resolves and a file still
  overrides; the Solarized token comparison; the TUI stories' theme picker
  ([WTA-AREQ15](WebUI-Testing-Architecture.md#wta-areq15-the-tuis-own-views-are-captured-into-storybook-from-recorded-sessions-by-key-scripts)).

<a id="tct-areq2-the-terminal-theme-paints-with-the-terminals-own-palette"></a>

### TCT-AREQ2: The terminal theme paints with the terminal's own palette `[status:proposed]`

Operator, 2026-12-05: a theme selector for the terminal palette as well as
our own themes. With `theme = "terminal"` the TUI emits no RGB colour: each
role is an ANSI colour index (0–15), the terminal's default foreground or
background, or the default foreground with the dim attribute, so the
terminal's palette (Solarized, Catppuccin, Dracula…) repaints the whole UI.

| Role                                                      | Dark mapping            | Light mapping           |
| :-------------------------------------------------------- | :---------------------- | :---------------------- |
| `base`                                                    | default background      | default background      |
| `surface`                                                 | 0 (black)               | 7 (white)               |
| `surface_selected`, `surface_raised`, `surface_attention` | 8 (bright black)        | 15 (bright white)       |
| `code_bg`, `output_bg`                                    | default background      | default background      |
| `text`, `terminal:stdout`                                 | default foreground      | default foreground      |
| `muted`                                                   | default foreground, dim | default foreground, dim |
| `dim_text`                                                | default foreground, dim | default foreground      |
| `primary`, `terminal:command`                             | 4 (blue)                | 4 (blue)                |
| `accent`, `success`                                       | 2 (green)               | 2 (green)               |
| `warning`                                                 | 3 (yellow)              | 3 (yellow)              |
| `error`, `terminal:stderr`                                | 1 (red)                 | 1 (red)                 |
| `border`                                                  | default foreground, dim | default foreground, dim |
| `syntax:keyword`                                          | 5 (magenta)             | 5 (magenta)             |
| `syntax:type`                                             | 6 (cyan)                | 6 (cyan)                |

- `terminal` picks the dark or light mapping from the terminal's background:
  the reply to an OSC 11 query when one comes within 100 ms, else
  `COLORFGBG`, else dark. `terminal-dark` and `terminal-light` skip the query.
- Muted text uses the dim attribute rather than colour 8, because several
  palettes (Solarized among them) make colour 8 the background.
  The theme gives the dim roles (`muted`, `dim_text`, `border`,
  `dim_border`) a stand-in colour that the frame's last pass turns into the
  default foreground with the dim attribute, so no view styles them itself.
- On the light mapping the dim attribute is kept for secondary labels and
  chrome only (`muted`, `border`): text the reader reads (`text`,
  `dim_text`) is the default foreground, because dim on a light background
  is too faint (operator review of the TUI stories, 2026-12-05).
- The agent's own terminal, shown in the native view, keeps the agent's
  colours: the theme governs what Agent Harbor paints.
- On a palette whose colour 0 (dark) or 7 (light) equals its background,
  bands fall back to blank rows and `›`, as the no-surface forms of
  AAT-AREQ15 say.
- _Observed by:_ a TestBackend test that no cell of any view carries an RGB
  colour under `terminal`; and the TUI stories, whose terminal palette
  picker repaints the `terminal` captures (WTA-AREQ15).

<a id="tct-areq3-the-tui-follows-the-accounts-theme-in-true-colour-by-default"></a>

### TCT-AREQ3: The TUI follows the account's theme in true colour by default `[status:proposed]`

Operator, 2026-12-08: "I think we should not shy away from taking over the
terminal coloring with true color themes. It should be a configuration option
of course. We support themes in the GUI and by default the product can use the
same true color theme in the TUI as well with a separate configuration flag
that can be used to override just the TUI."

- With no `[tui]` `theme` set (or `theme = "account"`), the TUI paints the
  account's GUI theme ([Themes.md THM-1](Design-System/Themes.md),
  [THM-8](Design-System/Themes.md)) in 24-bit colour: every role of the TUI
  theme is taken from that theme's tokens by the token-to-role mapping of
  TCT-AREQ1, which the Solarized themes already use. Every GUI theme has
  this mapping, and a test compares them, so a new GUI theme cannot ship
  without it.
- The TUI takes over the terminal's colours. Every cell it draws carries the
  theme's background (`--surface-page` for the page), so the screen looks the
  same in any terminal and under any terminal palette. Nothing is left on the
  terminal's default background, and nothing relies on its 16 colours.
- `system` follows the terminal: the OSC 11 reply (or `COLORFGBG`) picks
  the dark or light theme of THM-5, as `prefers-color-scheme` does in the
  browser.
- The value comes from the account the TUI is connected to, read when it
  starts. A failed read falls back to the last value it read (kept in the
  user's state directory), else `system`. The TUI never writes the
  account's value.
- `[tui]` `theme` overrides it for the TUI only (TCT-AREQ1): a named theme,
  a TOML file, or `terminal` for those who want the terminal's own palette
  (TCT-AREQ2).
- A terminal without true colour (no `COLORTERM=truecolor|24bit` and no
  terminfo `Tc`/`RGB`) gets the same theme reduced to the 256-colour cube,
  never the 16 colours. `[tui]` `color_depth = "truecolor" | "256"` forces
  either; TCT-AREQ4 adds the lower rungs (`16`, `none`) and the ASCII glyphs.
- _Observed by:_ a test that each GUI theme resolves to a TUI theme whose
  roles match its tokens; a TestBackend test that under `account` every
  drawn cell has an RGB background; the TUI stories' theme picker, which
  lists every GUI theme.

<a id="tct-areq4-every-indicator-has-a-form-at-each-rung-of-the-fallback-ladder"></a>

### TCT-AREQ4: Every indicator has a form at each rung of the fallback ladder `[status:approved]`

_Approved 2026-12-12 by the operator (relayed by agent-upgrades)._

Operator, 2026-12-08: "your indicator system need to have fallbacks for no
colors, no unicode, etc". The TUI picks a colour depth and a glyph set at
start, each detected and each overridable, and draws every indicator in the
form its rung defines
([Agent-Activity-TUI-PRD.md → AAT-AREQ15](Agent-Activity-TUI-PRD.md#aat-areq15); the
design rationale is
[TUI-Activity-Design-Directions.md §26](Design-System/TUI-Activity-Design-Directions.md#26-the-fallback-ladder)):

| Rung        | Colour                                                         | Glyphs  |
| :---------- | :------------------------------------------------------------- | :------ |
| `truecolor` | the account's theme in 24-bit colour (TCT-AREQ3)               | Unicode |
| `256`       | the same theme reduced to the xterm 256-colour cube            | Unicode |
| `16`        | the terminal's own palette, the `terminal` mapping (TCT-AREQ2) | Unicode |
| `none`      | no colour at all: shape and SGR attributes carry every state   | Unicode |
| `ascii`     | any of the above                                               | ASCII   |

- **Colour depth**, first match wins: `NO_COLOR` set and not empty, or
  `TERM=dumb` → `none`; `[tui]` `color_depth = "truecolor" | "256" | "16" |
"none"`; `COLORTERM=truecolor|24bit` or terminfo `Tc`/`RGB` →
  `truecolor`; terminfo `colors` ≥ 256 → `256`; `colors` ≥ 8 → `16`;
  otherwise `none`. `theme = "terminal"` (TCT-AREQ2) is `16` at any depth.
- **Glyphs**: `[tui]` `glyphs = "auto" | "unicode" | "ascii"`; `auto` is
  `unicode` when the locale's character set (`LC_ALL`, then `LC_CTYPE`, then
  `LANG`) is UTF-8 and `TERM` is not `linux` (the Linux console's fonts lack
  braille), `ascii` otherwise. In `ascii` each glyph is drawn as its ASCII
  form from the vocabulary table
  ([Agent-Activity-TUI-PRD.md → AAT-AREQ13](Agent-Activity-TUI-PRD.md#aat-areq13)), block elements (rounded corners, half
  cells) become full cells (square corners) and nothing non-ASCII is
  written.
- **At `none`** the TUI writes no colour SGR (30–49, 90–107, `38;…`,
  `48;…`): a state is told by the glyph's shape and by bold, reverse video
  and underline, never by colour alone. Reverse video marks what a surface
  marked (the selected item of a menu, the pinned message, the shown view's
  button, a question's label).
- **Motion** composes with every rung: `ui.motion = reduced` draws each
  state's static glyph (AAT-AREQ14).
- _Observed by_ (planned): TestBackend tests that under `color_depth =
"none"` no cell carries a colour and under `glyphs = "ascii"` no cell
  holds a non-ASCII character; the design stories' ladder picker (casts for
  each rung, `design-directions-4.test.ts` checks the bytes).

## Color Palette (Catppuccin Mocha)

The default theme is based on **Catppuccin Mocha**, optimized for dark terminal environments.

| Semantic Role                | Hex Code  | Description                                     |
| :--------------------------- | :-------- | :---------------------------------------------- |
| **base**                     | `#14141E` | Main application background                     |
| **surface**                  | `#1E1E2D` | Card and panel backgrounds                      |
| **surface_selected**         | `#2B2C40` | The selected card's band (AAT-AREQ1)            |
| **surface_raised**           | `#313244` | Chips, the Hero Card, the docked bars           |
| **surface_attention**        | `#2E2630` | A card that blocks on the user (AGENT QUESTION) |
| **text**                     | `#CDD6F4` | Primary content text                            |
| **muted**                    | `#7F849C` | Secondary text, dim borders, metadata           |
| **primary**                  | `#89B4FA` | Primary actions, focused states, tool execution |
| **accent**                   | `#96BE96` | Success states, file reads, active highlights   |
| **warning**                  | `#FAB387` | Warnings, operators, non-critical issues        |
| **error**                    | `#E1696E` | Errors, failures, deletions                     |
| **border**                   | `#45475A` | Standard borders                                |
| **border_focused**           | `#89B4FA` | Active/Focused element borders                  |
| **syntax:keyword**           | `#CBA6F7` | Keywords (e.g., `fn`, `let`, `if`)              |
| **syntax:string**            | `#96BE96` | String literals                                 |
| **syntax:function**          | `#89B4FA` | Function definitions and calls                  |
| **syntax:type**              | `#F9E2AF` | Type names, classes, structs                    |
| **syntax:variable**          | `#CDD6F4` | Variable names                                  |
| **syntax:constant**          | `#FAB387` | Constants, numeric literals                     |
| **syntax:comment**           | `#7F849C` | Comments                                        |
| **code_bg**                  | `#191923` | Background for code blocks                      |
| **tooltip_bg**               | `#232332` | Tooltip background color                        |
| **dim_border**               | `#2D2F3C` | Dimmed border for discarded/future events       |
| **dim_text**                 | `#5A5F6E` | Dimmed text for future events/history           |
| **dim_error**                | `#6E3C4B` | Dimmed error color (e.g. idle stop button)      |
| **code_header_bg**           | `#232332` | Background for code block headers               |
| **command_bg**               | `#1E1E2E` | Background for command lines                    |
| **output_bg**                | `#14141E` | Background for command output                   |
| **gutter:stderr:background** | `#E1696E` | Background for stderr gutter indicator          |
| **gutter:stderr:foreground** | `#14141E` | Foreground for stderr gutter indicator          |
| **terminal:stdout**          | `#CDD6F4` | Standard terminal output                        |
| **terminal:stderr**          | `#E1696E` | Standard error output                           |
| **terminal:command**         | `#89B4FA` | Executed command text                           |
| **terminal:success**         | `#96BE96` | Success messages                                |
| **terminal:failure**         | `#E1696E` | Failure messages                                |
| **terminal:warning**         | `#FAB387` | Warning messages                                |
| **terminal:info**            | `#89B4FA` | Info messages                                   |

## Semantic Usage Guidelines

### Status Indicators

- **Success**: `green (accent)` - Used for successful exit codes, file additions, and completed tasks.
- **Failure**: `red (error)` - Used for non-zero exit codes, file deletions, and error messages.
- **Warning**: `peach (warning)` - Used for pipeline operators (`|`, `&&`) and potential issues.
- **Running/Active**: `blue (primary)` - Used for active spinners, focused borders, and tool execution.

### Text Hierarchy

- **Primary Content**: `text` - Standard output, main descriptions.
- **Secondary/Meta**: `muted` - Timestamps, file paths, size indicators, dimmed history.
- **Headers**: `blue (primary)` or `green (accent)` depending on context (Action vs View).

## Brand / Logo Colors

The ASCII logo diamond uses a 12-color cyan-blue gradient. These colors are
part of the `Theme` struct and can be overridden in custom TOML theme files.
See [Brand-Style-Guide.md](Brand-Style-Guide.md) for the full logo specification.

| Index | Default (Hex) | Position         |
| :---- | :------------ | :--------------- |
| 1     | `#76C6FA`     | Top              |
| 2     | `#75FBF6`     | Row 2, left      |
| 3     | `#81C9FA`     | Row 2, center    |
| 4     | `#94CCF9`     | Row 2, right     |
| 5     | `#69C2F9`     | Row 3, left      |
| 6     | `#79C7F9`     | Row 3, mid-left  |
| 7     | `#A3CFFA`     | Row 3, mid-right |
| 8     | `#BBD3FA`     | Row 3, right     |
| 9     | `#86CAF9`     | Row 4, left      |
| 10    | `#9BCDFA`     | Row 4, center    |
| 11    | `#B4D2FA`     | Row 4, right     |
| 12    | `#ABD1FA`     | Bottom           |

**Logo text**: `#FCFFFE` (near-white)

### TOML Override Example

```toml
logo-text = "#FFFFFF"
logo-gradient = [
  "#76C6FA", "#75FBF6", "#81C9FA", "#94CCF9",
  "#69C2F9", "#79C7F9", "#A3CFFA", "#BBD3FA",
  "#86CAF9", "#9BCDFA", "#B4D2FA", "#ABD1FA"
]
```

## Spinners

Spinners are animated indicators used to show active processes or pending states. They are defined by a named sequence of characters (frames), a color, and a timing interval.

### Structure

Each spinner definition consists of:

- **Name**: The unique identifier used by the application (e.g., `awaiting_confirmation`).
- **Frames**: A sequence of frames to be drawn cyclically. Each frame consists of a text string and an optional specific duration.
  - **Inline Colors**: The text string supports inline semantic color tags in the format `{role}` (e.g., `{error}X{muted}Y`). These tags map to the corresponding theme colors.
- **Interval**: The default duration (in milliseconds) for frames that do not specify their own duration.
- **Color**: The default semantic color role used for the spinner if no inline color is specified. Must be a valid [Semantic Role](#color-palette-catppuccin-mocha).
- **Alt**: A static string displayed when animations are disabled or in non-interactive modes. The application defines it as a message of the TUI's `tui` catalog, so it is localized ([Localization.md § TUI](Localization.md#tui)).

### Theme Overrides

Themes can override the **Frames**, **Interval**, and **Color** of a spinner. The **Name** and **Alt** text are fixed by the application logic to ensure consistent meaning.

### Standard Spinners

The following spinners are defined by the Agent Harbor specification:

#### `awaiting_confirmation`

Used when a user action (like sending a message) has been submitted locally but not yet acknowledged by the server.

- **Default Frames**: `⠋`, `⠙`, `⠹`, `⠸`, `⠼`, `⠴`, `⠦`, `⠧`, `⠇`, `⠏` (Standard Braille dots)
- **Default Interval**: 80ms
- **Default Color**: `color:muted`
- **Alt Text**: `...`

### Theme Configuration

In a theme TOML file, spinners are defined in a `[spinners]` table. You can define reusable frame sequences to easily assign the same animation to multiple spinners.

```toml
[spinners.sequences]
# Simple string sequence (uses spinner's default color and interval)
dots = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]

# Complex sequence with inline colors and durations (keyframes)
pulse = [
    { text = "{dim_text}•", duration = 100 },
    { text = "{text}•", duration = 300 },    # Hold bright state longer
    { text = "{dim_text}•", duration = 100 }
]

# Sequence using multi-character strings and mixed colors
multicolor = [
    { text = "{error}x{muted}y", duration = 200 },
    { text = "{muted}x{error}y", duration = 200 }
]

[spinners.definitions]
# Override the standard awaiting_confirmation spinner
awaiting_confirmation = { sequence = "dots", interval = 80, color = "muted" }

# Define another spinner using the pulse sequence
processing = { sequence = "pulse", interval = 100, color = "primary" }
```
