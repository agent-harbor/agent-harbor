# WebUI — Visual Review Brief

**Inherits**: Read [Design-System.md](Design-System.md) first. Evaluate against that palette and spacing system exclusively.

## What You're Reviewing

The Agent Harbor WebUI — a task-centric interface for creating and monitoring AI coding sessions. Dark theme, terminal-inspired aesthetic. Used by developers who expect a polished, IDE-like experience comparable to VS Code, Cursor, or Figma.

## Pages

### Home (conversation page)

- **Left**: the tree sidebar: New Conversation and the Manager conversations on top, then the Active Branches with their live sessions, then a collapsed History; a double click on its top-bar toggle maximizes it into a card grid (not the Dashboard)
- **Center**: the Manager conversation as a chat; the input names no model or repository, with a settings icon
- **Right**: the changes sidebar (tabs Requirements, Specs, Implementation Details, Tests, Code); feedback requests are Questions rows at the top of the centre
- Specified in [WebUI-PRD.md → Home: the Conversation Page](../WebUI-PRD.md#home-the-conversation-page)

### Dashboard

- A page of its own at `/dashboard`, reached from the hamburger menu
- **InstructionsCard**: Draft task input with agent selector, compact action bar
- **Adaptive TaskCards**: Scale across hero/expanded/compact tiers based on task count. Phase-aware content (research threads, feature catalogs, milestone timelines)
- **Filter bar**: Repo and status dropdowns + "Auto-show Inbox" toggle docked right
- **Footer**: Context-sensitive keyboard shortcuts, micro text (9px)

### Task Details (3-column layout)

- **Left sidebar**: Task list with progress bars, collapsible
- **Center**: Agent activity timeline (chat-style cards: thinking, read, edited, ran, user input). Follow-up InstructionsCard pinned at bottom.
- **Right panel**: File diff viewer with syntax highlighting, file navigation tabs

## Design Principles

1. **Content-first**: Borders, chrome, and separators should be nearly invisible. They exist to provide structure, not to draw attention. The content (code, text, status indicators) should dominate.
2. **Consistent indentation**: All activity cards (agent and user) share the same left edge. No card type should be indented differently.
3. **Typographic hierarchy**: Clear distinction between titles (semibold, larger), metadata (smaller, muted), and content (readable, primary color).
4. **Color semantics**: Emerald=running, amber=blocked/paused, cyan=feedback, red=failed, blue=progress bars, violet=research, green=file edits, purple=thinking.

## Evaluation Criteria (in order)

1. **Border subtlety** — Borders must be near-invisible (white/6-8% or the design system's --border-default). No border should be the first thing your eye sees. Column separators, card borders, file separators, diff gutters, sticky headers — all should recede behind content.
2. **Typography consistency** — Font sizes and weights should be consistent across the same hierarchy level. All card headers at one size, all metadata at another, all body text at another. No two cards in the same timeline should use different text sizes for the same type of content.
3. **Spacing rhythm** — Consistent padding within cards, between cards, and between sections. The gap between the sidebar and center panel should match the visual weight of the gap between center and right panel.
4. **Color harmony** — All accent colors should feel part of the same palette. No jarring or overly saturated elements. Status indicators should be immediately distinguishable without being loud.
5. **Information density** — Compact without being cramped. Every pixel should earn its place. No excessive whitespace, but adequate breathing room between content blocks.
6. **Professional polish** — This should look like a shipping product from a well-funded company, not a prototype or side project.

## Design Token Usage

Components must use semantic design tokens defined in `app.css` rather than hardcoded Tailwind color classes. This ensures visual consistency and enables sweeping palette changes via token updates.

**Token families:**

- `--surface-*` — background colors: `surface-page`, `surface-card`, `surface-overlay`, `surface-hover`, `surface-elevated` (raised elements), `surface-inset` (recessed areas, code blocks)
- `--text-*` — text colors: `text-primary`, `text-secondary`, `text-muted`, `text-ghost` (very muted labels, timestamps), `text-heading`, `text-inverse`
- `--border-*` — border colors: `border-default`, `border-subtle`, `border-active`, `border-interactive` (buttons, inputs)
- `--brand-*` — accent colors: `brand-primary`, `brand-hover`, `brand-light`, `brand-glow`
- `--status-*` — semantic status: `status-success`, `status-active`, `status-warning`, `status-error`, `status-neutral`

**What to avoid:** Hardcoded Tailwind colors like `bg-gray-900`, `text-gray-400`, `border-white/10`, `bg-white/[0.05]`. These bypass the design system and break when tokens change. Replace them with their semantic equivalents (e.g., `bg-surface-elevated`, `text-text-ghost`, `border-border-interactive`).

## How to Report

Under 250 words. Lead with 1-sentence overall impression. List specific issues with exact locations (e.g., "center panel sticky header: border too visible"). End with top 3 priority fixes with specific CSS-level suggestions. Rate 1-10.

## See Also

- [WebUI-PRD.md](../WebUI-PRD.md) — full product requirements
- [How to Iterate on Visual Designs](../../docs/contributors/how-to-iterate-on-visual-designs.md) — visual review methodology
