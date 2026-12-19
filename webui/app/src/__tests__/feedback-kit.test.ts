/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feedback kit (specs/Agent-Feedback.md § The feedback kit), the one copy
 * in assets/feedback-kit/: the helper's declarative fields (collected, typed,
 * required), its chart in both themes, and every template rendering and
 * submitting through the postMessage protocol. Each page runs in its own
 * window, at a content directory's REST path, with the helper and stylesheet
 * the server serves inlined where the page links them.
 */

import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';

import { uiKitTokensFor } from '@agent-harbor/webui-shared/lib/ui-kit-tokens';

const KIT = resolve(__dirname, '../../../../assets/feedback-kit');
const CLIENT = readFileSync(join(KIT, 'feedback-client.js'), 'utf8');
const CSS = readFileSync(join(KIT, 'feedback-kit.css'), 'utf8');
const FEEDBACK_ID = 'fb-kit';
const CONTENT_URL = `http://ah.test/api/v1/tasks/task-1/feedback/${FEEDBACK_ID}/content/`;

interface Envelope {
  protocol: string;
  type: string;
  feedbackId: string;
  payload?: { response?: Record<string, unknown>; height?: number };
}

/** A content page in its own window; `sent` is what it posted to its parent. */
function open(html: string) {
  const page = html
    .replace(
      /<script src="\/api\/v1\/feedback-client\.js"><\/script>/,
      () => `<script>${CLIENT}</script>`,
    )
    .replace(
      /<link rel="stylesheet" href="\/api\/v1\/feedback-kit\.css" \/>/,
      () => `<style>${CSS}</style>`,
    );
  const dom = new JSDOM(page, { url: CONTENT_URL, runScripts: 'dangerously' });
  const sent: Envelope[] = [];
  // The page's parent is its own window here: what it posts arrives as a message.
  dom.window.addEventListener('message', (event: MessageEvent) => {
    const data = event.data as Envelope;
    if (data?.protocol === 'ah.feedback.v1' && data.type !== 'ah.feedback.init') sent.push(data);
  });
  const { document } = dom.window;
  const submits = () => sent.filter(m => m.type === 'ah.feedback.submit');
  const flush = () => new Promise(done => dom.window.setTimeout(done, 0));
  const click = async (selector: string) => {
    (document.querySelector(selector) as HTMLElement).click();
    await flush();
  };
  const input = (selector: string, value: string) => {
    const el = document.querySelector(selector) as HTMLInputElement;
    el.value = value;
    el.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
  };
  // The parent's init. jsdom's postMessage leaves `source` empty, so the
  // message is dispatched as a browser delivers it: from the parent window.
  const init = async (
    theme: 'dark' | 'light',
    source: Window | null = dom.window.parent,
    extra: Record<string, unknown> = {},
  ) => {
    dom.window.dispatchEvent(
      new dom.window.MessageEvent('message', {
        data: {
          protocol: 'ah.feedback.v1',
          type: 'ah.feedback.init',
          feedbackId: FEEDBACK_ID,
          payload: { theme, ...extra },
        },
        source,
      }),
    );
    await flush();
  };
  return { dom, document, sent, submits, click, input, init, flush };
}

const form = (body: string) => `<!doctype html><html><head>
<link rel="stylesheet" href="/api/v1/feedback-kit.css" />
<script src="/api/v1/feedback-client.js"></script></head><body>${body}</body></html>`;

const template = (name: string) => readFileSync(join(KIT, 'templates', name, 'index.html'), 'utf8');

