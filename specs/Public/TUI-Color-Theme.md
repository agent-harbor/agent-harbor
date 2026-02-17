# TUI Color Theme Specification

This document defines the shared color theme and semantic color mappings used across all Agent Harbor TUI components (Dashboard, Agent Activity, SessionViewer).

## Notation

In design specifications, colors are referenced using the semantic notation **`color:semantic`**.

- **Semantic**: The role or meaning (e.g., Primary, Success, Error).

Example: `color:primary`, `color:success`, `color:error`.

The mapping from Semantic roles to actual colors is defined in the [Color Palette](#color-palette-agent-harbor-brand) section.

## Custom Color Themes

Color themes can be distributed as TOML files. Users can specify their preferred theme through the `tui-theme` configuration setting.

Example configuration:

```toml
[tui]
tui-theme = "path/to/my-theme.toml"
```

The TOML file should define the RGB values for each semantic role.

## Color Palette (Agent Harbor Brand)

The default theme uses the **Agent Harbor brand palette** — vivid cyan on deep
dark backgrounds, optimized for dark terminal environments. See
[Brand-Style-Guide.md](Brand-Style-Guide.md) for the full brand identity.

| Semantic Role                | Hex Code  | Description                                      |
| :--------------------------- | :-------- | :----------------------------------------------- |
| **base**                     | `#0A0F1A` | Main application background (gray-975)           |
| **surface**                  | `#111827` | Card and panel backgrounds (gray-900)            |
| **text**                     | `#CDD6F4` | Primary content text                             |
| **muted**                    | `#7F849C` | Secondary text, dim borders, metadata            |
| **primary**                  | `#00FFF7` | Brand cyan — primary actions, focused states     |
| **accent**                   | `#96BE96` | Success states, file reads, active highlights    |
| **warning**                  | `#FAB387` | Warnings, operators, non-critical issues         |
| **error**                    | `#E1696E` | Errors, failures, deletions                      |
| **border**                   | `#1F2937` | Standard borders (gray-800)                      |
| **border_focused**           | `#00FFF7` | Brand cyan — active/focused element borders      |
| **syntax:keyword**           | `#CBA6F7` | Keywords (e.g., `fn`, `let`, `if`)               |
| **syntax:string**            | `#96BE96` | String literals                                  |
| **syntax:function**          | `#00FFF7` | Function definitions and calls                   |
| **syntax:type**              | `#F9E2AF` | Type names, classes, structs                     |
| **syntax:variable**          | `#CDD6F4` | Variable names                                   |
| **syntax:constant**          | `#FAB387` | Constants, numeric literals                      |
| **syntax:comment**           | `#7F849C` | Comments                                         |
| **code_bg**                  | `#030712` | Background for code blocks (gray-950)            |
| **tooltip_bg**               | `#1F2937` | Tooltip background color (gray-800)              |
| **dim_border**               | `#111827` | Dimmed border for discarded/future events        |
| **dim_text**                 | `#4B5563` | Dimmed text for future events/history (gray-600) |
| **dim_error**                | `#6E3C4B` | Dimmed error color (e.g. idle stop button)       |
| **code_header_bg**           | `#1F2937` | Background for code block headers (gray-800)     |
| **command_bg**               | `#111827` | Background for command lines (gray-900)          |
| **output_bg**                | `#0A0F1A` | Background for command output (same as base)     |
| **gutter:stderr:background** | `#E1696E` | Background for stderr gutter indicator           |
| **gutter:stderr:foreground** | `#0A0F1A` | Foreground for stderr gutter indicator           |
| **shadow**                   | `#000000` | Shadow for modal overlays (pure black)           |
| **terminal:stdout**          | `#CDD6F4` | Standard terminal output                         |
| **terminal:stderr**          | `#E1696E` | Standard error output                            |
| **terminal:command**         | `#00FFF7` | Executed command text                            |
| **terminal:success**         | `#96BE96` | Success messages                                 |
| **terminal:failure**         | `#E1696E` | Failure messages                                 |
| **terminal:warning**         | `#FAB387` | Warning messages                                 |
| **terminal:info**            | `#00FFF7` | Info messages                                    |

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
Source of truth: public Figma node `3:969`
(`https://www.figma.com/design/z4M3yYAIgvMtSfCTYALXP7/%F0%9F%94%B7-agent-harbor?node-id=3-969`).

| Index | Default (Hex) | Position         |
| :---- | :------------ | :--------------- |
| 1     | `#6792FF`     | Top              |
| 2     | `#5C8AFF`     | Row 2, left      |
| 3     | `#5284FF`     | Row 2, center    |
| 4     | `#497CFF`     | Row 2, right     |
| 5     | `#5082FF`     | Row 3, left      |
| 6     | `#477BFF`     | Row 3, mid-left  |
| 7     | `#336EFF`     | Row 3, mid-right |
| 8     | `#2A68FF`     | Row 3, right     |
| 9     | `#326DFF`     | Row 4, left      |
| 10    | `#2867FF`     | Row 4, center    |
| 11    | `#1F61FF`     | Row 4, right     |
| 12    | `#1359FF`     | Bottom           |

**Logo text**: `#FCFFFE` (near-white)

### TOML Override Example

```toml
logo-text = "#FFFFFF"
logo-gradient = [
  "#6792FF", "#5C8AFF", "#5284FF", "#497CFF",
  "#5082FF", "#477BFF", "#336EFF", "#2A68FF",
  "#326DFF", "#2867FF", "#1F61FF", "#1359FF"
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
- **Color**: The default semantic color role used for the spinner if no inline color is specified. Must be a valid [Semantic Role](#color-palette-agent-harbor-brand).
- **Alt**: A static string displayed when animations are disabled or in non-interactive modes. This is defined by the application and supports i18n.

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
