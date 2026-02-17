# Agent Harbor Brand Style Guide

This document consolidates all brand identity rules for Agent Harbor. It is the
single source of truth for the name, logo, color palette, typography, voice, and
usage guidelines across every surface (TUI, web, documentation, marketing).

## Brand Identity

- **Name**: "Agent Harbor" — always two words, both capitalized.
- **Lowercase usage**: In the ASCII logo and informal contexts, "agent harbor" (all
  lowercase) is acceptable.
- **Abbreviation**: "AH" or "ah" (in CLI commands, e.g., `ah tui`).
- **Tagline**: `// LONG-HORIZON CODING AGENT HARNESS` — displayed in monospace,
  brand cyan color, preceded by a comment marker.
- **Description**: "A powerful YOLO-mode harness for long-horizon vibe
  engineering, enabling local orchestration of Claude, Gemini, and Codex with
  advanced sandboxing and instant rollbacks."
- **Social**: [@agent_harbor](https://x.com/agent_harbor) on X.
- **URLs**: [agent-harbor.dev](https://agent-harbor.dev) (redirects to
  agent-harbor.com).

## Brand Color Palette

The brand uses a **neon-on-dark** aesthetic. The primary brand color is a vivid
cyan that evokes a terminal glow.

### Core Brand Colors

| Role            | Hex / Value              | Usage                                                                   |
| :-------------- | :----------------------- | :---------------------------------------------------------------------- |
| **Brand**       | `#00FFF7`                | Primary accent, CTA buttons, highlighted text, interactive focus states |
| **Brand Hover** | `#00E0D9`                | Hover state for brand-colored elements                                  |
| **Brand Light** | `rgba(0, 255, 247, 0.1)` | Subtle brand-tinted backgrounds                                         |
| **Brand Glow**  | `rgba(0, 255, 247, 0.5)` | Neon glow `text-shadow` and `box-shadow`                                |

### Gray Scale (Website)

The website extends Tailwind's gray palette with darker shades optimized for
OLED and deep-dark terminal aesthetics:

| Token    | Hex       | Usage                             |
| :------- | :-------- | :-------------------------------- |
| gray-200 | `#E5E7EB` | Primary body text (website)       |
| gray-400 | `#9CA3AF` | Secondary/descriptive text        |
| gray-500 | `#6B7280` | Muted text, strikethrough         |
| gray-600 | `#4B5563` | Placeholder text, scrollbar hover |
| gray-700 | `#374151` | Input borders, scrollbar thumb    |
| gray-800 | `#1F2937` | Card borders, section dividers    |
| gray-850 | `#1F2937` | Custom — card backgrounds         |
| gray-900 | `#111827` | Card/panel backgrounds            |
| gray-950 | `#030712` | Page background, scrollbar tracks |
| gray-975 | `#0A0F1A` | Deepest background (custom)       |

Source: `apps/agent-harbor.com/app/globals.css`

### TUI Semantic Color Palette (Catppuccin Mocha)

The TUI uses a separate semantic palette based on **Catppuccin Mocha**,
optimized for dark terminal environments. The full TUI palette is defined in
[TUI-Color-Theme.md](TUI-Color-Theme.md).

### Relationship Between Palettes

The website and TUI palettes are intentionally different in their specifics
(Tailwind gray-scale vs Catppuccin Mocha) but share the same brand identity:
neon cyan accents on a near-black background. The brand cyan `#00FFF7` is the
hero color on the website, while the TUI logo diamond uses a softer 12-color
cyan-blue gradient (see [Logo Gradient](#logo-gradient-12-colors)).

## Typography

| Role           | Font Family                                                        | Fallback Stack                         |
| :------------- | :----------------------------------------------------------------- | :------------------------------------- |
| **Sans-serif** | [Manrope](https://fonts.google.com/specimen/Manrope)               | `ui-sans-serif, system-ui, sans-serif` |
| **Monospace**  | [JetBrains Mono](https://fonts.google.com/specimen/JetBrains+Mono) | `Fira Code, ui-monospace, monospace`   |

### Usage Rules

- **Headings**: Manrope, `font-extrabold` to `font-bold`, tight tracking.
- **Body text**: Manrope, regular weight, relaxed leading.
- **Code, taglines, labels, and form inputs**: JetBrains Mono.
- **Navbar brand name**: JetBrains Mono, bold.
- **TUI**: The terminal's configured monospace font is used for all TUI
  rendering. Typography choices above apply to the website and documentation
  only.

Source: `apps/agent-harbor.com/app/layout.tsx`

## Voice & Tone

The brand voice is **bold, confident, and developer-native**:

- **Hero**: ~~Babysit~~ **Unleash Your Agents.**
- Uses strikethrough for the old way, gradient neon text for the new way.
- Agent names cycle through: Claude, Gemini, Codex, Copilot, Cursor.
- Key phrases: "run for hours", "entire features, migrations, refactors",
  "10x faster than git worktrees".
- Informal, community-oriented early access language: "avid vibecoder",
  "exclusive swag", "direct line to the team".

## Visual Effects

### Neon Glow

The neon glow effect is the signature visual treatment:

```css
/* Text glow */
text-shadow: 0 0 10px rgba(0, 255, 247, 0.5);

/* Button glow (resting) */
box-shadow: 0 0 20px rgba(0, 255, 247, 0.3);

/* Button glow (hover) */
box-shadow: 0 0 30px rgba(0, 255, 247, 0.5);

/* Logo glow */
filter: drop-shadow(0 0 8px rgba(0, 255, 247, 0.4));

/* Video/hero frame glow */
box-shadow: 0 0 40px rgba(0, 255, 247, 0.3);
```

### Grid Pattern

The background uses a subtle cyan dot grid:

```css
background-image: radial-gradient(#00fff7 1px, transparent 1px);
background-size: 30px 30px;
opacity: 0.15;
```

### Gradient Text

Hero text uses a left-to-right gradient from brand cyan to a lighter cyan:

```css
background: linear-gradient(to right, #00fff7 /* cyan-200 */);
-webkit-background-clip: text;
color: transparent;
```

## Logo

The logo is a diamond-shaped pattern of filled circles arranged in five rows
with the words "agent" and "harbor" to the right:

```
        ●               ← row 1 (1 circle)
      ● ● ●    agent    ← row 2 (3 circles)
    ●  ●   ● ●  harbor  ← row 3 (4 circles, widest row)
      ● ● ●             ← row 4 (3 circles)
        ●               ← row 5 (1 circle)
```

Each circle is colored with a unique shade from the cyan-blue gradient defined
below. The text is rendered in bold near-white.

### Logo Variants

| Variant             | When Used                                                    | Details                                                                                                                              |
| :------------------ | :----------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------- |
| **PNG image**       | Terminals with modern image protocols (Kitty, iTerm2, Sixel) | Embedded at build time from `assets/agent-harbor-logo.png`. Composited onto the themed background to avoid alpha-blending artifacts. |
| **ASCII (large)**   | Default terminal fallback                                    | Uses `⬤` (U+2B24, Black Large Circle) for each position.                                                                             |
| **ASCII (small)**   | Kitty terminal                                               | Uses `●` (U+25CF, Black Circle) — Kitty's font renders `⬤` too wide.                                                                 |
| **256-color ASCII** | GNU Screen (`$TERM` contains "screen")                       | Same glyph layout but colors are mapped to the nearest 256-color palette index via the 6×6×6 color cube.                             |
| **Website PNG**     | Website navbar and footer                                    | 32×32 px `public/logo.png`, rendered with a cyan glow drop-shadow.                                                                   |

### Logo Gradient (12 Colors)

The diamond pattern uses a 12-color cyan-blue gradient, numbered by position
(top-to-bottom, left-to-right within each row):
Source of truth: public Figma node `3:969`
(`https://www.figma.com/design/z4M3yYAIgvMtSfCTYALXP7/%F0%9F%94%B7-agent-harbor?node-id=3-969`).

| Index | Hex       | RGB               | Position         |
| :---- | :-------- | :---------------- | :--------------- |
| c1    | `#6792FF` | `(103, 146, 255)` | Top              |
| c2    | `#5C8AFF` | `(92, 138, 255)`  | Row 2, left      |
| c3    | `#5284FF` | `(82, 132, 255)`  | Row 2, center    |
| c4    | `#497CFF` | `(73, 124, 255)`  | Row 2, right     |
| c5    | `#5082FF` | `(80, 130, 255)`  | Row 3, left      |
| c6    | `#477BFF` | `(71, 123, 255)`  | Row 3, mid-left  |
| c7    | `#336EFF` | `(51, 110, 255)`  | Row 3, mid-right |
| c8    | `#2A68FF` | `(42, 104, 255)`  | Row 3, right     |
| c9    | `#326DFF` | `(50, 109, 255)`  | Row 4, left      |
| c10   | `#2867FF` | `(40, 103, 255)`  | Row 4, center    |
| c11   | `#1F61FF` | `(31, 97, 255)`   | Row 4, right     |
| c12   | `#1359FF` | `(19, 89, 255)`   | Bottom           |

**Logo text color**: `#FCFFFE` / `(252, 255, 254)` — near-white.

### Theme Integration

The 12 gradient colors and logo text color are stored in the `Theme` struct as
`logo_gradient: [Color; 12]` and `logo_text: Color`. They can be overridden in
custom TOML theme files:

```toml
logo-text = "#FFFFFF"
logo-gradient = [
  "#6792FF", "#5C8AFF", "#5284FF", "#497CFF",
  "#5082FF", "#477BFF", "#336EFF", "#2A68FF",
  "#326DFF", "#2867FF", "#1F61FF", "#1359FF"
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

## Website Brand

The marketing site ([agent-harbor.com](https://agent-harbor.com)) uses the full
brand system defined in this document:

- **Layout**: Sticky frosted-glass navbar (`bg-gray-950/80 backdrop-blur-md`)
  with logo + brand name. Full-width hero, feature sections, early-access form,
  and minimal footer.
- **Background**: `gray-950` base with a subtle cyan dot grid overlay at 15%
  opacity.
- **Interactive elements**: Brand cyan buttons with neon glow `box-shadow`,
  hover transitions scaling glow intensity.
- **Form inputs**: `gray-950` background, `gray-700` borders, brand cyan focus
  ring. All inputs use JetBrains Mono.
- **Scrollbars**: Custom thin scrollbars — `gray-700` thumb on `gray-950`
  track, brand cyan on active drag.

Source: `apps/agent-harbor.com/`

## Documentation Site Brand

The docs site (`docs.agent-harbor.com`) follows Agent Harbor branding:

- Uses the Agent Harbor name and logo in the persistent header.
- Color palette is consistent with the TUI/WebUI palette (without requiring
  pixel-perfect matches).
- Supports light and dark themes via the Nextra theme toggle.

See [Docs-Site-PRD.md](Docs-Site-PRD.md) for the full documentation site
specification.
