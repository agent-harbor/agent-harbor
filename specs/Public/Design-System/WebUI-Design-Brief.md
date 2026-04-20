# WebUI Dashboard — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) first. Evaluate against that palette and spacing system exclusively.

## What You're Reviewing

The Agent Harbor WebUI Dashboard — a task-centric interface for creating and monitoring AI coding sessions. Dark theme, terminal-inspired aesthetic. Used by developers who expect a polished, IDE-like experience.

## Product-Specific Patterns

- Task cards: fixed-height, bordered, with status-colored indicators
- Draft cards: variable height with textarea and compact inline controls
- Activity rows: 3 fixed-height lines per active task, SSE-updated
- Keyboard navigation: blue border on keyboard-selected cards (never on click)
- Footer: context-sensitive shortcuts bar, micro text (9px)

## Evaluation Priorities (in order)

1. Card layout consistency — fixed heights maintained, no content overflow
2. Information density — compact but readable, no wasted space
3. Status indicators — correct colors per status, immediately distinguishable
4. Typography hierarchy — clear distinction between title, metadata, activity
5. Professional polish — shipping product, not prototype

## How to Report

Under 200 words. Lead with 1-sentence overall impression. List specific issues with locations. End with 1-2 highest-priority fixes. Rate 1-10.

**Consistency rule**: Do not evaluate against a different palette or spacing system than Design-System.md defines.

## Electron App Evaluation

The WebUI runs both in-browser and as an Electron desktop app. When reviewing Electron screenshots, additionally evaluate:

- **Title bar integration** — on macOS, `hiddenInset` style blends the title bar into the app. Content should not overlap the traffic light buttons. On Windows/Linux, the system title bar sits above the content.
- **Window edge spacing** — content should have adequate padding from window borders, especially the top edge where the title bar integrates.
- **Scroll and resize** — layout should adapt without clipping at the window boundary. Sidebar and main content should resize proportionally.
- **Focus rings** — should stay inset from the window frame, not extend to edges.
- **Native feel** — the app should feel like a native desktop tool, not a web page in a frame. Scrollbars, selection, and drag behavior should feel platform-appropriate.

## Dual Theme Evaluation

Both themes (Dark Neon Cyan and Light Figma Clean) must pass the same evaluation criteria. When reviewing, check that all elements render correctly in both themes. Report any elements that look correct in one theme but broken in the other.

## See Also

- [WebUI-PRD.md](../WebUI-PRD.md) — full product requirements for the dashboard
- [How to Add WebUI Features](../../docs/contributors/how-to-add-webui-features.md) — implementation process
- [How to Iterate on Visual Designs](../../docs/contributors/how-to-iterate-on-visual-designs.md) — visual review methodology
