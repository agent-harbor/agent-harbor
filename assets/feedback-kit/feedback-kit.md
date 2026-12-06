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

| Template               | For                                                         |
| ---------------------- | ----------------------------------------------------------- |
| `chart-with-control`   | a number picked while seeing its effect (slider + chart)    |
| `compare-designs`      | two or three designs side by side, pick one, say why        |
| `confirm-diff-diagram` | yes/no on a change: a diff, a diagram, a risk, conditions   |
| `notice-video`         | something to see, not decide: a video and an acknowledgment |

They live in `assets/feedback-kit/templates/` of the Agent Harbor checkout.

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
referenced by a relative path. Inline `<style>` and `<script>` are fine.

## Styles: `feedback-kit.css`

Write plain semantic HTML; it looks like the WebUI in every theme (the theme
follows the WebUI's: the WebUI sends its resolved `--ah-*` tokens, so use
those variables and the page follows Fjord, Daylight and the rest too). Styled without classes: headings, `p`, `small`, `a`,
`code`, `pre`, `blockquote`, `table` (`td.num` right-aligns numbers),
`fieldset`/`legend`, `label`, every `input`, `select`, `textarea`, `output`,
`button`, `img`, `video`, `iframe`, `figure`/`figcaption`.

| Class        | Does                                                                  |
| ------------ | --------------------------------------------------------------------- |
| `ah-stack`   | children one under the other, evenly spaced                           |
| `ah-row`     | children side by side, wrapping; `ah-grow` on a child stretches it    |
| `ah-grid`    | cards in as many columns as fit (`style="--ah-grid-min: 160px"`)      |
| `ah-card`    | a bordered panel; on a `<label>` around a radio, a selectable card    |
| `ah-compare` | 2–3 candidates side by side at equal scale (stacks on narrow screens) |
| `ah-callout` | a highlighted note; add `ah-warning`, `ah-danger` or `ah-success`     |
| `ah-actions` | the submit row, buttons at the end (`ah-start` on one pushes it left) |
| `ah-muted`   | secondary text                                                        |
| `ah-primary` | a primary button (a `data-ah-submit` button is primary by default)    |
| `ah-danger`  | a destructive button                                                  |
| `ah-diff`    | on `<pre>`: one `<span class="file\|hunk\|add\|del">` per diff line   |

Colours, if you need them in your own CSS: `var(--ah-text)`,
`--ah-text-secondary`, `--ah-text-muted`, `--ah-page`, `--ah-card`,
`--ah-border`, `--ah-brand`, `--ah-action` (the main button), `--ah-success`, `--ah-warning`, `--ah-error`,
`--ah-chart-1` … `--ah-chart-6`. Never hard-code a colour: it breaks a theme.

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

## Script, when you need behaviour

```js
AhFeedback.values(); // what data-ah-submit would send
AhFeedback.submit(response); // send any JSON yourself
AhFeedback.cancel();
AhFeedback.onInit(ctx => {}); // ctx.theme ('dark'|'light'), ctx.themeId, ctx.tokens, ctx.locale, ctx.taskId
AhFeedback.chart(el, spec); // returns {update(spec)}
```

## Charts: `AhFeedback.chart(el, spec)`

Draws inline SVG in the kit's palette, both themes, into `el` (an empty
`<div>`):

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

## Check your page before you create the request

Render it in a headless browser in both themes (`<html data-theme="light">`)
at the width of the WebUI's form (about 720 px), look at the screenshots, fix
what looks wrong, and only then create the feedback request
(ah-lib/guides/Visual-Design-Iteration.md).
