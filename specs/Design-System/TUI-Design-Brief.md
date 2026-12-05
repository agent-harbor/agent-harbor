# Terminal UI — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) for brand colors. The TUI uses terminal-native rendering, not web CSS.

## What You're Reviewing

The Agent Harbor TUI — a terminal-based interface for monitoring agent sessions. Renders in a terminal emulator using ANSI colors. Its views are reviewed in Storybook under `TUI/` (WebUI-Testing-Architecture.md WTA-AREQ15).

## Product-Specific Patterns

- Diamond logo with 12-color gradient (see Brand-Style-Guide.md)
- Cards are bands of background colour separated by a row of the screen background; box-drawing borders only on modals and popups (Agent-Activity-TUI-PRD.md AAT-AREQ1)
- Details collapsed at rest and opened in place (AAT-AREQ2)
- Status colors: green (success), red (error), yellow (warning), cyan (active)
- Spinner animations with Unicode characters
- Text truncation with ellipsis for narrow terminals
- Color theme configurable via TOML (see TUI-Color-Theme.md)

## Evaluation Priorities

1. Readability at 80x24 minimum terminal size
2. Color contrast on dark backgrounds
3. Cards and content read as separate by background alone, in every bundled theme and under the terminal theme (TUI-Color-Theme.md TCT-AREQ1/2)
4. Spinner and animation smoothness
5. Consistent use of bold/dim/italic attributes

## How to Report

Under 200 words. Rating 1-10.

**Consistency rule**: Do not evaluate against a different palette or spacing system than Design-System.md defines.
