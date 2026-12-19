<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# The feedback kit

You are writing the content directory of a feedback request: an `index.html`
the WebUI shows in a sandboxed iframe (a `custom_form`), or pages and images a
structured request attaches. This page is the whole reference. The kit is
optional; plain HTML with hand-written `postMessage` still works
(specs/Agent-Feedback.md, "Iframe rendering and the postMessage protocol").

## Start from a template

Copy the nearest one into your content directory and edit it:

| Template               | For                                                           | Portable |
| ---------------------- | ------------------------------------------------------------- | -------- |
| `portable-decision`    | a choice from numbers, a chart and a table: markup only       | yes      |
| `chart-with-control`   | a number picked while seeing its effect (slider + live chart) | yes      |
| `compare-designs`      | two or three designs side by side, pick one, say why          | no       |
| `confirm-diff-diagram` | yes/no on a change: a diff, a diagram, a risk, conditions     | no       |
| `notice-video`         | something to see, not decide: a video and an acknowledgment   | yes      |

They live in `assets/feedback-kit/templates/` of the Agent Harbor checkout.
Start from `portable-decision` unless the question needs a video
(`notice-video`), a control that redraws as it moves (`chart-with-control`),
or a live preview of nested pages: the first two stay portable; nested pages
use `iframe`, which the portable subset (below) leaves out.

## The page

```html
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <link rel="stylesheet" href="/api/v1/feedback-kit.css" />
    <script src="/api/v1/feedback-client.js"></script>
  </head>
  <body>
    <form class="ah-stack">
      <h2 data-ah-title>How many replicas?</h2>
      <label
        >Replicas <input name="replicas" type="number" min="1" value="3" data-ah-required
      /></label>
      <label><input type="checkbox" name="autoscale" /> Autoscale</label>
      <div class="ah-actions">
        <button type="button" data-ah-cancel>Not now</button>
        <button type="submit" data-ah-submit>Apply</button>
      </div>
    </form>
  </body>
</html>
```

Submitting sends `{"replicas": 3, "autoscale": false}`. No script needed.

The WebUI shows your question as the form's title, so a heading that only
restates it carries `data-ah-title`: it shows when the page is opened on its
own and hides inside the WebUI. Keep the submit row (`ah-actions`) last: it
sticks to the frame's bottom edge when the page is taller than the space the
WebUI gives it.

