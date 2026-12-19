// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The Extension Page Kit's runtime charts (specs/Design-System/UI-Kit.md § The
 * Extension Page Kit, "Runtime bindings"; milestones/2026-12-16-Shared-UI-Kit
 * .milestones.org, UIK-M3, "runtime chart drawing is inert"): after each morph
 * the client runtime draws every `figure[data-ah-chart]` of the box with the
 * shared chart module, from bounded JSON, with DOM calls only.
 *
 * - Markup in a spec's labels (title, axis labels, series names, x values,
 *   marker labels) is drawn as text: no element the plugin named appears.
 * - An oversized or malformed spec leaves the figure as the plugin sent it,
 *   its `<figcaption>` untouched.
 *
 * Each test writes what it saw to its own log under
 * target/test-logs/client-runtime-charts/ and names it when it fails.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { JSDOM } from 'jsdom';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { CHART_LIMITS } from '../../../assets/ui-kit/ah-chart.js';
import { createRuntime, type RuntimeEvent } from '../src/client-runtime.js';

const LOG_DIR = fileURLToPath(
  new URL('../../../target/test-logs/client-runtime-charts/', import.meta.url),
);
let logLines: string[] = [];
let logName = '';
beforeEach(ctx => {
  logLines = [];
  logName = ctx.task.name.replace(/[^\w-]+/g, '_');
});
afterEach(ctx => {
  mkdirSync(LOG_DIR, { recursive: true });
  const path = join(LOG_DIR, `${logName}.log`);
  writeFileSync(path, `${logLines.join('\n')}\n`);
  if (ctx.task.result?.state === 'fail') {
    console.error(`log: ${path} (${logLines.join('\n').length} bytes)`);
  }
});
const log = (s: string): void => {
  logLines.push(s);
};

function setup() {
  const dom = new JSDOM('<!doctype html><div id="grid"></div>', { pretendToBeVisual: true });
  const document = dom.window.document as unknown as Document;
  const root = document.getElementById('grid') as unknown as HTMLElement;
  const sent: RuntimeEvent[] = [];
  const runtime = createRuntime({ document, root, send: e => sent.push(e) });
  return { dom, document, runtime };
}

