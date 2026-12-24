<!-- cspell:words braket configuraton -->

# Agent Harbor Design System

## Purpose

This document is the canonical design system reference for all Agent Harbor products. It defines structural patterns, semantic tokens, typography, spacing, and component conventions that are **theme-agnostic**. Concrete color values live in theme-specific files:

- [Theme-Dark-NeonCyan.md](Theme-Dark-NeonCyan.md) — dark theme (Neon Cyan; the default on a dark OS until 2026-11-25, now Graphite: [Themes.md THM-5a](Themes.md#thm-5-choosing-a-theme))
- [Theme-Light-Figma.md](Theme-Light-Figma.md) — light theme (Figma Clean, the default in a light OS)
- [Themes.md](Themes.md) — every WebUI theme: the nine added ones inspired by
  editor colour schemes (Nocturne/Dracula, Fjord/Nord, Onyx/One Dark, Solar
  Dark and Solar Light/Solarized, Daylight/Primer, and the neutral grey
  Graphite/Dark Modern, Charcoal/New UI Dark, Dusk/Dark Dimmed; MIT, Charcoal
  Apache-2.0; sources in Themes.md), their token
  values, the `data-theme` mechanism, the `ui.theme` setting and the contrast
  rules every theme must pass
- [UI-Kit.md](UI-Kit.md) — ☐ planned, approved 2026-12-17: the kit that gives question forms and
  extension pages these tokens and controls (`--ah-*`), in every theme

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

The operator (2026-11-24): "All in all, the current design feels a bit too
heavy on high-contrast borders. these look particularly bad when they are
close to each other, but not aligned".

**The border rule.**

1. **One boundary per separation.** A region is separated from its
   neighbour by one edge, never by two. Nested or doubled frames are
   removed: a framed card does not sit in a framed panel with its own edge
   a few px away, a rule does not repeat the edge of the field above it, and
   a popover attached to a row shares the row's edge instead of floating
   below it with its own.
2. **Group by fill and space first.** Grouping is shown with tonal fills
   (`bg-surface-elevated`, `bg-surface-hover`, `bg-surface-inset`) and
   spacing; a border is added only where those do not separate.
3. **Strong edges (≥ 3:1) only where the edge is the affordance:**
   inputs, textareas, selects, checkboxes and other focusable fields;
   buttons without a fill (`.btn-secondary`); and popups, menus and modals
   (`.popup-surface`), which also carry the popup shadow.
4. **Cards and panels use the structural hairline or no border.** Cards,
   panels, tables, grouped lists and section rules use `--border-default`
   (`border-bdr`, about 1.2–1.7:1), never the control edge. Chips, tags,
   badges and key caps (`.chip`, `.kbd`) are a fill without an edge. A
   card's state (waiting, failed, proposed) is a chip, not a full-colour
   frame and not a left-edge bar (rule 7). The one segmented control (`.segmented`: the composer's
   GUI/TUI/LLM switch, Advanced Launch "Send to", the Share menu, the Arena
   think levels, the raw-LLM view) reads as a switch with one edge: its
   track is an edgeless fill (12 % of the primary text over the surface it
   sits on, ≥ 1.2:1 against every surface in every theme), and its selected
   segment is a brand-tinted fill with heading text and weight, edged by a
   1 px brand hairline (≥ 3:1 against the track) with a soft shadow. The
   track never has an edge of its own, so no two edges run side by side;
   keyboard focus shows the focus ring.
5. **Close edges align exactly, or one goes.** Two parallel edges within
   12 px of each other share the same coordinate, taken from the same inset
   or gutter token (see [Insets and gutters](#insets-and-gutters)); when they
   cannot, one of them is removed.
6. **A ghost control keeps a ≥ 3:1 indicator.** A control drawn without an
   edge (a ghost button, a borderless select inside a framed field such as
   the launcher's Repository and Branch selects) is identified by its icon
   or chevron and by a fill on hover and keyboard focus
   (`bg-surface-hover`). Every select, native or TomSelect, draws the one
   chevron in `--text-secondary` (a theme token, ≥ 4.5:1 on every surface),
   never a fixed colour.
7. **No left-edge accent bars.** The operator (2026-11-24): "I don't quite
   like the braket-like left border highlight on the Requirements cards in the
   right sidebar. This is very commonly used design techniques by agents
   which is turning into a cliche. Can we avoid it?" (earlier the feature
   catalog's left-edge brackets were removed too,
   [Specialized-Spec-Renderers.md](../Specialized-Spec-Renderers.md)). No card, row,
   callout, toast or selected item carries a coloured bar, rule, stripe or
   inset shadow on its left edge, in any state. The cues are the ones the
   system already has:
   - a state or stage (proposed, waiting, failed, paused, running, a
     question, an error) is the status or stage **chip** (or the status dot
     and word), plus an **icon** where the chip alone is too quiet;
   - an alert or error message is a **tinted fill** (`--status-<state>-bg`)
     with its text in the state's text tone;
   - **selection** is a brand-tinted fill (with heading-coloured text) edged
     all round by the brand: a card's brand border (`SESSION_CARD_SELECTED`),
     a list or table row's 1 px inset brand outline (≥ 3:1); a
     collapsed row holding the selection is a fainter brand tint; a menu
     row's keyboard highlight is the hover fill with a 1 px brand outline;
     keyboard focus is the focus ring. A selected row is never marked by a
     bar;
   - who wrote a message (a role, an author) is told by its label, name or
     avatar in that colour, not a coloured rail.

   Allowed: **neutral structural lines** in the border tokens
   (`--border-default`, `--border-subtle`, `--border-interactive`, the
   feed's `--af-guide` / `--af-edge`): thread and tree guides, the rail of
   nested or expanded content, column dividers and splitters, and the rule
   of a **genuine quote** (a markdown `blockquote` in rendered content, a
   quoted selection or excerpt). Data graphs (the LLM view's thread lanes,
   timelines) are not accents. `webui/app/src/__tests__/no-left-accent-bars.test.ts`
   fails on a coloured left border, an inset left shadow or a thin left
   strip in the app and shared sources.

WCAG 2.2 SC 1.4.11 (non-text contrast) asks 3:1 only for the visual
information needed to _identify_ a component or its state. A container is
not a component; a control whose fill already contrasts with its
surroundings (a filled button, a chip) is identified by that fill. So the
3:1 edge is required on a component's identifying boundary only when nothing
else (its fill contrast) identifies it.

| Token                  | Tailwind                 | Tier                                                                                   | Contrast on its surface   |
| ---------------------- | ------------------------ | -------------------------------------------------------------------------------------- | ------------------------- |
| `--border-default`     | `border-bdr`             | Structural hairline: cards, panels, tables, grouped lists, section rules, row dividers | 1.2–1.7:1                 |
| `--border-subtle`      | `border-bdr-subtle`      | Quieter rule inside a surface (a list's row separators, a popup divider)               | any, below the hairline   |
| `--border-interactive` | `border-bdr-interactive` | Control edge: inputs, selects, checkboxes, unfilled buttons                            | ≥ 3:1                     |
| `--border-popup`       | `border-bdr-popup`       | Popup, menu and modal edge (with `--shadow-popup`)                                     | ≥ 3:1, ≥ the control edge |
| `--border-active`      | `border-bdr-active`      | Focus ring colour (its width is `--focus-ring-width`, [Focus States](#focus-states))   | ≥ 3:1                     |

The shared card surface (`SESSION_CARD_SURFACE`, `border-bdr
bg-surface-elevated`) is the one card look: session, requirement, approval,
settings, portal and admin cards all use it. `webui/app/src/__tests__/theme-contrast.test.ts`
holds every theme to the bands above.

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
- **Small UI**: `text-xs` (12px) — labels, badges, secondary info, and every status-bar shortcut hint of the home, Manager conversation and task-details pages ([TDP-REQ21](../WebUI-Task-Details-Page.md#tdp-req21-the-status-bar-is-one-line-shortcuts-in-three-groups-and-the-inbox))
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
- Border: the structural hairline (`border border-bdr`, via
  `SESSION_CARD_SURFACE`), or none when a fill or the space around it
  already separates it. Never the control edge.
- A card holds controls one level deep at most: a bordered input inside a
  hairline card is fine; a bordered card inside a bordered card is not.
- Shadow: theme-dependent (see theme files); popups only.
- Background: `bg-surface-elevated` (cards), `bg-surface-section` (panels)

### Composers wrap and grow upwards

<a id="ds-composer-grow"></a>

Operator, 2026-12-08: "In all of our UIs, entering a long line should wrap and
make the composer grow upwards". A composer is any box where the user writes
a prompt, a reply or a comment: the WebUI's composers (the home page's draft
card, the task details composer, the question strip's typed answer, the
changes sidebar's selection comment), the TUI's task entry and the Agent
Activity composer, and the launcher window
([Slint-Tier1-Launcher-PRD.md](../Slint-Tier1-Launcher-PRD.md)).

- **Wrap.** A line longer than the box wraps at a word boundary, or inside the
  word when one word is wider than the box. The box never scrolls
  sideways. The wrap is display only: the text that is sent has no newlines
  the user did not type.
- **Grow upwards.** The box is one line tall when empty (the launcher keeps
  its own minimum height) and grows by whole lines as the text wraps or the user adds lines. Its bottom edge, and the
  controls and status line below it, stay where they are. The content above
  gives way: a feed or transcript above shrinks and keeps its newest line
  in view; a launcher window keeps its bottom edge and grows its top.
- **Cap, then scroll.** Growth stops at a cap: in the WebUI 40% of the
  viewport's height, in the TUI half of the terminal's rows, never fewer than
  three lines. Past the cap the box scrolls inside itself and keeps the cursor
  line in view.
- **Shrink back.** Deleting text shrinks the box by the same rule, and sending
  returns it to one line.
- **Motion.** Each step of growth is immediate. The cursor's line must never
  be hidden while the height animates, so there is no height transition,
  whatever `ui.motion` is.
- _Observed by:_ for each composer, a test that types a line three times the
  box's width and checks that the line wraps with no sideways scroll, that
  the box's bottom edge did not move while its top did, and that sending
  shrinks it back. These are WebUI component tests, TUI TestBackend tests
  and a launcher layout test.

### Buttons

- Primary (`.btn-primary`): the brand fill, no separate edge.
- Secondary (`.btn-secondary`): no fill, so the control edge
  (`--border-interactive`, ≥ 3:1) is its affordance.
- Ghost (`.btn-ghost`): no edge, a hover fill; for dense rows and for
  actions inside a framed field. A ghost select (inside the launcher) is
  the same: no edge, the `--text-secondary` chevron, the hover fill on hover
  and focus.
- Danger (`.btn-danger`): the error tone as edge and text.
- Always: `cursor-pointer`, `disabled:opacity-50 disabled:cursor-not-allowed`

### Focus States

The keyboard focus ring is one token, the operator's decision of 2026-11-30
(call-surfaces q5):

| Token                | Value | Where                                                                                             |
| -------------------- | ----- | ------------------------------------------------------------------------------------------------- |
| `--focus-ring-width` | 3 px  | the whole WebUI (`:root`, `webui/app/src/app.css`)                                                |
| `--focus-ring-width` | 6 px  | large-screen mode (WCALL-REQ10): under `[data-display="large"]` (`?display=large` or the setting) |

Its colour is `--border-active` (≥ 3:1 on its surface, unchanged). It shows on
`:focus-visible` only, so a mouse click on a button shows none (a text field
shows it on click too, as the browser treats typing as keyboard use).

- Markup: `focus-ring` (a Tailwind `@utility`): the ring at
  `--focus-ring-width` in `--border-active`, the outline transparent (so
  forced-colours mode still draws one). It composes with `shadow-*` and
  honours `focus-visible:ring-inset` (a control flush against a clipping
  edge) and `focus-visible:ring-offset-N focus-visible:ring-offset-<surface>`.
  - `focus-ring-after`: the same ring on the control's `::after`, for a
    control whose hit area is stretched over its row.
  - `focus-ring-within`: the same ring round a frame whose input holds
    keyboard focus (a search box, a field with its own buttons).
- Component CSS (`.btn`, `.tab`, `.input`, `.segmented-item`, checkboxes,
  selects, the activity feed): `outline: var(--focus-ring-width) solid
var(--border-active)`.
- Never a raw `focus-visible:ring-2`, `focus:ring-1`, `focus-visible:outline-2`
  or a ring colour on focus; a reset (`focus:outline-none`, `ring-0` in a
  pressed state) may stay. `webui/app/src/architecture/focus-ring-utility.test.ts`
  holds the markup and the CSS to this.
- A menu row's keyboard highlight is not the focus ring: the hover fill with
  a 1 px brand outline (see "selection" above).
- Story: `Design System/Focus ring` (a button, an input, a link and a row, at
  3 px and in large-screen mode).

### Scrollbars

- Width: 10px standard, 8px for code blocks
- Colors: use scrollbar semantic tokens

## Insets and gutters

One token per distance, so edges that are close line up exactly (the border
rule, point 5). Tailwind spacing tokens (`@theme` in `webui/app/src/app.css`):

| Token         | Value | Utility examples                  | Used by                                                                                                                        |
| ------------- | ----- | --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `inset-panel` | 8 px  | `p-inset-panel`, `px-inset-panel` | Both sidebars: the top row, the filter box, the tab bar, the lists and card grids; the workspace index's toolbar and card grid |
| `inset-card`  | 10 px | `p-inset-card`                    | Compact cards (requirement, approval, milestone, test cards) and the inner blocks they hold                                    |
| `gutter-page` | 24 px | `px-gutter-page`                  | Full-page routes (settings, arena, leaderboard, portal): heading, tab bar and content                                          |
| `gutter-grid` | 8 px  | `gap-gutter-grid`                 | Every card or chip grid, rows and columns alike; a chip grid uses the card grid's columns                                      |

Bordered controls side by side (a button beside the search box in the top
bar) are 8 px apart or merged into one group. A popup edge settles onto a
nearby parallel edge or 8 px from it (the shared popup helper,
[modals-and-popups.md POP-54](WebUI/modals-and-popups.md)).

A tab bar starts its first tab's underline at the same gutter as the
content under it. A nested block (a diff inside a changed-files panel, a
select above it) uses one inset for both, so their edges coincide; a framed
block inside a card keeps that inset under it too (the diff box sits 12 px
inside the changed-files card on its sides and its bottom), never a second
line a few px under its own. A view in the centre column (the raw-LLM
toolbar and filter) takes the centre's 12 px gutter, the composer's, and a
filter box has no rule of its own a few px under it.

## Motion

The operator (2026-11-25): "The use of animations should be controlled by a
configuraton value everywhere", and "We can also have a knob for animation
speed I guess".

- **One switch.** The personal UI settings `ui.motion` (`system`, the
  default, follows the OS's `prefers-reduced-motion`; `on`; `off`) and
  `ui.motionSpeed` (`slow` ×1.5, `normal` ×1, the default, `fast` ×0.6) live
  with `ui.theme` in the browser's `ui.*` store (`?motion=off` /
  `?motionSpeed=fast` override them for one page) and are chosen in Settings →
  General ([WebUI/settings.md](WebUI/settings.md) SET-51). Like `ui.theme`
  they are account preferences, synced to every device of the account
  ([Themes.md THM-8l](Themes.md#thm-8-the-theme-is-an-account-preference)). The root element
  carries the resolved choice, `data-motion="on|off"`, and the speed's
  factor, `--motion-scale`, applied where the theme is applied (the document
  head's boot script before the first paint, the app's `ThemeProvider`,
  Storybook's preview). Nothing reads `prefers-reduced-motion` itself.
- **Tokens** (webui/app/src/app.css, "Motion Tokens"). Every duration in the
  WebUI's CSS is one of these, or a multiple of `cycle`:

  | Token                     | Normal | Use                                                                    |
  | ------------------------- | ------ | ---------------------------------------------------------------------- |
  | `--motion-duration-fast`  | 120 ms | hover, focus, colour and check feedback; a question row's grow (FB-27) |
  | `--motion-duration-base`  | 200 ms | a panel, row or popup that opens, moves or fades                       |
  | `--motion-duration-slow`  | 300 ms | a bar that fills, a large area that changes                            |
  | `--motion-duration-cycle` | 1 s    | the period unit of a loop (spinner ×1, pulse ×1.4–2)                   |
  | `--motion-ease-standard`  |        | a change in place (`cubic-bezier(0.4, 0, 0.2, 1)`)                     |
  | `--motion-ease-out`       |        | what enters, decelerating                                              |
  | `--motion-ease-in`        |        | what leaves, accelerating                                              |

  Each duration is its base times `--motion-scale`. Tailwind's motion
  utilities read them: `transition` (and `transition-colors` etc.) defaults
  to `fast` with the standard ease, `duration-fast|base|slow` are the tokens,
  `ease-in|out|in-out` the eases, and `animate-spin|ping|pulse|bounce` run on
  `cycle` (webui/app/src/\_\_tests\_\_/motion-tokens.test.ts).

- **The guard** (webui/app/src/\_\_tests\_\_/motion-guard.test.ts) scans
  webui/app/src, webui/shared/src and the Desktop App's renderer windows
  (electron-app/src/renderer; stories excluded) and fails on a
  `'smooth'` scroll outside `lib/motion.ts`, a numeric or arbitrary Tailwind
  duration (`duration-200`, `[animation-duration:3s]`), a raw `ms`/`s` in an
  inline `transition`/`animation` style, and a raw `ms`/`s` in CSS anywhere
  but a `--motion-duration-*` definition or a `0s` in a `[data-motion='off']`
  rule. A longer loop is a multiple of a token
  (`calc(var(--motion-duration-cycle) * 1.4)`), never a new number.

- **Off means off everywhere.** Under `[data-motion='off']` the tokens are
  0, and one rule sets every element's animation and transition to zero
  length, one iteration, no delay, and `scroll-behavior: auto`: an animation
  rests on its last frame (a spinner stands still; a running agent's pulse,
  `.motion-running`, too), and third-party styles stop as well. The speed has
  no effect while motion is off. A popup body's bottom fade (POP-8) is driven
  by its scroll position, not by time, and stays.
- **Script-driven motion** goes through `lib/motion.ts`
  (@agent-harbor/webui-shared): `scrollBehavior()` (`smooth` when on, else
  `auto`) for every `scrollIntoView` / `scrollTo`, `motionDuration(ms)` (×
  the speed, 0 when off) for a timer or a `requestAnimationFrame` tween that
  matches a CSS animation, and `motionEnabled()` / `motionScale()` to skip or
  scale a tween. Each is a Solid signal read, so it is reactive in JSX and
  effects. An inline `transition` style uses the tokens, never a number.
- **Size changes.** A box whose height follows its content (a dialog whose
  details open and close) resizes smoothly instead of jumping:
  `animateHeightChanges(box, content)` in `lib/motion.ts` hears the content's
  new size (a ResizeObserver, after layout and before paint) and animates
  the box's height from the height on screen to its new natural height over
  `--motion-duration-base` (`MOTION_MS.base` × the speed) at
  `--motion-ease-out` (`MOTION_EASE_OUT`; the token test keeps both equal to
  the CSS). The content is laid out at its final size from the first frame,
  and the scroll container's overflow is hidden while the box grows, so
  nothing inside reflows; only the box's edge moves. A change mid-way starts
  from the height on screen, so a second click reverses without a jump.
  Motion off, it is instant. One edge stays put and the other moves: the
  layout decides which (the shared `Modal`'s `animateSize` keeps the top edge
  where the dialog opened and grows downward, moving the top up only when
  the bottom margin stops it). What reads the final geometry (scrolling an
  opened area into view) waits for it with `afterSizeSettles`. Not a
  `max-height` transition. Used by the fleet dialog
  ([Fleet-Summary.md → The dialog](../Fleet-Balance/Fleet-Summary.md#the-dialog));
  the tray popup does the same in its window
  ([Fleet-Popup.md → Window](../Fleet-Balance/Fleet-Popup.md#window)).
- Idle pages still stop their loops after three cycles (PLB-REQ9), and the
  Terminal view stops them at once.
- **Other surfaces.** The Desktop App's onboarding wizard and Health page are
  drawn on the WebUI's tokens and follow `ui.motion` and `ui.motionSpeed` the
  same way: both start the same switch (`lib/motion.ts`; the wizard through
  its `ThemeProvider`), so their root carries `data-motion` and
  `--motion-scale`. They are `file://` pages, whose store is not the WebUI's,
  so each asks the main process (`ui:motion`, electron-app/src/main/ui-motion.ts),
  which reads `ah.ui.motion` and `ah.ui.motionSpeed` from the main window's
  WebUI page; with no WebUI page yet (the first run) the answer is `system`
  and `normal`. The wizard's buttons use the motion tokens; the Health page's
  own stylesheet stops every transition and animation under
  `[data-motion='off']`. Neither reads `prefers-reduced-motion` itself. The
  rule covers every surface, the TUI and the tray popup too (the operator,
  2026-11-25, asked whether "everywhere" includes them: it applies to all
  surfaces). ☐ planned there: the TUI's animations (spinners, scroll
  easing) and the tray popup's (Slint transitions) follow the same
  `ui.motion` / `ui.motionSpeed` values (see
  [Themes.md THM-8j](Themes.md#thm-8-the-theme-is-an-account-preference) for
  the TUI's own settings); owners: the TUI, the Rust/gaps agent; the tray,
  the Slint fleet-popup session.

## Touch targets and safe areas

For phones ([WebUI-PRD.md WUI-PHONE-REQ1](../WebUI-PRD.md#wui-phone-req1-the-shell-on-a-phone)):

| Token                 | Value                                | Used by                                                                                               |
| --------------------- | ------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| `--touch-target`      | 44 px                                | The least hit area of a control on a coarse pointer, applied by one shared utility, never per control |
| `--safe-area-inset-*` | `env(safe-area-inset-*)`, 0 in a tab | The bars, the bottom band and full-screen overlays; a story sets them to show the padding             |

The shared utility grows a control's hit area to `--touch-target` around its
drawn icon on `(pointer: coarse)` only. Each band pads by the insets once, at
its outer edge; panels inside it inherit that and add no inset of their own.
The focus ring keeps its shared 3 px token on touch screens too.

## Responsive Breakpoints

- **Wide** (>=1200px): Multi-column grid layouts
- **Medium** (768-1199px): Single column
- **Mobile** (<768px): Full width, stacked layout

## Accessibility

- Reduced motion: motion is off while `ui.motion` is `system` and the OS asks
  for reduced motion, and always under `off` (see [Motion](#motion))
- High contrast mode: `.high-contrast` class available
- Focus rings: visible on keyboard navigation, hidden on mouse; 3 px,
  6 px in large-screen mode (`--focus-ring-width`, [Focus States](#focus-states))

## Brand Reference

For logo, gradient palette (12 colors), and name usage rules, see [Brand-Style-Guide.md](../Brand-Style-Guide.md).
