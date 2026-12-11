# Terminal UI — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) for brand colors. The TUI uses terminal-native rendering, not web CSS.

## What You're Reviewing

The Agent Harbor TUI — a terminal-based interface for monitoring agent sessions. Renders in a terminal emulator using ANSI colors. Its views are reviewed in Storybook under `TUI/` (WebUI-Testing-Architecture.md WTA-AREQ15).

## Product-Specific Patterns

- Diamond logo with 12-color gradient (see Brand-Style-Guide.md)
- Two windows: pinned (one session) and manager (all sessions, the WebUI's task details page) (TUI-PRD.md TWK-AREQ1..9)
- A calm feed: prose, one `◆ Verb subject` row per call (meta and `▸` at the right), plain symmetric bands, box-drawing borders only on modals and popups (Agent-Activity-TUI-PRD.md AAT-AREQ7, AAT-AREQ8)
- Details collapsed at rest and opened in place, in a well (AAT-AREQ2)
- The account's theme in true colour, with a form for every indicator down to no colour and ASCII (TUI-Color-Theme.md TCT-AREQ3, TCT-AREQ4; AAT-AREQ15)
- One braille cell moves per running thing, in the dock; everything else changes colour; nothing blinks (AAT-AREQ14)
- Text truncation with ellipsis for narrow terminals
- Color theme configurable via TOML (see TUI-Color-Theme.md)

## Evaluation Priorities

1. Readability at 80x24 minimum terminal size
2. Color contrast on dark backgrounds
3. Cards and content read as separate by background alone, in every bundled theme and under the terminal theme (TUI-Color-Theme.md TCT-AREQ1/2)
4. Motion stays in the dock and never blinks (AAT-AREQ14)
5. Consistent use of bold/dim/italic attributes

## How to Report

Under 200 words. Rating 1-10.

**Consistency rule**: Do not evaluate against a different palette or spacing system than Design-System.md defines.
