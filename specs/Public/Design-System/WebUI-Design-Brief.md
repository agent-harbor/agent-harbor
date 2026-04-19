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

## Dual Theme Evaluation

Both themes (Dark Neon Cyan and Light Figma Clean) must pass the same evaluation criteria. When reviewing, check that all elements render correctly in both themes. Report any elements that look correct in one theme but broken in the other.
