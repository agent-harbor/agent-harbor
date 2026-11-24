# Agent Harbor Design System

## Purpose

This document is the canonical design system reference for all Agent Harbor products. It defines structural patterns, semantic tokens, typography, spacing, and component conventions that are **theme-agnostic**. Concrete color values live in theme-specific files:

- [Theme-Dark-NeonCyan.md](Theme-Dark-NeonCyan.md) — dark theme (Neon Cyan, the default in a dark OS)
- [Theme-Light-Figma.md](Theme-Light-Figma.md) — light theme (Figma Clean, the default in a light OS)
- [Themes.md](Themes.md) — every WebUI theme: the six added ones inspired by
  editor colour schemes (Nocturne/Dracula, Fjord/Nord, Onyx/One Dark, Solar
  Dark and Solar Light/Solarized, Daylight/GitHub Light; all MIT), their token
  values, the `data-theme` mechanism, the `ui.theme` setting and the contrast
  rules every theme must pass

A theme is a set of values for the tokens below and nothing else: no
component has styles of its own for a theme. The user picks one in the top
bar's hamburger menu or in Settings; "System (dark/light)", the default,
follows the OS between Neon Cyan and Figma Clean ([Themes.md](Themes.md)
THM-4, THM-5). Every theme meets the same contrast rules (THM-6), checked by
a test for every theme.

Visual review sub-agents read this file plus the active theme file to evaluate screenshots.

## Products Using This System

| Product                        | PRD                                                           | Design Brief                                                                 |
| ------------------------------ | ------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| WebUI Dashboard                | [WebUI-PRD.md](../WebUI-PRD.md)                               | [WebUI-Design-Brief.md](WebUI-Design-Brief.md)                               |
| Slint Tier-1 Launcher          | [Slint-Tier1-Launcher-PRD.md](../Slint-Tier1-Launcher-PRD.md) | [Slint-Tier1-Launcher-Design-Brief.md](Slint-Tier1-Launcher-Design-Brief.md) |
| Platform (auth, billing, team) | [Platform-Commercial.md](../Platform-Commercial.md)           | [Platform-Design-Brief.md](Platform-Design-Brief.md)                         |
| Terminal UI                    | [TUI-PRD.md](../TUI-PRD.md)                                   | [TUI-Design-Brief.md](TUI-Design-Brief.md)                                   |
| Documentation Site             | [Docs-Site-PRD.md](../Docs-Site-PRD.md)                       | [Docs-Site-Design-Brief.md](Docs-Site-Design-Brief.md)                       |

### Contributor Guides

- [How to Add WebUI Features](../../docs/contributors/how-to-add-webui-features.md) — 7-layer development process
- [How to Iterate on Visual Designs](../../docs/contributors/how-to-iterate-on-visual-designs.md) — screenshot-driven design review

## Semantic Color Tokens

All colors in the UI are referenced through semantic tokens. Components use Tailwind utility classes mapped to these tokens (e.g., `bg-surface-page`, `text-primary`, `border-default`). Never hardcode raw hex values in components.

### Surfaces

| Token               | Purpose                            |
| ------------------- | ---------------------------------- |
| `--surface-page`    | Outermost page background          |
| `--surface-card`    | Elevated cards, panels, sidebar    |
| `--surface-overlay` | Dropdowns, overlays, modals        |
| `--surface-hover`   | Interactive hover state background |

### Text

| Token              | Purpose                            |
| ------------------ | ---------------------------------- |
| `--text-primary`   | Default body text                  |
| `--text-secondary` | Secondary/supporting text          |
| `--text-muted`     | De-emphasized metadata, timestamps |
| `--text-heading`   | Page/section headings              |
| `--text-inverse`   | Text on brand-colored backgrounds  |

### Borders

| Token              | Purpose                      |
| ------------------ | ---------------------------- |
| `--border-default` | Standard card/table borders  |
| `--border-subtle`  | Lighter separators, dividers |
| `--border-active`  | Active/selected state border |

### Brand

| Token             | Purpose                                                |
| ----------------- | ------------------------------------------------------ |
| `--brand-primary` | Primary brand accent color                             |
| `--brand-hover`   | Hover state for brand elements                         |
| `--brand-light`   | Subtle brand-tinted background                         |
| `--brand-glow`    | Glow/shadow effect (may be transparent in some themes) |

### Status

