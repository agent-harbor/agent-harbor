# Theme: Dark (Neon Cyan)

**Inherits**: [Design-System.md](Design-System.md)

This is the default Agent Harbor theme. Terminal-inspired dark aesthetic with neon cyan accents.

## Token Values

### Surfaces

| Token               | Value     | Origin               |
| ------------------- | --------- | -------------------- |
| `--surface-page`    | `#030712` | Tailwind gray-950    |
| `--surface-card`    | `#0d1117` | GitHub-inspired dark |
| `--surface-overlay` | `#111827` | Tailwind gray-900    |
| `--surface-hover`   | `#1f2937` | Tailwind gray-800    |

### Text

| Token              | Value     | Origin               |
| ------------------ | --------- | -------------------- |
| `--text-primary`   | `#e5e7eb` | Tailwind gray-200    |
| `--text-secondary` | `#9ca3af` | Tailwind gray-400    |
| `--text-muted`     | `#6b7280` | Tailwind gray-500    |
| `--text-heading`   | `#ffffff` | White                |
| `--text-inverse`   | `#030712` | For text on brand bg |

### Borders

| Token              | Value                   | Origin            |
| ------------------ | ----------------------- | ----------------- |
| `--border-default` | `#1f2937`               | Tailwind gray-800 |
| `--border-subtle`  | `rgba(255,255,255,0.1)` | 10% white         |
| `--border-active`  | `rgba(0,255,247,0.5)`   | Cyan glow         |

### Brand

| Token             | Value                 | Origin      |
| ----------------- | --------------------- | ----------- |
| `--brand-primary` | `#00fff7`             | Neon cyan   |
| `--brand-hover`   | `#00e0d9`             | Darker cyan |
| `--brand-light`   | `rgba(0,255,247,0.1)` | 10% cyan    |
| `--brand-glow`    | `rgba(0,255,247,0.5)` | Glow effect |

### Status

| Token              | Value     | Origin     |
| ------------------ | --------- | ---------- |
| `--status-success` | `#4ade80` | green-400  |
| `--status-active`  | `#fb923c` | orange-400 |
| `--status-warning` | `#facc15` | yellow-400 |
| `--status-error`   | `#f87171` | red-400    |
| `--status-neutral` | `#6b7280` | gray-500   |

### Scrollbar

| Token                      | Value     |
| -------------------------- | --------- |
| `--scrollbar-track`        | `#030712` |
| `--scrollbar-thumb`        | `#374151` |
| `--scrollbar-thumb-hover`  | `#4b5563` |
| `--scrollbar-thumb-active` | `#00fff7` |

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
  background-image: radial-gradient(#00fff7 1px, transparent 1px);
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

On card hover: `hover:shadow-[0_0_15px_rgba(0,255,247,0.06)]`

### Backdrop Blur

Modals and overlays use `backdrop-blur-md` for depth.
