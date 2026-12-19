/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An extension page built with the Extension Page Kit (specs/Design-System/UI-Kit.md
 * § The Extension Page Kit): the HTML fragment a plugin's `renderWeb` would return,
 * with no style and no script of its own. The `Design System/Extension Page Kit`
 * stories morph it into a `PluginPanelGrid` box through the real client runtime,
 * and the checks read it:
 *
 * - webui/app/src/__tests__/extension-kit.test.ts: it uses every class
 *   extension-kit.css defines, and carries the controls the theme check reads;
 * - webui/app/scripts/ui-kit-visual-check.ts ("extension panel follows a theme
 *   switch"): the table header, badge and primary button change colour with the
 *   theme; {@link PLAIN_FRAGMENT_HTML}, the same markup without `ah-kit`, renders
 *   identically with and without the kit loaded.
 */

/** Attribute-safe JSON for `data-ah-chart='…'`. */
const attr = (text: string) => text.replace(/&/g, '&amp;').replace(/'/g, '&#39;');

const CHART = JSON.stringify({
  type: 'bar',
  title: 'Promotions per day',
  x: ['Mon', 'Tue', 'Wed', 'Thu', 'Fri'],
  series: [
    { name: 'promoted', values: [4, 6, 3, 7, 5], tone: 'success' },
    { name: 'bounced', values: [1, 0, 2, 1, 0], tone: 'error' },
  ],
  yLabel: 'branches',
});

/** The fragment's markup inside its root element (shared by both fragments). */
const BODY = `
  <header class="ah-panel-head">
    <h3>Promotions</h3>
    <span class="ah-panel-meta">refreshed 12:04 UTC</span>
    <div class="ah-panel-actions">
      <button type="button" class="ah-btn-ghost" data-ah-action="refresh">Refresh</button>
      <button type="button" class="ah-btn-primary" data-ah-action="promote" data-testid="kit-primary">Promote ready</button>
    </div>
  </header>
  <dl class="ah-kpi-strip">
    <div><dt>Repositories</dt><dd>12</dd></div>
    <div class="ah-tone-success"><dt>Ready</dt><dd>7</dd></div>
    <div class="ah-tone-error"><dt>Failing</dt><dd>2</dd></div>
    <div><dt>Waiting</dt><dd class="ah-tone-waiting">3</dd></div>
  </dl>
  <div class="ah-stacked-bar" role="img" aria-label="7 ready, 2 failing, 3 waiting">
    <span class="ah-tone-success" style="flex-grow: 7"></span>
    <span class="ah-tone-error" style="flex-grow: 2"></span>
    <span class="ah-tone-waiting" style="flex-grow: 3"></span>
  </div>
  <div class="ah-toolbar" role="group" aria-label="Filter">
    <button type="button" class="ah-chip" aria-pressed="true" data-ah-action="filter:all">All</button>
    <button type="button" class="ah-chip" aria-pressed="false" data-ah-action="filter:failing">Failing</button>
    <button type="button" class="ah-chip" aria-pressed="false" data-ah-action="filter:waiting">Waiting</button>
  </div>
  <div class="ah-split">
  <div class="ah-panel-section ah-scroll-x">
    <table class="ah-table">
      <thead>
        <tr>
          <th aria-sort="ascending" data-testid="kit-th"><button type="button" data-ah-action="sort:repo">Repository</button></th>
          <th class="num">Behind</th>
          <th>State</th>
          <th class="ah-hide-narrow">Branch</th>
        </tr>
      </thead>
      <tbody>
        <tr>
          <td>agent-harbor</td>
          <td class="num">3</td>
          <td><span class="ah-badge ah-tone-success" data-testid="kit-badge">ready</span></td>
          <td class="ah-hide-narrow ah-mono">agents</td>
        </tr>
        <tr>
          <td>platform</td>
          <td class="num">11</td>
          <td><span class="ah-badge ah-tone-error">checks failing</span></td>
          <td class="ah-hide-narrow ah-mono">release-0.6</td>
        </tr>
        <tr>
          <td>site</td>
          <td class="num">0</td>
          <td><span class="ah-badge ah-tone-waiting">needs review</span></td>
          <td class="ah-hide-narrow ah-mono">main</td>
        </tr>
      </tbody>
    </table>
  </div>
  <figure class="ah-panel-section" data-ah-chart='${attr(CHART)}'>
    <figcaption>Promotions per day: promoted and bounced branches</figcaption>
  </figure>
  </div>
`;

/** The kit fragment: its root carries `ah-kit` and is the panel. */
export const KIT_FRAGMENT_HTML = `<section class="ah-kit ah-panel" data-testid="kit-fragment">${BODY}</section>`;

/**
 * The same markup without `ah-kit` (the negative control): the kit must not
 * touch it, so it renders exactly as an existing plugin's fragment does today.
 */
export const PLAIN_FRAGMENT_HTML = `<section class="ah-panel" data-testid="plain-fragment">${BODY}</section>`;