Each state has a dot/ring colour (`--status-<state>`), a text colour
(`--status-<state>-text`, ≥ 4.5:1) and a chip tint; components map a
state to them through one shared map
(`webui/shared/src/components/common/status-tone.ts`), never through
palette classes.

| Token              | Purpose                                       |
| ------------------ | --------------------------------------------- |
| `--status-active`  | Running, working, in progress (blue)          |
| `--status-queued`  | Queued, provisioning, starting (violet)       |
| `--status-waiting` | Waiting for input, review or approval (amber) |
| `--status-warning` | Stuck, stalled, caution (orange)              |
| `--status-error`   | Failed, overdue, danger (red)                 |
| `--status-success` | Completed, paid, healthy (green)              |
| `--status-paused`  | Paused (slate)                                |
| `--status-skipped` | Cancelled, stopped, skipped (grey)            |
| `--status-neutral` | Idle, planned, inactive, disabled (grey)      |

### Scrollbar

| Token                      | Purpose                        |
| -------------------------- | ------------------------------ |
| `--scrollbar-track`        | Scrollbar track background     |
| `--scrollbar-thumb`        | Scrollbar thumb default        |
| `--scrollbar-thumb-hover`  | Scrollbar thumb on hover       |
| `--scrollbar-thumb-active` | Scrollbar thumb while dragging |

## Typography

### Font Families

- **Body/UI**: Manrope (variable weight 200-800), sans-serif
- **Code/Monospace**: JetBrains Mono (400-700), fallback: Fira Code, ui-monospace

### Size Scale

- **Micro**: `text-[9px]` — timestamps (and the dashboard's footer shortcuts)
- **Card Text**: `text-[11px] font-mono` — session card content
- **Small UI**: `text-xs` (12px) — labels, badges, secondary info, and every status-bar shortcut hint of the home, Manager conversation and task-details pages ([TDP-AREQ21](../WebUI-Task-Details-Page.md#tdp-areq21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox))
- **Body**: `text-sm` (14px) — default body text, form inputs
- **Subheading**: `text-lg` (18px) — section titles
- **Heading**: `text-xl` / `text-2xl` — page titles

### Weight Usage

- **Normal**: `font-normal` (400) — body text
- **Medium**: `font-medium` (500) — labels, nav items
- **Semibold**: `font-semibold` (600) — active nav, card titles
- **Bold**: `font-bold` (700) — page headings

## Spacing

### Card Patterns

- **Card padding**: `p-4` (16px) standard, `p-6` (24px) for larger sections
- **Card gap**: `gap-3` (12px) between cards in a list
- **Section spacing**: `space-y-6` (24px) between page sections
- **Header padding**: `px-6 py-3` — sidebar/nav header areas

### Component Spacing

- **Form gap**: `space-y-4` between form fields
- **Button padding**: `px-4 py-2` standard, `px-3 py-1` compact
- **Badge padding**: `px-2 py-0.5` or `px-3 py-1`

## Component Patterns

### Cards & Surfaces

- Border radius: `rounded-lg` (8px) standard, `rounded-xl` (12px) for main cards
- Border: `border border-default`
- Shadow: theme-dependent (see theme files)
- Background: `bg-surface-card` or `bg-surface-overlay`

### Buttons

- Primary: `bg-brand-primary text-inverse hover:bg-brand-hover` — filled brand color
- Secondary: `border border-default text-primary hover:bg-surface-hover`
- Danger: `bg-red-600 hover:bg-red-700 text-white`
- Always: `cursor-pointer`, `disabled:opacity-50 disabled:cursor-not-allowed`
- Rounded: `rounded-md` or `rounded-lg`

### Focus States

- `focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active`

### Scrollbars

- Width: 10px standard, 8px for code blocks
- Colors: use scrollbar semantic tokens

## Responsive Breakpoints

- **Wide** (>=1200px): Multi-column grid layouts
- **Medium** (768-1199px): Single column
- **Mobile** (<768px): Full width, stacked layout

## Accessibility

- Reduced motion: animations disabled under `prefers-reduced-motion: reduce`
- High contrast mode: `.high-contrast` class available
- Focus rings: visible on keyboard navigation, hidden on mouse

## Brand Reference

For logo, gradient palette (12 colors), and name usage rules, see [Brand-Style-Guide.md](../Brand-Style-Guide.md).