describe('feedback-client.js: declarative fields', () => {
  it('collects every named control, typed by the control', async () => {
    const page = open(
      form(`<form>
        <input name="title" value="Rotation" />
        <input name="replicas" type="number" value="3" />
        <input name="budget" type="range" min="0" max="10" value="7" />
        <input name="empty" type="number" value="" />
        <input name="autoscale" type="checkbox" checked />
        <input name="dryRun" type="checkbox" />
        <input name="regions" type="checkbox" value="eu" checked />
        <input name="regions" type="checkbox" value="us" />
        <input name="regions" type="checkbox" value="ap" checked />
        <input name="policy" type="radio" value="strict" />
        <input name="policy" type="radio" value="lenient" checked />
        <input name="none" type="radio" value="a" />
        <select name="tier"><option>small</option><option selected>large</option></select>
        <select name="zones" multiple><option selected>a</option><option>b</option><option selected>c</option></select>
        <input name="tag" value="x" /><input name="tag" value="y" />
        <textarea name="note">hello</textarea>
        <input name="limits" data-ah-type="json" value='{"cpu":2}' />
        <input name="disabled" value="gone" disabled />
        <button type="submit" data-ah-submit>Send</button>
      </form>`),
    );
    expect(page.dom.window.eval('AhFeedback.feedbackId')).toBe(FEEDBACK_ID);
    await page.click('[data-ah-submit]');
    expect(page.submits()).toHaveLength(1);
    expect(page.submits()[0]!.payload!.response).toEqual({
      title: 'Rotation',
      replicas: 3,
      budget: 7,
      empty: null,
      autoscale: true,
      dryRun: false,
      regions: ['eu', 'ap'],
      policy: 'lenient',
      none: null,
      tier: 'large',
      zones: ['a', 'c'],
      tag: ['x', 'y'],
      note: 'hello',
      limits: { cpu: 2 },
    });
  });

  it('a lone checkbox typed boolean is false when unchecked; another type is null', async () => {
    const page = open(
      form(`<input name="offPeak" type="checkbox" data-ah-type="boolean" />
        <input name="onPeak" type="checkbox" data-ah-type="boolean" checked />
        <input name="replicas" type="checkbox" value="3" data-ah-type="number" />
        <input name="shards" type="checkbox" value="4" data-ah-type="number" checked />
        <button data-ah-submit>Send</button>`),
    );
    await page.click('[data-ah-submit]');
    expect(page.submits()[0]!.payload!.response).toEqual({
      offPeak: false,
      onPeak: true,
      replicas: null,
      shards: 4,
    });
  });

  it('adds the pressed button’s own name and value, typed', async () => {
    const page = open(
      form(`<input name="note" value="ok" />
        <button name="approved" value="false" data-ah-type="boolean" data-ah-submit id="no">No</button>
        <button name="approved" value="true" data-ah-type="boolean" data-ah-submit id="yes">Yes</button>
        <button data-ah-cancel id="cancel">Cancel</button>`),
    );
    await page.click('#no');
    await page.click('#cancel');
    expect(page.submits().map(m => m.payload!.response)).toEqual([{ note: 'ok', approved: false }]);
    expect(page.sent.some(m => m.type === 'ah.feedback.cancel')).toBe(true);
  });

  it('blocks the submit until each required field is filled', async () => {
    const page = open(
      form(`<input name="owner" data-ah-required />
        <fieldset data-ah-required><input type="radio" name="plan" value="a" /><input type="radio" name="plan" value="b" /></fieldset>
        <button data-ah-submit>Send</button>`),
    );
    await page.flush();
    const button = page.document.querySelector('[data-ah-submit]') as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    expect(page.dom.window.eval('AhFeedback.missing()')).toEqual(['owner', 'plan']);
    // A disabled button cannot be pressed; nothing is sent.
    await page.click('[data-ah-submit]');
    expect(page.submits()).toHaveLength(0);

    page.input('[name="owner"]', 'ana');
    expect(button.disabled).toBe(true);
    const plan = page.document.querySelector('[value="b"]') as HTMLInputElement;
    plan.checked = true;
    plan.dispatchEvent(new page.dom.window.Event('change', { bubbles: true }));
    expect(button.disabled).toBe(false);
    await page.click('[data-ah-submit]');
    expect(page.submits()[0]!.payload!.response).toEqual({ owner: 'ana', plan: 'b' });
  });

  it('says it is ready, and resize() with no size reports the page’s own height', async () => {
    const page = open(form('<p>Hi</p>'));
    await new Promise(done => setTimeout(done, 50));
    expect(page.sent.some(m => m.type === 'ah.feedback.ready')).toBe(true);
    // jsdom lays nothing out (every height is 0): the automatic report, which
    // a ResizeObserver drives in a browser, is checked there (screenshots).
    page.dom.window.eval('AhFeedback.resize()');
    await page.flush();
    const resize = page.sent.find(m => m.type === 'ah.feedback.resize');
    expect(typeof resize?.payload?.height).toBe('number');
  });

  it('reports the content’s height, so the frame shrinks when the content does', async () => {
    const page = open(form('<p id="tall">Hi</p>'));
    await new Promise(done => setTimeout(done, 50));
    const { body } = page.document;
    const tall = page.document.getElementById('tall')!;
    // jsdom lays nothing out: the boxes are stubbed. The document stays as tall
    // as the frame (scrollHeight 900); the content shrinks from 900 to 300.
    Object.defineProperty(page.document.documentElement, 'scrollHeight', { value: 900 });
    let contentBottom = 900;
    const rect = (bottom: number) => ({ bottom, top: 0, height: bottom }) as DOMRect;
    body.getBoundingClientRect = () => rect(contentBottom);
    tall.getBoundingClientRect = () => rect(contentBottom - 16);
    const heights = () =>
      page.sent.filter(m => m.type === 'ah.feedback.resize').map(m => m.payload?.height);
    page.dom.window.eval('AhFeedback.resize()');
    await page.flush();
    contentBottom = 300;
    page.dom.window.eval('AhFeedback.resize()');
    await page.flush();
    expect(heights().slice(-2)).toEqual([900, 300]);
  });
});