Rules of the sandbox: no CDN, no external fetch, no form navigation. Anything
you load (images, video, a library) goes inside the content directory and is
referenced by a relative path. Inline `<style>` and `<script>` work, but see
[Script](#script-rarely) and [Portable forms](#portable-forms).

## Styles: `feedback-kit.css`

The stylesheet is the Agent Harbor UI kit (specs/Design-System/UI-Kit.md):
the shared foundation, the same controls extension pages use, plus a few
classes for questions. Write plain semantic HTML; it looks like the WebUI in
every theme and follows a theme switch while the form is open. The whole
foundation, every control and class, is shown in the catalog: Storybook story
`Design System/UI Kit` (UI-Kit.md § Classes lists them).

Styled without classes: headings, `p`, `small`, `a`, `code`, `kbd`, `pre`,
`blockquote`, `table` (`td.num` right-aligns numbers), `dl`, `details`,
`fieldset`/`legend`, `label`, every `input`, `select`, `textarea`, `output`,
`progress`, `meter`, `button` (a plain one is secondary), `img`, `video`,
`iframe`, `figure`/`figcaption`.

| Class                                          | Does                                                                                 |
| ---------------------------------------------- | ------------------------------------------------------------------------------------ |
| `ah-stack`                                     | children one under the other, evenly spaced                                          |
| `ah-row`                                       | children side by side, wrapping; `ah-grow` on a child stretches it                   |
| `ah-grid`                                      | cards in as many columns as fit (`style="--ah-grid-min: 160px"`)                     |
| `ah-split`                                     | main and side columns, one column when narrow                                        |
| `ah-card`                                      | a bordered panel; on a `<label>` around a radio, a selectable card                   |
| `ah-compare`                                   | 2–3 candidates side by side at equal scale (stacks on narrow screens)                |
| `ah-callout`                                   | a highlighted note (brand tint); with a tone class, that tone's tint                 |
| `ah-tone-<state>`                              | a tone: `success`, `error`, `warning`, `waiting`, `active`, `queued`, `paused`, …    |
| `ah-badge`, `ah-dot`                           | a status word or dot, in the tone class it carries                                   |
| `ah-kpi-strip`                                 | headline numbers: `<dl class="ah-kpi-strip"><div><dt>label</dt><dd>value</dd></div>` |
| `ah-stacked-bar`                               | a proportional bar of `<span class="ah-tone-…" style="flex-grow: N">`, `aria-label`  |
| `ah-table`, `ah-scroll-x`                      | a data table (sticky header, hairline rows); a sideways scroll box for a wide one    |
| `ah-btn-primary`                               | a primary button (a `data-ah-submit` button is primary unless `data-ah-secondary`)   |
| `ah-btn-danger`, `ah-btn-ghost`                | a destructive button; a button with no edge                                          |
| `ah-actions`                                   | the submit row, buttons at the end (`ah-start` on one pushes it left)                |
| `ah-muted`, `ah-mono`                          | secondary text; monospace                                                            |
| `ah-diff`                                      | on `<pre>`: one `<span class="file\|hunk\|add\|del">` per diff line                  |
| `ah-file-ref`, `ah-file-sidebar`               | a link to a packaged file (`href="files/…"`); a list of them beside the form         |
| `ah-toolbar`, `ah-tabs`, `ah-chip`, `ah-empty` | shown in the catalog; in a form, prefer radios and `details` (they need no script)   |

Kit 2 renamed the status colours, callout modifiers and button classes of
kit 1 to the tone and `ah-btn-` classes above, with no aliases: a stored form
that still uses an old name renders and submits, in the kit's neutral colours.

Colours, if you need them in your own CSS: `var(--ah-text)`,
`--ah-text-secondary`, `--ah-text-muted`, `--ah-heading`, `--ah-page`,
`--ah-card`, `--ah-border`, `--ah-border-subtle`, `--ah-brand`, `--ah-action`
(the main button), `--ah-tone-<state>` and `--ah-tone-<state>-text` (a tone's
fill and its words), `--ah-chart-1` … `--ah-chart-6`. Never hard-code a
colour: it breaks a theme.

## Fields: `feedback-client.js`

Every `input`, `select` and `textarea` with a `name` is collected. Values are
typed by the control:

| Control                                      | Value                        |
| -------------------------------------------- | ---------------------------- |
| `type=number`, `type=range`                  | a number (`null` when empty) |
| one checkbox with that name                  | `true` / `false`             |
| several checkboxes with one name             | the checked values, an array |
| radios                                       | the checked value, or `null` |
| `<select multiple>`, any other repeated name | an array                     |
| anything else                                | the string                   |

`data-ah-type="number|boolean|json|string"` on a control overrides its type.

- `<button data-ah-submit>` submits the values. If the button has a `name`,
  its `value` is added (typed too), so two buttons can answer yes and no:
  `<button name="approved" value="false" data-ah-type="boolean" data-ah-submit data-ah-secondary>`.
- `<button data-ah-cancel>` closes the form without answering.
- `data-ah-required` on a field, or on a `fieldset` (each named field inside),
  keeps the submit buttons disabled until it is filled.
- The frame's height follows your page by itself.

## Script, rarely

The kit needs no script: fields, required fields, submit, layout and charts
all work from markup. Write script only when interactivity strongly improves
the operator's decision, such as a chart that redraws as a slider moves. A
form's own script runs in the surface's sandbox. An inline script, or one
whose `src` is a file of the content directory, keeps the form portable; a
script from another origin (`https://…`, `//…`) does not (below).

```js
AhFeedback.values(); // what data-ah-submit would send
AhFeedback.submit(response); // send any JSON yourself
AhFeedback.cancel();
AhFeedback.onInit(ctx => {}); // ctx.theme ('dark'|'light'), ctx.themeId, ctx.tokens, ctx.locale, ctx.taskId
AhFeedback.onTheme(theme => {}); // the WebUI's theme changed: {theme, themeId, tokens}, already applied
AhFeedback.chart(el, spec); // returns {update(spec)}
```

## Charts

With no script, declare it: the kit draws it in its palette, in every theme.

```html
<figure
  data-ah-chart='{"type": "bar", "x": ["q1", "q2"], "series": [{"name": "reads", "values": [12, 30]}]}'
>
  <figcaption>Reads by quarter.</figcaption>
</figure>
```

The spec is JSON (at most 64 KiB, 24 series, 5000 points); a series may
take a tone instead of the palette's next colour (`"tone": "success"`). A
spec that does not parse leaves the caption.

With script, `AhFeedback.chart(el, spec)` draws the same spec into `el` (an
empty `<div>`) and redraws it on `update`:

```js
// <div id="plot"></div>
// <input id="memory" name="memory" type="range" min="256" max="2048" step="256" value="1024" />
const slider = document.getElementById('memory');
const spec = {
  type: 'line', // 'line' | 'bar' | 'scatter'
  x: [256, 512, 1024, 2048], // numbers: drawn to scale; strings: categories
  series: [
    { name: 'Throughput', values: [400, 900, 1400, 1700] },
    { name: 'Cost', values: [2, 3, 5, 9], dashed: true },
  ],
  xLabel: 'memory (MiB)',
  yLabel: 'docs/s',
  markers: [{ x: 1024, label: 'now' }], // optional vertical lines
  // optional: height, yMin, yMax, legend: false
};
const chart = AhFeedback.chart(document.getElementById('plot'), spec);
slider.addEventListener('input', () => chart.update({ ...spec, markers: [{ x: +slider.value }] }));
```

Bars group the series per category. A legend is drawn when there is more
than one series or the series is named.

## Portable forms

A form inside the portable subset renders in clients with no browser engine
(a native or terminal client), translated into their own controls
(specs/Agent-Feedback.md § The portable subset). The subset is the kit's
classes, the elements above except `iframe`, the ARIA states the kit styles
(`aria-selected`, `aria-pressed`, `aria-sort`, `aria-expanded`,
`aria-label`, `role`), and author CSS limited to layout, box, colour
(`var(--ah-*)`) and type, with element, class and id selectors. It includes
media whose sources are files of the content directory or `data:` URLs:
`video` (with `controls`, `poster`, `muted`, `loop`, `playsinline`,
`autoplay`, `width`, `height`), `audio` (with `controls`, `preload`, `muted`,
`loop`) and their `source` children (with `type`). It includes inline `svg`
limited to a safe vector subset (no `script`, `foreignObject`, animation,
`filter`, `image`, external reference or `on*` attribute), and an `img` whose
source is an SVG file of the content directory. And it includes `script`,
inline or from a file of the content directory. External script and media
URLs are outside it. The allowlist is
`assets/feedback-kit/feedback-portable-subset.json`; the validator
`validatePortableForm` (`webui/shared/src/lib/feedback-portable-subset.ts`)
reports each violation with its line. Aim for it unless the question needs
more.

## Check your page before you create the request

Render it in a headless browser in both themes (`<html data-theme="light">`)
at the width of the WebUI's form (about 720 px), look at the screenshots, fix
what looks wrong, and only then create the feedback request
(ah-lib/guides/Visual-Design-Iteration.md).
