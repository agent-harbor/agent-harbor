# Authoring Extension Pages

<!-- cspell:ignore themability -->

Read this before you write an extension page: the panel a plugin's
`renderWeb` and `renderTui` draw in Agent Harbor. It says how to build one
from the Extension Page Kit so it looks like the rest of the product and
follows the viewer's theme, in the WebUI and in the TUI. The definitions it
relies on are in [specs/Design-System/UI-Kit.md](../../specs/Design-System/UI-Kit.md)
and [specs/Plugin-Framework.md](../../specs/Plugin-Framework.md#the-frame-protocol);
this guide does not repeat them.

The operator: _"Agent harbor needs a kit for designing extension pages. Both
kits have the same goal. They promote the use of consistent UI controls that
support the existing agent harbor themability"_ (2026-12-16), and _"I never
meant to outlaw the use of JavaScript in extensions"_ (2026-12-17).

## 1. Choose the surface

- **A panel** (`ctx.registerPanel`) when the reader studies something: a
  table to scan, figures to compare, a chart over time. It sits in the
  Analytics screen's grid in the WebUI and its plugin band in the TUI.
- **An inbox item** (`inbox-item`) when the reader must act on one thing: a
  review, an approval, a failed promotion. The host draws it; you write no
  page.
- **A status row widget** (`slot`) when one short fact is enough: a count, a
  state, a link to the panel. The host fits and degrades it.
- A page that only repeats an inbox item or a widget is not needed. Many
  extensions need a panel and an inbox item, not two panels.

## 2. Write the ten-line page

The fragment's root carries `ah-kit`; that one class opts it into the kit.
Use the kit's classes and semantic HTML; write no colour, size or font.

```html
<section class="ah-kit ah-panel">
  <header class="ah-panel-head">
    <h3>Promotions</h3>
    <span class="ah-panel-meta">refreshed 12:04 UTC</span>
    <div class="ah-panel-actions">
      <button type="button" data-ah-action="refresh">Refresh</button>
    </div>
  </header>
  <dl class="ah-kpi-strip">
    <div>
      <dt>Ready</dt>
      <dd class="ah-tone-success">7</dd>
    </div>
  </dl>
  <table class="ah-table">
    <thead>
      <tr>
        <th>Repository</th>
        <th class="num">Behind</th>
        <th>State</th>
      </tr>
    </thead>
    <tbody>
      <tr>
        <td>site</td>
        <td class="num">3</td>
        <td><span class="ah-badge ah-tone-success">ready</span></td>
      </tr>
    </tbody>
  </table>
</section>
```

- **The catalog is the vocabulary.** Storybook's `Design System/UI Kit`
  shows every control and class; `Design System/Extension Page Kit` shows a
  whole panel. A state is a tone class `ah-tone-<state>` (`active`,
  `queued`, `waiting`, `warning`, `error`, `success`, `paused`, `skipped`,
  `neutral`) on a badge, dot, figure or bar part, never a colour you pick.
- **Charts** need no script: `<figure data-ah-chart='{"type":"bar", ...}'>`
  with a `<figcaption>` that says what it shows. The WebUI draws it after
  each frame; a spec it cannot read leaves the caption.
- **Narrow boxes.** A web panel receives no size. `ah-panel` stacks its
  header, figures and splits under 40 characters of its own width; mark a
  column that can go with `ah-hide-narrow`; put a wide table in `ah-scroll-x`.
- **Your own style**, only for what the kit lacks: a `<style>` in the
  fragment that reads `--ah-*` tokens only, so it follows the theme too. Never
  a WebUI token (`--surface-card`) or a colour literal.

## 3. Hold the state in the plugin

- **Interaction is a round trip.** Sorting, expanding a row, switching a tab
  and filtering are buttons with `data-ah-action` (`sort:repo`,
  `expand:site`, `tab:failing`); a field is `data-ah-model`. Your `onEvent`
  handler updates the state in the worker and pushes a new frame; the runtime
  morphs it in, keeping focus and scroll.
- **The kit styles, the plugin decides.** Write the state as ARIA attributes
  and the kit draws it: `aria-sort` on a `th`, `aria-expanded` on a row with
  its `tr.ah-detail`, `aria-selected` in `ah-tabs`, `aria-pressed` on an
  `ah-chip`. The kit never changes them.
- **Script is rare.** The kit's controls, layout, data and charts work from
  markup alone, and the WebUI strips a fragment's own script. Your plugin's
  code runs in the plugin host, as the frame protocol says. Reach for code of
  your own only when an interaction strongly improves the reader's decision
  and markup cannot express it ([UIK-AREQ4](../../specs/Design-System/UI-Kit.md#uik-areq4)),
  and keep it in the plugin, never in the page.

## 4. Draw the TUI twin with `ah-tui-kit`

`renderTui` returns an ANSI frame for the box the TUI reports. Build it from
`ah-tui-kit` (`js-libs/plugin-host/src/tui-kit.ts`), the web kit's vocabulary
for the terminal. A first-party plugin under `js-libs/plugin-host/plugins/`
imports the source module by its relative path (`../../src/tui-kit.ts`), as
the promotion and cloud-fit monitors do; the package export
`@agent-harbor/plugin-host/tui-kit` for plugins outside the repository is
planned with a WebUI dependency repin:

```js
import {
  columns,
  kpis,
  line,
  seg,
  stackedBar,
  themeFromEvent,
} from '@agent-harbor/plugin-host/tui-kit';

const glyphs = themeFromEvent(state.tuiTheme).glyphs; // from the `theme` event
const frame = [
  line([seg('Promotions', 'heading'), seg('  refreshed 12:04 UTC', 'muted')], box.cols, { glyphs }),
  kpis(
    [
      { label: 'ready', value: 7, tone: 'success' },
      { label: 'failing', value: 2, tone: 'error' },
    ],
    box.cols,
    { glyphs },
  ),
  stackedBar(
    [
      { tone: 'success', value: 7 },
      { tone: 'error', value: 2 },
    ],
    box.cols,
    { glyphs },
  ),
  ...columns(rows, [24, { width: 6, align: 'right' }, 12], { glyphs, width: box.cols }),
].join('\r\n');
```

- **Tones, not colours.** The same tone names as the web page. The kit writes
  only the terminal's 16-colour indices and bold, dim and reverse; the TUI
  repaints them in its theme's colours, and drops colour at `color_depth =
"none"`. A colour of your own choosing does not follow the theme.
- **The `theme` event** (`value: { base, depth, glyphs }`) arrives in
  `onEvent`. Keep it and pass `themeFromEvent(value).glyphs` to the helpers,
  so the frame is ASCII when the TUI asks. A plugin that ignores it renders
  in Unicode.
- **Data is text.** The helpers strip control characters from everything
  they place, cut by display width with an ellipsis, and never pass the
  width. Put every name, title and message through them.

## 5. Check it

- **Every theme.** A story that morphs your fragment into `PluginPanelGrid`
  with the real client runtime (`Design System/Extension Page Kit` shows how),
  viewed under the theme toolbar's Neon Cyan, Figma Clean and one more; the
  panel must change with the toolbar, without a reload. Add a narrow-box story.
- **No literal colours.** The first-party plugins' guard (`just test-ui-kit`,
  `first-party-plugins-kit.test.ts`) renders every plugin under
  `js-libs/plugin-host/plugins/` over its story states and fails on any colour
  literal or raw WebUI token in a `<style>` block, a `style` attribute or a
  colour attribute; a new first-party plugin adds its story fixtures to it.
  Keep a plugin of your own clean the same way. The promotion and cloud-fit
  monitors are worked examples: kit controls throughout, and a small style
  block for the layout the kit lacks.
- **The TUI frame.** Unit-test `renderTui` for a narrow and a wide box: no
  line wider than the box, every hostile name stripped (`\u001b`, `\r`).
- **The kit's own checks**: `just test-ui-kit` (no browser) and
  `just test-ui-kit-visual --checks extension,monitors` (Storybook in a
  browser; `monitors` captures the first-party monitors in Neon Cyan and
  Figma Clean and follows a live theme switch).