describe('feedback-client.js: the parent', () => {
  it('takes the init only from its parent window, not from a frame it embeds', async () => {
    const page = open(form('<iframe src="about:blank"></iframe>'));
    const nested = (page.document.querySelector('iframe') as HTMLIFrameElement).contentWindow;
    await page.init('light', nested);
    expect(page.dom.window.eval('AhFeedback.context()')).toBeNull();
    expect(page.document.documentElement.getAttribute('data-theme')).toBeNull();
    await page.init('light');
    expect(page.dom.window.eval('AhFeedback.context()')).toEqual({ theme: 'light' });
    expect(page.document.documentElement.getAttribute('data-theme')).toBe('light');
  });

  it("takes the theme's id and resolved tokens, and only colour values for --ah-* names", async () => {
    const page = open(form('<p>x</p>'));
    await page.init('dark', undefined, {
      themeId: 'fjord',
      tokens: {
        '--ah-page': '#353c4a',
        '--ah-brand-light': 'rgb(136 192 208 / 0.1)',
        '--ah-text': 'red; background: url(x)',
        '--other': '#fff',
      },
    });
    const root = page.document.documentElement;
    expect(root.getAttribute('data-theme')).toBe('dark');
    expect(root.getAttribute('data-theme-id')).toBe('fjord');
    expect(root.style.getPropertyValue('--ah-page')).toBe('#353c4a');
    expect(root.style.getPropertyValue('--ah-brand-light')).toBe('rgb(136 192 208 / 0.1)');
    expect(root.style.getPropertyValue('--ah-text')).toBe('');
    expect(root.style.getPropertyValue('--other')).toBe('');
  });

  it("the host sends every one of the kit's themed tokens: the defaults' set", () => {
    // The generated defaults (the first :root block) hold exactly the bridge's
    // tokens, which is what the WebUI resolves and sends (feedbackInitTheme).
    const dark = /:root \{([^}]*)\}/.exec(CSS)![1]!;
    const declared = [...dark.matchAll(/(--ah-[a-z0-9-]+):/g)].map(m => m[1]!);
    expect(declared.sort()).toEqual(Object.keys(uiKitTokensFor('feedback')).sort());
  });
});