/** Escapes a JSON text for a single-quoted HTML attribute. */
const attr = (json: string): string => json.replace(/&/g, '&amp;').replace(/'/g, '&#39;');

/** A kit fragment holding one declared chart. */
function fragment(specJson: string): string {
  return (
    `<section class="ah-kit ah-panel"><header class="ah-panel-head"><h3>Runs</h3></header>` +
    `<figure data-ah-chart='${attr(specJson)}'><figcaption>Runs per day</figcaption></figure>` +
    `</section>`
  );
}

const INJECTED =
  '<img src=x data-pwned="1"><b data-pwned="2">bold</b><script data-pwned="3">1</script>';

/** Every element the chart module itself makes (SVG parts, the legend). */
const DRAWN_TAGS = new Set([
  'div',
  'svg',
  'line',
  'text',
  'rect',
  'path',
  'circle',
  'title',
  'span',
  'i',
]);

describe('runtime chart drawing is inert', () => {
  it('runtime chart drawing is inert: markup in labels is drawn as text', () => {
    const { runtime } = setup();
    const spec = {
      type: 'bar',
      title: `T${INJECTED}`,
      xLabel: `X${INJECTED}`,
      yLabel: `Y${INJECTED}`,
      x: [`a${INJECTED}`, 'b'],
      series: [
        { name: `S1${INJECTED}`, values: [1, 2] },
        { name: `S2${INJECTED}`, values: [3, 4], color: 'red;background:url(javascript:alert(1))' },
      ],
      markers: [{ x: 'b', label: `M${INJECTED}` }],
    };
    runtime.applyWebFrame({ contributionId: 'p:c', html: fragment(JSON.stringify(spec)) });
    const box = runtime.boxFor('p:c');
    const figure = box.querySelector('figure')!;
    const svg = figure.querySelector('svg');
    log(box.innerHTML);

    // Anti-vacuity: the chart was drawn (bars, labels, a legend), and the raw
    // labels did carry markup.
    expect(svg, 'the runtime drew the chart').not.toBeNull();
    expect(figure.querySelectorAll('rect').length).toBe(4);
    expect(figure.querySelector('.ah-chart-legend')).not.toBeNull();
    expect(INJECTED).toMatch(/<img/);

    // No element the spec named appears; the text is there, as text.
    expect(box.querySelectorAll('[data-pwned]').length).toBe(0);
    expect(box.querySelectorAll('img, b, script').length).toBe(0);
    const drawn = [...figure.querySelectorAll('[data-ah-chart-box] *')].map(e => e.localName);
    for (const tag of drawn) expect(DRAWN_TAGS.has(tag), `unexpected element <${tag}>`).toBe(true);
    const texts = [...figure.querySelectorAll('text, title, .ah-chart-legend span')].map(
      e => e.textContent ?? '',
    );
    log(texts.join('\n'));
    for (const label of ['X', 'Y', 'S1', 'S2', 'M']) {
      expect(
        texts.some(t => t === `${label}${INJECTED}` || t.startsWith(`${label}${INJECTED}`)),
      ).toBe(true);
    }
    expect(svg!.getAttribute('aria-label')).toBe(`T${INJECTED}`);
    // An unsafe colour falls back to the palette, never into a style.
    expect(figure.innerHTML).not.toContain('javascript:');
    // The caption stays after the drawing.
    expect(figure.lastElementChild!.localName).toBe('figcaption');
    expect(figure.querySelector('figcaption')!.textContent).toBe('Runs per day');
  });

  it('runtime chart drawing is inert: a chart is redrawn after each morph', () => {
    const { runtime } = setup();
    const spec = (values: number[]) =>
      JSON.stringify({ type: 'bar', x: values.map((_, i) => `d${i}`), series: [{ values }] });
    runtime.applyWebFrame({ contributionId: 'p:c', html: fragment(spec([1, 2])) });
    const box = runtime.boxFor('p:c');
    expect(box.querySelectorAll('rect').length).toBe(2);
    runtime.applyWebFrame({ contributionId: 'p:c', html: fragment(spec([1, 2, 3])) });
    expect(box.querySelectorAll('[data-ah-chart-box]').length).toBe(1);
    expect(box.querySelectorAll('rect').length).toBe(3);
    // The `inner` strategy draws too.
    runtime.applyWebFrame({ contributionId: 'p:d', html: fragment(spec([5])), morph: 'inner' });
    expect(runtime.boxFor('p:d').querySelectorAll('rect').length).toBe(1);
  });

  it('runtime chart drawing is inert: an oversized or malformed spec leaves the figcaption', () => {
    const { runtime } = setup();
    const big = JSON.stringify({
      type: 'line',
      title: 'x'.repeat(CHART_LIMITS.bytes),
      series: [{ values: [1, 2] }],
    });
    const cases: Record<string, string> = {
      oversized: big,
      'not JSON': '{"series": [',
      'markup instead of JSON': `${INJECTED}`,
      'values not numbers': JSON.stringify({ series: [{ values: ['<b>1</b>'] }] }),
      'too many series': JSON.stringify({
        series: Array.from({ length: CHART_LIMITS.series + 1 }, () => ({ values: [1] })),
      }),
      'unknown type': JSON.stringify({ type: 'pie', series: [{ values: [1] }] }),
    };
    // Negative control: a valid spec in the same frame shape is drawn.
    runtime.applyWebFrame({
      contributionId: 'p:ok',
      html: fragment(JSON.stringify({ series: [{ values: [1, 2, 3] }] })),
    });
    expect(runtime.boxFor('p:ok').querySelector('svg')).not.toBeNull();

    for (const [name, json] of Object.entries(cases)) {
      const id = `p:${name.replace(/\W+/g, '-')}`;
      runtime.applyWebFrame({ contributionId: id, html: fragment(json) });
      const figure = runtime.boxFor(id).querySelector('figure')!;
      log(`${name}: ${figure.outerHTML.slice(0, 200)}`);
      expect(figure.children.length, name).toBe(1);
      expect(figure.firstElementChild!.localName, name).toBe('figcaption');
      expect(figure.firstElementChild!.textContent, name).toBe('Runs per day');
      expect(figure.querySelector('svg, [data-ah-chart-box]'), name).toBeNull();
      expect(runtime.boxFor(id).querySelectorAll('[data-pwned]').length, name).toBe(0);
    }
  });
});
