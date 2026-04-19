# Terminal UI — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) for brand colors. The TUI uses terminal-native rendering, not web CSS.

## What You're Reviewing

The Agent Harbor TUI — a terminal-based interface for monitoring agent sessions. Renders in a terminal emulator using ANSI colors and Unicode box-drawing characters.

## Product-Specific Patterns

- Diamond logo with 12-color gradient (see Brand-Style-Guide.md)
- Box-drawing borders (thin and rounded)
- Status colors: green (success), red (error), yellow (warning), cyan (active)
- Spinner animations with Unicode characters
- Text truncation with ellipsis for narrow terminals
- Color theme configurable via TOML (see TUI-Color-Theme.md)

## Evaluation Priorities

1. Readability at 80x24 minimum terminal size
2. Color contrast on dark backgrounds
3. Alignment of box-drawn elements
4. Spinner and animation smoothness
5. Consistent use of bold/dim/italic attributes

## How to Report

Under 200 words. Rating 1-10.

**Consistency rule**: Do not evaluate against a different palette or spacing system than Design-System.md defines.