describe('AhFeedback.chart', () => {
  const draw = (type: string) => {
    const page = open(form('<div id="plot"></div>'));
    page.dom.window.eval(`AhFeedback.chart(document.getElementById('plot'), {
      type: ${JSON.stringify(type)},
      x: ${type === 'bar' ? "['q1','q2','q3']" : '[1, 2, 4]'},
      series: [{ name: 'a', values: [3, 5, 4] }, { name: 'b', values: [1, 2, 6] }],
      xLabel: 'x', yLabel: 'y', markers: [{ x: ${type === 'bar' ? "'q2'" : '2'}, label: 'now' }],
    })`);
    return page;
  };

  it.each(['line', 'bar', 'scatter'])(
    'draws a %s chart as inline SVG in the kit’s palette',
    type => {
      const { document } = draw(type);
      const svg = document.querySelector('#plot svg')!;
      expect(svg.getAttribute('role')).toBe('img');
      const marks =
        type === 'line'
          ? svg.querySelectorAll('path')
          : type === 'bar'
            ? svg.querySelectorAll('rect')
            : svg.querySelectorAll('circle');
      expect(marks.length).toBeGreaterThanOrEqual(2);
      // Colours are the kit's tokens, so a theme change recolours the chart.
      const styles = [...marks].map(mark => mark.getAttribute('style') ?? '');
      expect(styles.some(style => style.includes('var(--ah-chart-1)'))).toBe(true);
      expect(styles.some(style => style.includes('var(--ah-chart-2)'))).toBe(true);
      expect(svg.querySelector('[data-marker]')).not.toBeNull();
      expect(document.querySelector('#plot .ah-chart-legend')!.textContent).toBe('ab');
    },
  );

  it('renders in both themes: the theme the parent sends, each with its own palette', async () => {
    const page = draw('line');
    for (const theme of ['light', 'dark'] as const) {
      await page.init(theme);
      expect(page.document.documentElement.getAttribute('data-theme')).toBe(theme);
      expect(page.document.querySelectorAll('#plot svg path').length).toBeGreaterThanOrEqual(2);
    }
    // The palette is defined for both themes, and differs between them.
    const light = /:root\[data-theme='light'\] \{([^}]*)\}/.exec(CSS)![1]!;
    const dark = /:root \{([^}]*)\}/.exec(CSS)![1]!;
    const token = (block: string, name: string) => new RegExp(`${name}: ([^;]+);`).exec(block)?.[1];
    for (const name of [
      '--ah-chart-1',
      '--ah-chart-2',
      '--ah-chart-grid',
      '--ah-page',
      '--ah-text',
    ]) {
      expect(token(light, name), name).toBeTruthy();
      expect(token(dark, name), name).toBeTruthy();
      expect(token(light, name)).not.toBe(token(dark, name));
    }
  });
});

describe('the templates render and submit', () => {
  it('chart-with-control: the slider redraws the chart and submits the typed budget', async () => {
    const page = open(template('chart-with-control'));
    expect(page.document.querySelectorAll('#plot svg path').length).toBe(2);
    page.input('#budget', '2048');
    expect(page.document.querySelector('[data-marker]')!.getAttribute('data-marker')).toBe('2048');
    expect(page.document.getElementById('budget-value')!.textContent).toBe('2048 MiB');
    await page.click('[data-ah-submit]');
    expect(page.submits()[0]!.payload!.response).toEqual({ memoryBudgetMb: 2048, note: '' });
  });

  it('compare-designs: three candidates; the choice is required', async () => {
    const page = open(template('compare-designs'));
    await page.flush();
    expect(page.document.querySelectorAll('.ah-compare iframe')).toHaveLength(3);
    const submit = page.document.querySelector('[data-ah-submit]') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    const b = page.document.querySelector('[name="layout"][value="b"]') as HTMLInputElement;
    b.checked = true;
    b.dispatchEvent(new page.dom.window.Event('change', { bubbles: true }));
    await page.click('[data-ah-submit]');
    expect(page.submits()[0]!.payload!.response).toEqual({ layout: 'b', reason: '' });
  });

  it('confirm-diff-diagram: each answer submits itself with the conditions', async () => {
    const page = open(template('confirm-diff-diagram'));
    expect(page.document.querySelector('iframe[src="previews/diff/index.html"]')).not.toBeNull();
    expect(page.document.querySelector('img[src="assets/dependencies.svg"]')).not.toBeNull();
    await page.click('button[value="true"]');
    expect(page.submits()[0]!.payload!.response).toEqual({
      offPeak: true,
      snapshotFirst: true,
      approved: true,
    });
  });

  it('notice-video: the video and the acknowledgment', async () => {
    const page = open(template('notice-video'));
    expect(page.document.querySelector('video')!.getAttribute('src')).toBe('assets/demo.webm');
    page.input('[name="remark"]', 'show the ETA');
    await page.click('[data-ah-submit]');
    expect(page.submits()[0]!.payload!.response).toEqual({
      remark: 'show the ETA',
      acknowledged: true,
    });
  });
});
