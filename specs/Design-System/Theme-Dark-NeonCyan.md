# Theme: Dark (Website-Aligned)

**Inherits**: [Design-System.md](Design-System.md)

This was the default Agent Harbor theme until 2026-11-25; the default on a dark OS is now Graphite ([Themes.md THM-5a](Themes.md#thm-5-choosing-a-theme)). Blue-tinted dark aesthetic with soft cyan accents, aligned to the agent-harbor.com website design tokens.

## Token Values

### Surfaces

| Token               | Value     | Origin                            |
| ------------------- | --------- | --------------------------------- |
| `--surface-page`    | `#05070d` | Website --color-background        |
| `--surface-card`    | `#0a101f` | Website --color-surface-container |
| `--surface-overlay` | `#111a2e` | Website --color-surface-variant   |
| `--surface-hover`   | `#1a2542` | Website --color-surface-bright    |

### Text

| Token              | Value     | Origin                             |
| ------------------ | --------- | ---------------------------------- |
| `--text-primary`   | `#f7f5fd` | Website --color-on-surface         |
| `--text-secondary` | `#abaab1` | Website --color-on-surface-variant |
| `--text-muted`     | `#475c85` | Website --color-outline            |
| `--text-heading`   | `#f7f5fd` | Aligned with primary               |
| `--text-inverse`   | `#05070d` | For text on brand bg               |

### Borders

| Token              | Value                      | Origin                          |
| ------------------ | -------------------------- | ------------------------------- |
| `--border-default` | `#2d3a54`                  | Website --color-outline-variant |
| `--border-subtle`  | `#111a2e`                  | Matches surface-variant         |
| `--border-active`  | `rgba(143, 245, 255, 0.5)` | Soft cyan glow                  |

### Brand

| Token             | Value                      | Origin                      |
| ----------------- | -------------------------- | --------------------------- |
| `--brand-primary` | `#8ff5ff`                  | Website --color-primary     |
| `--brand-hover`   | `#00deec`                  | Website --color-primary-dim |
| `--brand-light`   | `rgba(143, 245, 255, 0.1)` | 10% brand primary           |
| `--brand-glow`    | `rgba(143, 245, 255, 0.5)` | Glow effect                 |

### Status

One hue per state (dot / ring at the first value, the word at the
`-text` value, a chip tint at 9 % of the dot, `--status-tint`), the same hues in both
themes; `webui/app/src/app.css` is the source of truth.

| Token              | Dot       | `-text`            | State                                 |
| ------------------ | --------- | ------------------ | ------------------------------------- |
| `--status-active`  | `#38bdf8` | `#7dd3fc`          | running, working (in progress)        |
| `--status-queued`  | `#a78bfa` | `#c4b5fd`          | queued, provisioning, starting        |
| `--status-waiting` | `#fbbf24` | `#fcd34d`          | waiting for input, review or approval |
| `--status-warning` | `#fb923c` | `#fdba74`          | stuck, stalled, caution               |
| `--status-error`   | `#ff716c` | `#fca5a5`          | failed, error                         |
| `--status-success` | `#4ade80` | `#86efac`          | completed, healthy                    |
| `--status-paused`  | `#94a3b8` | `#cbd5e1`          | paused                                |
| `--status-skipped` | `#6b7280` | `#9ca3af`          | cancelled, stopped, skipped           |
| `--status-neutral` | `#6b7280` | `--text-secondary` | idle, planned                         |

### Scrollbar

| Token                      | Value     |
| -------------------------- | --------- |
| `--scrollbar-track`        | `#05070d` |
| `--scrollbar-thumb`        | `#2d3a54` |
| `--scrollbar-thumb-hover`  | `#475c85` |
| `--scrollbar-thumb-active` | `#8ff5ff` |

## Dark-Specific Effects

### Neon Text Glow

```css
.neon-text {
  text-shadow: 0 0 10px var(--brand-glow);
}
```

Applied to hero headings, brand logo text, and accent labels where a terminal glow is desired.

### Grid Pattern Background

```css
.bg-grid-pattern {
  background-image: radial-gradient(#8ff5ff 1px, transparent 1px);
  background-size: 30px 30px;
  opacity: 0.15;
}
```

Subtle cyan dot grid used behind hero sections.

### Brand Glow Shadow

```css
.shadow-brand-glow {
  box-shadow: 0 0 20px var(--brand-glow);
}
```

Used on hover states for primary cards and action elements.

### Card Hover Shadow

On card hover: `hover:shadow-[0_0_15px_rgba(143,245,255,0.06)]`

### Backdrop Blur

Modals and overlays use `backdrop-blur-md` for depth.
