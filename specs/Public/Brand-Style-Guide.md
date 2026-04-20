# Agent Harbor Brand Style Guide

This document consolidates all brand identity rules for Agent Harbor. It is the
single source of truth for the name, logo, color palette, and usage guidelines
across every surface (TUI, web, documentation, marketing).

## Brand Identity

- **Name**: "Agent Harbor" — always two words, both capitalized.
- **Lowercase usage**: In the ASCII logo and informal contexts, "agent harbor" (all
  lowercase) is acceptable.
- **Abbreviation**: "AH" or "ah" (in CLI commands, e.g., `ah tui`).

## Logo

The logo is a diamond-shaped pattern of filled circles arranged in six rows with
the words "agent" and "harbor" to the right:

```
        ●               ← row 1 (1 circle)
      ● ● ●    agent    ← row 2 (3 circles)
    ●  ●   ● ●  harbor  ← row 3 (4 circles, widest row)
      ● ● ●             ← row 4 (3 circles)
        ●               ← row 5 (1 circle)
```

Each circle is colored with a unique shade from the cyan-blue gradient defined
below. The text is rendered in bold near-white.

## UI Brand Colors

While the logo uses a 12-color gradient, the UI across all properties uses a simplified brand palette:

| Token         | Value   | Usage                                               |
| ------------- | ------- | --------------------------------------------------- |
| Brand Primary | #8ff5ff | Accent color, interactive elements, selected states |
| Brand Hover   | #00deec | Hover states for brand-colored elements             |
| Brand Dim     | #00eefc | Secondary accent, fixed container                   |
| Secondary     | #ac89ff | Supporting accent (purple)                          |
| Tertiary      | #65afff | Additional accent (blue)                            |
| Error         | #ff716c | Error states, destructive actions                   |

### Logo Variants

| Variant             | When Used                                                    | Details                                                                                                                              |
| :------------------ | :----------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------- |
| **PNG image**       | Terminals with modern image protocols (Kitty, iTerm2, Sixel) | Embedded at build time from `assets/agent-harbor-logo.png`. Composited onto the themed background to avoid alpha-blending artifacts. |
| **ASCII (large)**   | Default terminal fallback                                    | Uses `⬤` (U+2B24, Black Large Circle) for each position.                                                                             |
| **ASCII (small)**   | Kitty terminal                                               | Uses `●` (U+25CF, Black Circle) — Kitty's font renders `⬤` too wide.                                                                 |
| **256-color ASCII** | GNU Screen (`$TERM` contains "screen")                       | Same glyph layout but colors are mapped to the nearest 256-color palette index via the 6×6×6 color cube.                             |

### Logo Gradient (12 Colors)

The diamond pattern uses a 12-color cyan-blue gradient, numbered by position
(top-to-bottom, left-to-right within each row):

| Index | Hex       | RGB               | Position         |
| :---- | :-------- | :---------------- | :--------------- |
| c1    | `#76C6FA` | `(118, 198, 250)` | Top              |
| c2    | `#75FBF6` | `(117, 251, 246)` | Row 2, left      |
| c3    | `#81C9FA` | `(129, 201, 250)` | Row 2, center    |
| c4    | `#94CCF9` | `(148, 204, 249)` | Row 2, right     |
| c5    | `#69C2F9` | `(105, 194, 249)` | Row 3, left      |
| c6    | `#79C7F9` | `(121, 199, 249)` | Row 3, mid-left  |
| c7    | `#A3CFFA` | `(163, 207, 250)` | Row 3, mid-right |
| c8    | `#BBD3FA` | `(187, 211, 250)` | Row 3, right     |
| c9    | `#86CAF9` | `(134, 202, 249)` | Row 4, left      |
| c10   | `#9BCDFA` | `(155, 205, 250)` | Row 4, center    |
| c11   | `#B4D2FA` | `(180, 210, 250)` | Row 4, right     |
| c12   | `#ABD1FA` | `(171, 209, 250)` | Bottom           |

**Logo text color**: `#FCFFFE` / `(252, 255, 254)` — near-white.

### Theme Integration

The 12 gradient colors and logo text color are stored in the `Theme` struct as
`logo_gradient: [Color; 12]` and `logo_text: Color`. They can be overridden in
custom TOML theme files:

```toml
logo-text = "#FFFFFF"
logo-gradient = [
  "#76C6FA", "#75FBF6", "#81C9FA", "#94CCF9",
  "#69C2F9", "#79C7F9", "#A3CFFA", "#BBD3FA",
  "#86CAF9", "#9BCDFA", "#B4D2FA", "#ABD1FA"
]
```

The high-contrast theme preserves the default gradient (brand identity) but
adjusts `logo_text` to `#E2E8F0` (Tailwind slate-200) for consistency with the
high-contrast text color.

## TUI Visual Identity

The TUI follows **Charm (Bubble Tea / Lip Gloss)** design principles. The
complete semantic color palette is defined in
[TUI-Color-Theme.md](TUI-Color-Theme.md). Key styling patterns:

- **Rounded borders**: `BorderType::Rounded` on all cards and components.
- **Shadows**: 1 px offset drop-shadow using `color:shadow` behind modals.
- **Padding**: 1 px standard card padding; 3 px horizontal for modal content.
- **Title boxes**: `┤ Title ├` glyphs in card headers, bold text.
- **Footer key+label pattern**: `KEY Label • KEY Label` with color-coded keys
  (success for apply, error for cancel, primary for edit).
- **Separators**: `─` (light horizontal dash) for section dividers, styled with
  `color:border` or `color:muted`.

## SessionViewer Brand

The SessionViewer uses a slightly darker background shade than the main terminal
(e.g., `#0f141a` vs `#0b1016`) with **neon cyan accent bars** to match the logo
gradient palette. Pipeline rows use a subtle frosted-glass effect.

See [ah-agent-record.md](ah-agent-record.md) for full SessionViewer design
details.

## Documentation Site Brand

The docs site (`docs.agent-harbor.com`) follows Agent Harbor branding:

- Uses the Agent Harbor name and logo in the persistent header.
- Color palette is consistent with the TUI/WebUI palette (without requiring
  pixel-perfect matches).
- Supports light and dark themes via the Nextra theme toggle.

See [Docs-Site-PRD.md](Docs-Site-PRD.md) for the full documentation site
specification.
