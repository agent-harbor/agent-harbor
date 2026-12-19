/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's visual catalog (specs/Design-System/UI-Kit.md § The shared
 * foundation): one page of plain HTML that uses every classless control and
 * every class of assets/ui-kit/ah-ui-kit.css, with no style and no script of
 * its own. The `Design System/UI Kit` story shows it in an extension panel's
 * box (the scoped build) and in a document (the document build), and
 * webui/app/src/__tests__/ui-kit-foundation.test.ts checks that it uses every
 * class the kit defines.
 */

const TONES = [
  'active',
  'queued',
  'waiting',
  'warning',
  'error',
  'success',
  'paused',
  'skipped',
  'neutral',
] as const;

const CHART = JSON.stringify({
  type: 'line',
  title: 'Bundle size by week',
  x: [1, 2, 3, 4, 5, 6],
  series: [
    { name: 'agent-harbor', values: [410, 420, 433, 431, 452, 470] },
    { name: 'site', values: [120, 122, 121, 140, 138, 150], dashed: true },
  ],
  xLabel: 'week',
  yLabel: 'MiB',
  markers: [{ x: 4, label: 'release' }],
});

/** Attribute-safe JSON for `data-ah-chart='…'`. */
const attr = (text: string) => text.replace(/&/g, '&amp;').replace(/'/g, '&#39;');

/** The catalog's body: sections, each one control family. */
export const UI_KIT_CATALOG_HTML = `
<div class="ah-stack" data-testid="ui-kit-catalog">
  <header class="ah-row">
    <h2 class="ah-grow">UI kit catalog</h2>
    <span class="ah-muted">refreshed <time>12:04</time></span>
    <button type="button" class="ah-btn-ghost">Refresh</button>
  </header>

  <dl class="ah-kpi-strip">
    <div><dt>Repositories</dt><dd>196</dd></div>
    <div class="ah-tone-success"><dt>Fit every tier</dt><dd>151</dd></div>
    <div class="ah-tone-warning"><dt>Need a bigger VM</dt><dd>31</dd></div>
    <div><dt>Need a measurement</dt><dd class="ah-tone-waiting">14</dd></div>
  </dl>
  <div class="ah-stacked-bar" role="img" aria-label="151 fit, 31 need a bigger VM, 14 not measured">
    <span class="ah-tone-success" style="flex-grow: 151"></span>
    <span class="ah-tone-warning" style="flex-grow: 31"></span>
    <span class="ah-tone-waiting" style="flex-grow: 14"></span>
  </div>

  <div class="ah-tabs" role="tablist" aria-label="Tier">
    <button type="button" role="tab" aria-selected="true">Small</button>
    <button type="button" role="tab" aria-selected="false">Medium</button>
    <button type="button" role="tab" aria-selected="false">Large</button>
  </div>
  <div class="ah-toolbar">
    <button type="button" class="ah-chip" aria-pressed="true">All</button>
    <button type="button" class="ah-chip" aria-pressed="false">Fits</button>
    <button type="button" class="ah-chip" aria-pressed="false">Too big</button>
    <input type="search" aria-label="Filter repositories" placeholder="Filter…" />
    <div class="ah-segmented" role="group" aria-label="Units">
      <button type="button" aria-pressed="true">GiB</button>
      <button type="button" aria-pressed="false">%</button>
    </div>
  </div>

  <div class="ah-scroll-x">
    <table class="ah-table">
      <thead>
        <tr>
          <th aria-sort="ascending"><button type="button">Repository</button></th>
          <th>Status</th>
          <th class="num" aria-sort="none"><button type="button">Bundle</button></th>
          <th class="num">Peak RAM</th>
        </tr>
      </thead>
      <tbody>
        <tr aria-expanded="true">
          <td><button type="button">agent-harbor</button></td>
          <td><span class="ah-badge ah-tone-warning">needs medium</span></td>
          <td class="num">4.6 GiB</td>
          <td class="num">11.2 GiB</td>
        </tr>
        <tr class="ah-detail">
          <td colspan="4">
            <div class="ah-split">
              <div><p>The test run peaks at 11.2 GiB; the small tier has 8 GiB.</p></div>
              <dl><dt>Measured</dt><dd>2026-12-16</dd><dt>Source</dt><dd><code>ah cloud fit</code></dd></dl>
            </div>
          </td>
        </tr>
        <tr aria-expanded="false">
          <td><button type="button">site</button></td>
          <td><span class="ah-dot ah-tone-success"></span> fits</td>
          <td class="num">0.4 GiB</td>
          <td class="num">1.9 GiB</td>
        </tr>
      </tbody>
    </table>
  </div>

  <h3>Tones</h3>
  <div class="ah-row">
    ${TONES.map(t => `<span class="ah-badge ah-tone-${t}"><span class="ah-dot ah-tone-${t}"></span>${t}</span>`).join('\n    ')}
  </div>

  <h3>Callouts</h3>
  <div class="ah-grid">
    <div class="ah-callout">A note in the brand tint.</div>
    <div class="ah-callout ah-tone-waiting">Waiting for a measurement.</div>
    <div class="ah-callout ah-tone-error">The last build failed.</div>
    <div class="ah-callout ah-tone-success">Every repository fits.</div>
  </div>

  <h3>Cards</h3>
  <div class="ah-compare">
    <label class="ah-card"><input type="radio" name="layout" checked /> Layout A</label>
    <label class="ah-card"><input type="radio" name="layout" /> Layout B</label>
    <div class="ah-card"><h4>Plain card</h4><p>Hairline edge, card fill.</p></div>
  </div>

  <h3>Form controls</h3>
  <form class="ah-split">
    <fieldset>
      <legend>Budget</legend>
      <label>Memory (MiB) <input type="number" name="mem" value="2048" /></label>
      <label>Reviewer <select name="reviewer"><option>alice</option><option>bob</option></select></label>
      <label>Notes <textarea name="notes" placeholder="Anything else?"></textarea></label>
      <label>Threshold <input type="range" name="t" min="0" max="10" value="4" /> <output>4</output></label>
    </fieldset>
    <fieldset>
      <legend>Options</legend>
      <label><input type="checkbox" name="ci" checked /> Run CI</label>
      <label><input type="checkbox" name="nightly" /> Nightly</label>
      <label><input type="radio" name="tier" checked /> Small</label>
      <label><input type="radio" name="tier" /> Large</label>
      <label>Progress <progress value="0.6"></progress></label>
      <label>Disk <meter value="0.8"></meter></label>
    </fieldset>
  </form>
  <div class="ah-row">
    <button type="button" class="ah-btn-primary">Approve</button>
    <button type="button">Secondary</button>
    <button type="button" class="ah-btn-ghost">Ghost</button>
    <button type="button" class="ah-btn-danger">Delete</button>
    <button type="button" disabled>Disabled</button>
  </div>

  <h3>Chart</h3>
  <figure data-ah-chart='${attr(CHART)}'>
    <figcaption>Bundle size by week, two repositories.</figcaption>
  </figure>

  <h3>Text</h3>
  <p>Body text with <a href="#kit">a link</a>, <code>inline code</code>, a key <kbd>Esc</kbd>, <strong>strong</strong> and <small>small print</small>. <span class="ah-mono ah-nowrap">ah cloud fit --all</span></p>
  <blockquote>A genuine quote keeps its neutral rule.</blockquote>
  <pre><code>$ just ui-kit-build</code></pre>
  <details><summary>More detail</summary><p>Folded content.</p></details>
  <hr />
  <div class="ah-empty"><p>No repositories match the filter.</p><button type="button">Clear the filter</button></div>
</div>`;
