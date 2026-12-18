---
title: Agent Harbor UI Kit — Question Kit and Extension Page Kit
status: Approved
last_updated: 2026-12-17
---

<!-- cspell:ignore classless themability oklab cfcc -->

# Agent Harbor UI Kit

☐ Planned: approved 2026-12-17 by the operator (question
q-20261216T151459-f8cfcc, relayed by agy-cloud-mgr; operator-requests ledger
R82). Built: the shared foundation (UIK-M1), the Extension Page Kit with
`ah-tui-kit` and palette parity (UIK-M3), and the first-party monitors on it
(UIK-M4, awaiting the operator's review of the panels). Plan:
[2026-12-16-Shared-UI-Kit.milestones.org](../../milestones/2026-12-16-Shared-UI-Kit.milestones.org).

Two kinds of content are written by someone other than the WebUI's own
developers and shown inside Agent Harbor:

- **Question forms**: the custom content of a feedback request, written by an
  agent and rendered in a sandboxed iframe or by a client without a browser
  engine ([Agent-Feedback.md → The feedback kit](../Agent-Feedback.md#the-feedback-kit-a-stylesheet-and-declarative-helpers)).
- **Extension pages**: the HTML fragments a plugin's `renderWeb` returns for
  its panels and frames, morphed into the WebUI's DOM, and the ANSI frames its
  `renderTui` returns for the TUI
  ([Plugin-Framework.md → The Frame Protocol](../Plugin-Framework.md#the-frame-protocol)).

This spec defines **one UI kit** for both: a shared foundation of tokens and
controls, and two thin layers over it, the **Question Kit** and the
**Extension Page Kit**. It defines no colour of its own: every colour comes from
the active theme's tokens ([Design-System.md](Design-System.md),
[Themes.md](Themes.md)).

## Authoritative requirements

Stated by the operator on 2026-12-16 16:26 EET, relayed by agy-cloud-mgr
(operator-requests ledger R82). Namespace `UIK`. Only the operator changes
these; the design below serves them. Approved, with the design decisions of
[§ Decisions](#decisions), on 2026-12-17 by the operator (relayed by
agy-cloud-mgr).

Operator, verbatim: "BTW, besides the kit of questions, agent harbor needs a kit
for designing extension pages. Both kits have the same goal. They promote the use
of consistent UI controls that support the existing agent harbor themability".

<a id="uik-areq1"></a>

### UIK-AREQ1: Consistent controls are the short path for every author

An agent writing a question form and a developer writing an extension page get
the same controls (buttons, fields, tabs, chips, tables, cards, callouts,
charts) by writing semantic HTML and a small set of documented class names. The
result looks and behaves like the WebUI's own controls, and the author writes
no colour, size or font. _Why:_ hand-copied styles drift from the product and
from each other; the first two extension pages each carry about a hundred lines
of styles that reproduce WebUI components. _Observed:_ a page built only from
the kit's catalog matches the WebUI's controls in the visual catalog for every
theme, and the first-party extension pages carry no colour literal.

<a id="uik-areq2"></a>

### UIK-AREQ2: Kit content follows the active Agent Harbor theme, every theme, live

Content built with the kit takes the theme the viewer has chosen, built-in or
added later, and changes with it when the viewer switches themes, without a
reload and without code in the page. _Why:_ the product's themability is only
real if third-party surfaces follow it; a page fixed to dark or light breaks
the screen it sits on. _Observed:_ switching the theme with a question form and
an extension panel open changes both to the new theme's colours, for every
theme in the registry.

<a id="uik-areq3"></a>

### UIK-AREQ3: The Question Kit and the Extension Page Kit share one foundation

Both kits are layers over one shared definition of tokens and controls, so a
control has one look and one name everywhere, and a fix or a new control reaches
both. _Why:_ the operator states both kits have the same goal; two copies would
diverge. _Observed:_ a control in the shared catalog renders identically, by
pixel comparison, in a question form and in an extension panel under the same
theme.

<a id="uik-areq4"></a>

### UIK-AREQ4: The kit needs no script and keeps the trust boundaries as they are

The kit's controls, layout, data display and charts work from markup alone, so
an author writes script only for interactivity the kit cannot express. The kit
does not forbid script: where a surface already runs an author's script (a
question form in its sandboxed iframe, an extension's code in the plugin host)
it still may. Adopting the kit moves no trust boundary: a question form stays
in its sandbox, extension code runs where the frame protocol runs it, and the
kit's styles never change the WebUI outside the content they are applied to.

Operator, 2026-12-17, verbatim: "Please note that I never meant to outlaw the
use of JavaScript in extensions. FastHTML (the content inside custom question
forms) also allows the use of JavaScript in general, although agents should
rarely use it (only when the use of interactivity in the question form strongly
enhances the expected decision making of the operator)."

_Why:_ markup is quick to write, renders in clients without a browser engine
and cannot misbehave; script stays available for the rare page whose
interactivity strongly improves a decision, and a styling convenience must
not become a way around the frame protocol's trust boundary or the feedback
iframe's sandbox. _Observed:_ every control of the catalog works in a page
with no script of its own; the WebUI's own screens render identically with
and without the kit loaded; a question form with its own script still runs in
its sandbox.

<a id="uik-areq5"></a>

### UIK-AREQ5: Extension pages in the TUI speak the same visual language

An extension's TUI rendering uses the same vocabulary of tones and controls as
its web rendering, and follows the TUI's theme and its colour and glyph
fallbacks the way the TUI's own views do. _Why:_ the same extension appears in
both surfaces; its status colours must mean the same thing and match the
theme around them. _Observed:_ a panel's "success" cell is drawn in the TUI
theme's success colour under each theme, and in no colour under `color_depth =
"none"`.

## Design overview

```text
 theme tokens (webui/app/src/app.css, one block per theme, Themes.md THM-4)
        │  the token bridge: one table, UI_KIT_TOKENS (kit token ← WebUI token)
        ▼
 kit tokens  --ah-*          (the only names kit CSS and author CSS read)
        ▼
 ah-ui-kit.css  ── the shared foundation: classless controls, layout,
        │           data display (§ The shared foundation)
        ├── Question Kit        feedback-kit.css + feedback-client.js
        │                       (submit, required fields, annotations,
        │                        referenced-files sidebar)
        └── Extension Page Kit  extension-kit.css + client-runtime.ts bindings
                                (panel chrome, charts after each morph)
                                + ah-tui-kit for renderTui
```

Two rules hold the layers together:

1. **Kit CSS reads `--ah-*` only.** No rule of the kit names a WebUI token,
   a colour literal or a Tailwind variable. The bridge is the one place where
   kit tokens meet theme tokens.
2. **Each context supplies the `--ah-*` values its own way**
   ([§ How the tokens arrive](#how-the-tokens-arrive)): live `var()`
   references in the WebUI's DOM, a message in the feedback iframe, the
   generated defaults anywhere else.

## The token contract

The kit's tokens are the existing feedback kit tokens, kept by name, plus the
roles the extension pages need. `UI_KIT_TOKENS`
(`webui/shared/src/lib/ui-kit-tokens.ts`) is the table; `FEEDBACK_KIT_TOKENS`
in `feedback-postmessage.ts` becomes a re-export of it. Every row maps to a
token every theme defines (THM-4), so a theme added to the registry gets the
kit with no change here.

### Surfaces and text

| Kit token             | WebUI token          | Role                                             |
| --------------------- | -------------------- | ------------------------------------------------ |
| `--ah-page`           | context (below)      | the content's own background                     |
| `--ah-card`           | `--surface-card`     | a card (`ah-card`)                               |
| `--ah-elevated`       | `--surface-elevated` | the shared card surface (`SESSION_CARD_SURFACE`) |
| `--ah-inset`          | `--surface-inset`    | a well: code, a diff, a nested block             |
| `--ah-input`          | `--surface-input`    | a field's fill                                   |
| `--ah-hover`          | `--surface-hover`    | hover and keyboard-highlight fill                |
| `--ah-popup`          | `--surface-popup`    | a menu or popover the content opens              |
| `--ah-text`           | `--text-primary`     | body text                                        |
| `--ah-text-secondary` | `--text-secondary`   | supporting text, select chevrons                 |
| `--ah-text-muted`     | `--text-muted`       | metadata, timestamps                             |
| `--ah-heading`        | `--text-heading`     | headings and values                              |
| `--ah-inverse`        | `--text-inverse`     | text on the brand fill                           |

`--ah-page` is the surface the content sits on: `--surface-popup` in the
feedback frame (as today), `--surface-card` in an extension panel's box,
`--surface-section` on a full-page extension route.

### Edges, focus and brand

| Kit token            | WebUI token              | Role (Design-System.md → Borders)                     |
| -------------------- | ------------------------ | ----------------------------------------------------- |
| `--ah-border`        | `--border-interactive`   | control edge, ≥ 3:1 (name kept from the feedback kit) |
| `--ah-border-subtle` | `--border-default`       | structural hairline: cards, tables, rules             |
| `--ah-border-quiet`  | `--border-subtle`        | row separators inside a surface                       |
| `--ah-border-popup`  | `--border-popup`         | popup edge                                            |
| `--ah-focus`         | `--border-active`        | focus ring colour                                     |
| `--ah-focus-width`   | `--focus-ring-width`     | 3 px, 6 px in large-screen mode                       |
| `--ah-brand`         | `--brand-primary`        | links, selection edge                                 |
| `--ah-brand-hover`   | `--brand-hover`          |                                                       |
| `--ah-brand-light`   | `--brand-light`          | selection fill                                        |
| `--ah-action`        | `--action-primary`       | the main action's fill                                |
| `--ah-action-hover`  | `--action-primary-hover` |                                                       |
| `--ah-action-text`   | `--action-primary-text`  |                                                       |

### Tones

One tone per status of Design-System.md → Status, so a kit badge and a WebUI
status chip with the same state are the same colour:

| Kit token                | WebUI token                   |
| ------------------------ | ----------------------------- |
| `--ah-tone-<state>`      | `--status-<state>` (dot, bar) |
| `--ah-tone-<state>-text` | `--status-<state>-text`       |

`<state>` is each of `active`, `queued`, `waiting`, `warning`, `error`,
`success`, `paused`, `skipped`, `neutral`. The tint of a badge or a tinted
callout is derived in the kit, `color-mix(in oklab, var(--ah-tone-<state>)
var(--ah-tint), transparent)`, so it needs no bridge row. `--ah-tint` is a kit
constant, 9 %: the strongest share at which every tone's word keeps 4.5:1 on
its tint over every kit surface in every theme. The WebUI's status chips
use the same share (`--status-tint`, [Themes.md THM-6](Themes.md#thm-6-contrast-rules-every-theme)).

The tones replace the feedback kit's four status tokens, with no aliases
(operator decision, [§ Decisions](#decisions)): `--ah-success` becomes
`--ah-tone-success`, `--ah-error` `--ah-tone-error`, `--ah-warning`
`--ah-tone-waiting` and `--ah-active` `--ah-tone-warning`. The callout
modifiers `ah-warning`, `ah-danger` and `ah-success` become `ah-tone-<state>`
the same way. The kit, its reference, its templates and the bridge are renamed
together ([§ Compatibility](#compatibility)).

### Charts, type, space and motion

| Kit token                                         | Source                                             |
| ------------------------------------------------- | -------------------------------------------------- |
| `--ah-chart-1` … `--ah-chart-6`                   | brand and lanes, as today (`--lane-8`, `-7`, …)    |
| `--ah-chart-grid`, `--ah-chart-axis`              | `--border-default`, `--text-muted`                 |
| `--ah-font`, `--ah-font-mono`                     | `--font-manrope`, `--font-jetbrains-mono`          |
| `--ah-text-xs`, `-sm`, `-lg`, `-xl`, `-2xl`       | Tailwind's `--text-*` scale: 12, 14, 18, 20, 24 px |
| `--ah-radius-sm`, `--ah-radius`, `--ah-radius-lg` | 4, 8, 12 px (`rounded`, `-lg`, `-xl`)              |
| `--ah-gap`, `--ah-inset-card`, `--ah-gutter`      | 12 px, `inset-card` 10 px, `gutter-grid` 8 px      |
| `--ah-motion-fast`, `-base`, `-slow`              | `--motion-duration-*` (zero when motion is off)    |

The type, space and radius values are not theme-dependent; the bridge still
reads them from the WebUI where it can, so a large-screen or density change
reaches the kit.

## How the tokens arrive

| Context                                     | How `--ah-*` is set                                                                                      | Live theme switch                      |
| ------------------------------------------- | -------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| Extension page in the WebUI (panel, frame)  | the bridge rule `.ah-kit { --ah-text: var(--text-primary); … }`, generated from `UI_KIT_TOKENS`          | automatic: `var()` resolves at the box |
| Storybook (both kits' stories, the catalog) | the same bridge rule; the theme toolbar sets `data-theme` as it does today                               | automatic                              |
| Question form in the WebUI's iframe         | `ah.feedback.init`'s `tokens` (today), and **`ah.feedback.theme`** on every change (new)                 | the parent posts the new tokens        |
| Question form or page with no host          | the generated defaults: the Dark (Neon Cyan) and Light (Figma Clean) values under `prefers-color-scheme` | follows the OS                         |
| Another host (a native or fleet client)     | the host sets the `--ah-*` tokens itself, or maps them to its own controls (portable subset)             | the host's choice                      |

- **The bridge rule** sits on the kit root (`.ah-kit`, below). Because it is
  made of `var()` references, a theme switch, a subtree theme (the theme
  picker's previews, THM-4) and large-screen mode reach the kit with no
  script. The theme's raw tokens follow a subtree theme; the Tailwind
  `--color-*` utilities do not, which is why the bridge names raw tokens only.
- **`ah.feedback.theme`** is a new parent → iframe message with the theme part
  of `init`'s payload, `{ theme, themeId?, tokens? }`
  ([Agent-Feedback.md → Parent → iframe messages](../Agent-Feedback.md#parent--iframe-messages)).
  The parent sends it whenever its theme changes while the frame is open;
  `feedback-client.js` applies it as it applies `init`. A page that ignores it
  keeps the theme it was opened with, as today.
- **The generated defaults** replace the hand-copied values in
  `feedback-kit.css`. A build step resolves `UI_KIT_TOKENS` against app.css's
  dark (`:root`) and light (`:root.light`) blocks and writes them, so the
  defaults cannot drift from the themes. (They have drifted today:
  `--ah-border` is `#56688f` in the kit and `--border-interactive` is
  `#5f73a0` in app.css.)
- **Custom themes.** A theme is a set of token values (THM-4). Any theme that
  sets the WebUI's tokens, built-in or added later, reaches both kits through
  the bridge with no change to the kit.

## The shared foundation: `ah-ui-kit.css`

One source stylesheet, `assets/ui-kit/ah-ui-kit.css`, built twice:

- **Document build** (`ah-ui-kit.css`): selectors as written, for a document
  the kit owns (a question form, a standalone page). Element defaults apply to
  the whole document.
- **Scoped build** (`ah-ui-kit.scoped.css`): every rule inside
  `@layer ah-kit`, every selector under `:where(.ah-kit)`, for the WebUI's DOM
  and Storybook. The layer makes any style of the WebUI or of the page win
  over the kit; `:where()` adds no specificity; and nothing outside an
  `.ah-kit` element matches, so the WebUI's own screens are unchanged (UIK-AREQ4).

The foundation follows the system's rules, so content built with it inherits
them: the border rule (one boundary per separation; hairline cards; the
control edge only on controls; no left-edge accent bars), the focus ring token,
the motion tokens and `[data-motion='off']`, and the touch target on coarse
pointers ([Design-System.md](Design-System.md)).

### Classless controls

Styled by element, with no class: text, headings `h1`–`h4`, links, `hr`,
`code`, `pre`, `kbd`, `blockquote`, `figure`/`figcaption`, `table`, `fieldset`
and `legend`, `label`, `input` (text, number, search, email, url, date, range,
checkbox, radio), `select`, `textarea`, `button`, `details`/`summary`,
`progress` and `meter`. A plain `button` is the secondary button.

### Classes

Every class has the `ah-` prefix. A tone is the class `ah-tone-<state>` on
the element it colours (nine states, [§ Tones](#tones)).

| Class                                             | What it is                                                                                                     |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| `ah-stack`, `ah-row`, `ah-grid`                   | vertical stack, wrapping row (`ah-grow` fills), auto-fit card grid (`gutter-grid` gap) — from the feedback kit |
| `ah-split`                                        | two columns, main and side, collapsing to one under a container width of 40 ch                                 |
| `ah-card`, `ah-compare`, `ah-callout`             | as the feedback kit defines them; a callout's tone is a tinted fill, never an edge bar                         |
| `ah-toolbar`                                      | one row of controls and filters, 8 px apart, wrapping                                                          |
| `ah-tabs`                                         | a tab row: `role="tablist"` with buttons carrying `aria-selected`; the underline starts at the content gutter  |
| `ah-segmented`                                    | the one segmented control (Design-System.md, border rule point 4)                                              |
| `ah-chip`                                         | a filter or tag; `aria-pressed="true"` is selected (brand fill and edge); a fill, no edge                      |
| `ah-badge` + `ah-tone-<state>`                    | a status word on its tone's tint, as the WebUI's status chip                                                   |
| `ah-dot` + `ah-tone-<state>`                      | a status dot                                                                                                   |
| `ah-table`                                        | data table: sticky header, hairline rows, `th.num`/`td.num` right-aligned tabular figures                      |
| `ah-table` `th[aria-sort]`                        | a sortable header: a `button` inside it; the arrow drawn from `aria-sort` (`ascending`, `descending`)          |
| `ah-table` `tr[aria-expanded]` + `tr.ah-detail`   | an expandable row and its detail row, the toggle a `button` in the first cell                                  |
| `ah-scroll-x`                                     | a sideways scroll box for a wide table, the first column pinned                                                |
| `ah-kpi-strip`                                    | a `dl` of headline figures: `dt` label, `dd` value, optional `ah-tone-*`                                       |
| `ah-stacked-bar`                                  | a proportional bar of `span.ah-tone-<state>` parts sized by `style="flex-grow: N"`, with an `aria-label`       |
| `ah-empty`                                        | an empty or loading state: a short sentence and an optional action                                             |
| `ah-btn-primary`, `ah-btn-ghost`, `ah-btn-danger` | button variants (Design-System.md → Buttons); they replace `button.ah-primary` and `button.ah-danger`          |
| `ah-muted`, `ah-mono`, `ah-nowrap`                | text helpers                                                                                                   |
| `figure[data-ah-chart]`                           | a declarative chart, the spec of `AhFeedback.chart`; drawn by the kit's chart module in both kits              |

**Behaviour is the host's, not the kit's.** The kit styles states it reads from
ARIA attributes (`aria-selected`, `aria-pressed`, `aria-sort`,
`aria-expanded`); it does not change them. In an extension page the plugin
holds the state and re-renders (sorting, expanding, switching tabs are
`data-ah-action` round trips, as today). In a question form a native element
carries it (`details` for an expandable block, radios for tabs), so the form
stays inside the portable subset.

### The portable subset

The portable subset ([Agent-Feedback.md](../Agent-Feedback.md#the-portable-subset-forms-that-render-without-a-browser))
admits the kit's classes and tokens. The classes added here join its allowlist
(`feedback-portable-subset.json`), together with `aria-selected`,
`aria-pressed`, `aria-sort`, `aria-expanded`, `aria-label` and `role`, so that
a native client can map every kit control to one of its own.
✓ Implemented (UIK-M2): the allowlist is generated from
`FEEDBACK_PORTABLE_SUBSET` (`webui/shared/src/lib/feedback-portable-subset.ts`),
which also holds the validator.

## The Question Kit

✓ Implemented (UIK-M2, 2026-12-17): the question layer's source is
`assets/feedback-kit/question-layer.css`; `just ui-kit-build` writes
`feedback-kit.css` and inlines the chart module into `feedback-client.js`
(the page has one URL and no module loader).

`feedback-kit.css` is the document build of the foundation followed by the
question layer, served at the same URL as today (`GET /api/v1/feedback-kit.css`),
so existing forms keep their one `<link>`. The question layer holds only what
is particular to a feedback request:

- the submit row (`ah-actions`, `ah-start`) and `[data-ah-title]` hiding when
  hosted;
- the diff block (`ah-diff`) and the annotation affordances
  ([Agent-Feedback.md → Annotations](../Agent-Feedback.md#annotations));
- `a.ah-file-ref` and the referenced-files sidebar
  ([Agent-Feedback.md → Referenced files](../Agent-Feedback.md#referenced-files)).

`feedback-client.js` keeps its declarative fields, `data-ah-submit`,
`data-ah-required`, the automatic resize and `AhFeedback.chart`, and gains the
handler for `ah.feedback.theme`. Its chart code moves to the shared chart module
(`assets/ui-kit/ah-chart.js`), which both kits use. `feedback-kit.md` becomes
the question layer's reference and links the foundation's catalog.

## The Extension Page Kit

The WebUI loads `ah-ui-kit.scoped.css` and `extension-kit.css` once, with its
own styles. Nothing is injected per frame and nothing is fetched by the plugin.

- **Opting in.** A plugin's fragment puts the class `ah-kit` on its root
  element. The bridge rule and the kit's styles apply inside it only. A
  fragment without it renders exactly as today, so existing plugins are
  unaffected until they migrate. The contribution box itself carries no kit
  styles.
- **`extension-kit.css`** holds what is particular to an extension page, all
  under `.ah-kit`. Its source (`assets/ui-kit/extension-kit.css`) is built
  like the foundation's into `@layer ah-kit` under `:where(.ah-kit)`
  (`assets/ui-kit/built/extension-kit.css`), reads `--ah-*` only and is held
  to the same guards:
  - `ah-panel`: the Analytics tile surface (the card surface, the quiet
    hairline, the large radius, a 16 px inset), with its header row
    (`ah-panel-head`: the title `h2`–`h4`, `ah-panel-meta` such as
    "refreshed 12:04", `ah-panel-actions` at the end) and `ah-panel-section`
    for the parts after the first, ruled by a quiet line, not a second card;
  - the narrow-box layout through a container query on the panel (a web
    panel receives no size, [Plugin-Framework.md → Box size](../Plugin-Framework.md#box-size)):
    under 40 ch of panel width the header, `ah-split` and `ah-toolbar` stack,
    `ah-kpi-strip` takes two columns, and `ah-hide-narrow` hides what can go.
- **Runtime bindings** (`js-libs/plugin-host/src/client-runtime.ts`, host code):
  - `data-ah-action` and `data-ah-model`, unchanged;
  - after each morph, the runtime draws every `figure[data-ah-chart]` in the
    box with the shared chart module. The spec is parsed as JSON with a size
    cap and drawn with DOM calls, never by inserting plugin strings as markup.
    A chart that fails to parse is left as its `figcaption`.
- **Script and the trust boundary** (UIK-AREQ4). Everything the kit offers
  works from markup and declarative bindings. The kit changes nothing about
  where an extension's script runs: its code runs in the plugin host, as the
  frame protocol says, and the stylesheets and the chart module are the
  WebUI's own code. A plugin's own `<style>`
  block remains allowed for what the kit lacks; it should read `--ah-*` tokens
  only, so it follows the theme the same way.
- **Storybook.** The preview loads the scoped build. The visual catalog story,
  `Design System/UI Kit`, shows every control and class of the foundation and
  of both layers, once in an extension panel's box and once in a feedback
  frame, under every theme of the registry. Plugin stories keep mounting
  frames in `PluginPanelGrid`, so they show what the Analytics screen shows.

### `ah-tui-kit`: the TUI side

`renderTui` keeps emitting an ANSI frame (the frame protocol is unchanged).
`ah-tui-kit` (`js-libs/plugin-host/src/tui-kit.ts`, exported to plugins as
`@agent-harbor/plugin-host/tui-kit`) replaces the helpers each plugin copies
today (the tone-to-SGR table, the segment writer, control-character
stripping, width-aware truncation):

- **Tones** are the web kit's: the nine states plus `text`, `muted`, `heading`
  and `accent`, a superset of the slot widget's theme roles
  (`SlotForm.style`).
- **Output** is the 16-colour SGR indices of TCT-AREQ2's role mapping
  ([TUI-Color-Theme.md → TCT-AREQ2](../TUI-Color-Theme.md))
  plus bold, dim and reverse, never a colour of the plugin's choosing. A
  state the TUI has no colour role for takes the nearest role and an
  attribute:

  | Tone                                   | SGR                       | TUI role (TCT-AREQ2) |
  | -------------------------------------- | ------------------------- | -------------------- |
  | `error`                                | 31                        | `error`              |
  | `success`, `accent`                    | 32                        | `success`, `accent`  |
  | `warning`                              | 33                        | `warning`            |
  | `waiting`                              | 33, bold                  | `warning`            |
  | `active`                               | 34                        | `primary`            |
  | `queued`, `paused`, `skipped`, `muted` | 2 (dim)                   | `muted`              |
  | `text`, `neutral`                      | none (default foreground) | `text`               |
  | `heading`                              | 1 (bold)                  | `text`               |

- **Helpers**: `seg(text, tone, attrs?)`, `line(segments, width)` (display-width
  aware by grapheme cluster, ellipsis), `columns(rows, widths)` (a width or
  `{ width, align }` per column), `stackedBar(parts, width)` (largest-remainder
  shares; parts filled with the glyph set's fills in turn, so they differ by
  shape where colour is dropped), `kpis(items, width)` (items that do not fit
  are left out whole), and the glyph sets (`unicode`, `ascii`) with
  `themeFromEvent(value)` reading the `theme` event. Every text is stripped of
  control characters (C0, C1, DEL, the bidirectional controls and the line
  separators) when it is placed, and each styled segment ends with a reset.

**Palette parity.** The TUI's compositor maps the 16 indices of a plugin's frame
to its theme's roles, by the same table read the other way: under a
`truecolor` or `256` rung (TCT-AREQ3) index 2 is drawn in the theme's success
colour, under `16` the terminal's palette draws it, and under `none` the colour
is dropped and the attributes stay (TCT-AREQ4). The TUI tells the plugin its
rung and glyph set with the existing `theme` contribution event,
`value: { base, depth, glyphs }`, so the kit picks ASCII glyphs when asked. A
plugin that ignores the event still renders, in Unicode.

The table is TCT-AREQ2's mapping read the other way, dark or light by the
theme's base (an RGB theme whose page colour's luminance is above one half is
light). A bright index (9-14) takes its normal one's role; the two indices
TCT-AREQ2 gives no TUI role take the nearest status role:

| Index              | Dark theme                                  | Light theme                                 |
| ------------------ | ------------------------------------------- | ------------------------------------------- |
| 0 black            | `surface`                                   | `text`                                      |
| 1, 9 red           | `error`                                     | `error`                                     |
| 2, 10 green        | `success`                                   | `success`                                   |
| 3, 11 yellow       | `warning`                                   | `warning`                                   |
| 4, 12 blue         | `primary`                                   | `primary`                                   |
| 5, 13 magenta      | `warning`                                   | `warning`                                   |
| 6, 14 cyan         | `primary`                                   | `primary`                                   |
| 7 white            | `text`                                      | `surface`                                   |
| 8 bright black     | `muted` (foreground), `surface_raised` (bg) | `muted` (foreground), `surface_raised` (bg) |
| 15 bright white    | `text`                                      | `surface_raised`                            |
| default foreground | `text`                                      | `text`                                      |

At `256` each of these colours, and any RGB colour of the frame, is reduced to
the nearest index of the xterm cube or grey ramp (16-255, never the 16 system
colours, which the terminal may redefine). At `none` the box's background
is dropped too. Until the fallback ladder of TCT-AREQ4 is detected in
`ah-tui`, the rung is `16` under a `terminal` theme and `truecolor` otherwise,
and the glyph set is `unicode`; both are decided in one place
(`crates/ah-tui/src/view/plugin_panel.rs`), where the ladder plugs in. The TUI
sends the `theme` event to each panel after its first frame, again when the
theme changes, and again on a new connection to the host.

## Authoring guide

`ah-lib/guides/Authoring-Extension-Pages.md` is to extension pages what
[Authoring-Questions-For-Operators.md](../../ah-lib/guides/Authoring-Questions-For-Operators.md)
is to questions: short, read before writing a page, with the definitions left
here. It discloses in steps:

1. When an extension page is the right surface (and when an inbox item or a
   status-row widget is enough).
2. The ten-line page: `<section class="ah-kit ah-panel">`, a header, an
   `ah-kpi-strip`, an `ah-table`; no style.
3. State and interaction: sort, expand, tabs and filters as `data-ah-action`
   round trips; what the kit styles and what the plugin holds. Script only
   for the rare interaction markup cannot express (UIK-AREQ4).
4. The TUI twin with `ah-tui-kit`.
5. Checking it: the plugin's story under every theme, and the guard below.

## Guards

- **Bridge completeness.** Every `UI_KIT_TOKENS` row names a token that every
  theme of the registry resolves (`themes.ts`), and every `--ah-*` the kit's
  CSS reads has a row.
- **No drift.** The generated defaults equal the dark and light blocks of
  app.css resolved through the bridge.
- **No leak.** WebUI stories render pixel-identically with and without the
  scoped build loaded.
- **Kit reads kit tokens.** The kit's CSS names no WebUI token and no colour
  literal outside the generated defaults.
- **First-party pages use the kit.** A first-party plugin's `renderWeb` output
  (`js-libs/plugin-host/plugins/`) carries no colour literal and no raw WebUI
  token; its `<style>` block, if any, reads `--ah-*` only. ✓ Implemented
  (UIK-M4): `webui/app/src/__tests__/first-party-plugins-kit.test.ts` renders
  every plugin over its story states and scans each `<style>` block, `style`
  attribute and colour attribute with the kit's own checker.
- **Contrast.** The pairs the kit draws (a tone's text on its tint, the action
  text on the action fill, the control edge on the input fill) meet THM-6 in
  every theme; most follow from THM-6 already, and the derived tints are
  checked.

## Compatibility

- Question forms keep the URL, the layout class names and the `init` payload.
  The status tokens, the callout modifiers and the button classes are renamed
  with no aliases (operator decision, [§ Decisions](#decisions)). The kit's
  templates, `feedback-kit.md`, the authoring guides and the bridge are renamed
  in the same change. A stored form that uses an old name still renders and
  submits; that element falls back to the kit's neutral colours.
- Script stays allowed in question forms: rarely, only when the interactivity
  strongly improves the operator's decision (UIK-AREQ4). Inline and
  content-directory script is inside the portable subset; a script from an
  external URL makes the form `portable: false`
  ([Agent-Feedback.md AFB-AREQ6](../Agent-Feedback.md)).
- Existing extension pages keep working unchanged until they add `ah-kit`.
- A host that sends no `ah.feedback.theme` leaves a form on the theme it opened
  with, as today.

## Decisions

The operator's decisions of 2026-12-17 (question q-20261216T151459-f8cfcc,
relayed by agy-cloud-mgr), applied above:

| Question                         | Decision                                                                                                                      |
| -------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| How an extension page opts in    | The class `ah-kit` on the fragment's root element ([§ The Extension Page Kit](#the-extension-page-kit))                       |
| How TUI colours follow the theme | The compositor maps the 16 ANSI colour indices of a plugin frame to the theme ([§ ah-tui-kit](#ah-tui-kit-the-tui-side))      |
| How the kit's CSS is scoped      | A build-time `:where(.ah-kit)` prefix inside `@layer ah-kit` ([§ The shared foundation](#the-shared-foundation-ah-ui-kitcss)) |
| The misnamed legacy tokens       | Renamed cleanly, no deprecated aliases ([§ Tones](#tones))                                                                    |
| Sort, expand and tabs            | The plugin holds the state and re-renders ([§ Classes](#classes))                                                             |

## Cross-references

- [Design-System.md](Design-System.md) — tokens, the border rule, focus, motion.
- [Themes.md](Themes.md) — the theme mechanism (THM-4), contrast (THM-6).
- [Agent-Feedback.md](../Agent-Feedback.md) — the feedback kit, the iframe
  protocol, the portable subset, referenced files.
- [Plugin-Framework.md](../Plugin-Framework.md) — the frame protocol, the
  client runtime, box size.
- [Extensions.md](../Extensions.md) — how an extension packages its plugin.
- [TUI-Color-Theme.md](../TUI-Color-Theme.md) — the TUI's themes and
  fallback ladder.
