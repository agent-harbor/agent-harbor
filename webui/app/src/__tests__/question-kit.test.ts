/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Question Kit on the shared foundation (specs/Design-System/UI-Kit.md
 * § The Question Kit; plan milestones/2026-12-16-Shared-UI-Kit.milestones.org,
 * UIK-M2). The plan's named tests that need no browser, each a `describe`:
 *
 * - "portable subset admits the kit";
 * - UIK-M2c's "uik_m2c_portable_subset_admits_audio_and_safe_svg" (AFB-AREQ7),
 *   over the fixtures in ./fixtures/question-kit;
 * - UIK-M2b's "uik_m2b_portable_subset_admits_video_and_local_script"
 *   (`<video>` and inline/local `<script>` are portable, AFB-AREQ6);
 * - "legacy kit names are gone";
 * - the jsdom halves of "open form follows a theme switch", "a stored form
 *   with an old name still renders" and "a question form's own script still
 *   runs" (their browser halves, and "feedback kit templates render
 *   unchanged", are webui/app/scripts/question-kit-visual-check.ts, run by
 *   `scripts/test-question-kit-visual.sh`);
 * - the build's own guards: the generated files equal a fresh build, and the
 *   question layer reads kit tokens only.
 */

import { readFileSync, readdirSync, statSync } from 'node:fs';
import { extname, join, relative, resolve } from 'node:path';

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';

import {
  FEEDBACK_PORTABLE_SUBSET,
  type FeedbackPortableSubset,
  isPortableSelector,
  validatePortableForm,
  type PortableReport,
} from '@agent-harbor/webui-shared/lib/feedback-portable-subset';
import { uiKitTokensFor } from '@agent-harbor/webui-shared/lib/ui-kit-tokens';

import {
  FEEDBACK_KIT_DIR,
  QUESTION_LAYER,
  UI_KIT_BUILT,
  UI_KIT_SOURCE,
  freshQuestionKit,
} from '../../scripts/build-ui-kit';
import {
  CHART_MODULE_BEGIN,
  CHART_MODULE_END,
  QUESTION_LAYER_MARK,
  parseNodes,
  stripComments,
} from '../../scripts/ui-kit/build';

const ROOT = resolve(__dirname, '../../../..');
const KIT_CSS = readFileSync(join(FEEDBACK_KIT_DIR, 'feedback-kit.css'), 'utf8');
const CLIENT = readFileSync(join(FEEDBACK_KIT_DIR, 'feedback-client.js'), 'utf8');
const LAYER = readFileSync(QUESTION_LAYER, 'utf8');
const FOUNDATION = readFileSync(UI_KIT_SOURCE, 'utf8');
const DOCUMENT_BUILD = readFileSync(join(UI_KIT_BUILT, 'ah-ui-kit.css'), 'utf8');
const TEMPLATES = join(FEEDBACK_KIT_DIR, 'templates');
const FEEDBACK_ID = 'fb-question-kit';
const CONTENT_URL = `http://ah.test/api/v1/tasks/task-1/feedback/${FEEDBACK_ID}/content/`;

const template = (name: string) => readFileSync(join(TEMPLATES, name, 'index.html'), 'utf8');
/** The test-only portable fixtures (not kit templates: those carry pinned visual baselines). */
const FIXTURES = join(__dirname, 'fixtures', 'question-kit');
const fixture = (name: string) => readFileSync(join(FIXTURES, name, 'index.html'), 'utf8');
const templateNames = () =>
  readdirSync(TEMPLATES).filter(name => statSync(join(TEMPLATES, name)).isDirectory());

/** A page parsed with no script run, as the validator reads it. */
function validate(
  html: string,
  file = 'index.html',
  subset: Readonly<FeedbackPortableSubset> = FEEDBACK_PORTABLE_SUBSET,
): PortableReport {
  const { window } = new JSDOM(html);
  return validatePortableForm(window.document, { file, source: html }, subset);
}

/** `kind:name(detail)` for each violation, the shape the negative controls compare. */
const reasons = (report: PortableReport) =>
  report.violations.map(v => `${v.kind}:${v.name}${v.detail ? `(${v.detail})` : ''}`);

/** A page in its own window with the kit inlined where it links it (scripts run). */
function open(html: string) {
  const page = html
    .replace(
      /<script src="\/api\/v1\/feedback-client\.js"><\/script>/,
      () => `<script>${CLIENT}</script>`,
    )
    .replace(
      /<link rel="stylesheet" href="\/api\/v1\/feedback-kit\.css" \/>/,
      () => `<style>${KIT_CSS}</style>`,
    );
  const dom = new JSDOM(page, { url: CONTENT_URL, runScripts: 'dangerously' });
  const sent: Array<{ type: string; payload?: { response?: unknown } }> = [];
  dom.window.addEventListener('message', (event: MessageEvent) => {
    const data = event.data as { protocol?: string; type: string };
    if (data?.protocol === 'ah.feedback.v1' && !data.type.startsWith('ah.feedback.init')) {
      if (data.type !== 'ah.feedback.theme') sent.push(data);
    }
  });
  const flush = () => new Promise(done => dom.window.setTimeout(done, 0));
  const parentSays = async (
    type: string,
    payload: unknown,
    source: Window | null = dom.window.parent,
  ) => {
    dom.window.dispatchEvent(
      new dom.window.MessageEvent('message', {
        data: { protocol: 'ah.feedback.v1', type, feedbackId: FEEDBACK_ID, payload },
        source,
      }),
    );
    await flush();
  };
  const submits = () => sent.filter(m => m.type === 'ah.feedback.submit');
  return { dom, document: dom.window.document, sent, submits, flush, parentSays };
}

const form = (body: string, head = '') => `<!doctype html><html lang="en"><head>
<meta charset="utf-8" />
<link rel="stylesheet" href="/api/v1/feedback-kit.css" />
<script src="/api/v1/feedback-client.js"></script>${head}</head><body>${body}</body></html>`;

/** Every class the kit's CSS defines: the foundation's and the question layer's. */
function kitClassesInCss(): string[] {
  const css = stripComments(FOUNDATION) + stripComments(LAYER);
  return [...new Set([...css.matchAll(/\.(ah-[a-z0-9-]+)/g)].map(m => m[1]!))].sort();
}

/** A form that uses every kit class and every ARIA state the kit styles. */
function everyKitClassForm(): string {
  const classes = FEEDBACK_PORTABLE_SUBSET.kitClasses.filter(c => !c.startsWith('ah-tone-'));
  const tones = FEEDBACK_PORTABLE_SUBSET.kitClasses.filter(c => c.startsWith('ah-tone-'));
  const chart = JSON.stringify({
    type: 'line',
    x: [1, 2, 3],
    series: [{ name: 'a', values: [1, 3, 2] }],
  });
  return form(`<form class="ah-kit ah-stack">
    ${classes.map(c => `<div class="${c}">${c}</div>`).join('\n')}
    ${tones.map(t => `<span class="ah-badge ${t}">${t}</span><span class="ah-dot ${t}"></span>`).join('')}
    <div class="ah-tabs" role="tablist" aria-label="Tier">
      <button type="button" role="tab" aria-selected="true">Small</button>
      <button type="button" role="tab" aria-selected="false">Large</button>
    </div>
    <button type="button" class="ah-chip" aria-pressed="true">All</button>
    <table class="ah-table"><thead><tr><th aria-sort="ascending"><button type="button">Name</button></th><th class="num">n</th></tr></thead>
      <tbody><tr aria-expanded="true"><td><button type="button">a</button></td><td class="num">1</td></tr>
      <tr class="ah-detail"><td colspan="2">detail</td></tr></tbody></table>
    <pre class="ah-diff"><span class="file">a.rs</span><span class="hunk">@@</span><span class="add">+x</span><span class="del">-y</span></pre>
    <figure data-ah-chart='${chart}'><figcaption>A chart</figcaption></figure>
    <a class="ah-file-ref" href="files/a.rs#L1-L2">a.rs:1-2</a>
    <div class="ah-stacked-bar" role="img" aria-label="2 and 1"><span class="ah-tone-success" style="flex-grow: 2"></span><span class="ah-tone-error" style="flex-grow: 1"></span></div>
    <details open><summary>More</summary><p>x</p></details>
    <div class="ah-actions"><button type="button" class="ah-start" data-ah-cancel>No</button><button type="submit" data-ah-submit>Yes</button></div>
  </form>`);
}

// ------------------------------------------------------------- builds --

describe('question kit builds do not drift', () => {
  it('the committed files equal a fresh build (run `just ui-kit-build`)', () => {
    const fresh = freshQuestionKit();
    expect(Object.keys(fresh).sort()).toEqual([
      'feedback-client.js',
      'feedback-kit.css',
      'feedback-portable-subset.json',
    ]);
    for (const [name, text] of Object.entries(fresh)) {
      expect(readFileSync(join(FEEDBACK_KIT_DIR, name), 'utf8'), name).toBe(text);
    }
  });

  it('feedback-kit.css is the document build, then the question layer', () => {
    const body = (css: string) => css.slice(css.indexOf('*/') + 2).trim();
    const at = KIT_CSS.indexOf(QUESTION_LAYER_MARK);
    expect(at).toBeGreaterThan(0);
    expect(body(KIT_CSS.slice(0, at))).toBe(body(DOCUMENT_BUILD));
    expect(KIT_CSS.slice(at)).toContain('.ah-actions {');
    expect(KIT_CSS.slice(at)).toContain('a.ah-file-ref {');
  });

  it('feedback-client.js carries the shared chart module, not a chart of its own', () => {
    const begin = CLIENT.indexOf(CHART_MODULE_BEGIN);
    const end = CLIENT.indexOf(CHART_MODULE_END);
    expect(begin).toBeGreaterThan(0);
    const region = CLIENT.slice(begin, end);
    expect(region).toContain('var AhChart = (function () {');
    expect(region).toContain('function drawDeclaredCharts(root)');
    // Outside the region, no SVG is built by hand.
    const outside = CLIENT.slice(0, begin) + CLIENT.slice(end);
    expect(outside).not.toMatch(/createElementNS|niceStep/);
  });

  it('the question layer reads kit tokens only, nests nothing, imports nothing', () => {
    const text = stripComments(LAYER);
    expect([...text.matchAll(/var\(\s*(--(?!ah-)[\w-]+)/g)].map(m => m[1])).toEqual([]);
    expect(text.match(/#[0-9a-f]{3,8}\b|\b(rgba?|hsla?|oklch)\(/gi)).toBeNull();
    expect(text).not.toMatch(/@import/);
    expect(text).not.toMatch(/border-left\s*:/);
    for (const node of parseNodes(text)) {
      if (node.kind !== 'block' || node.prelude.startsWith('@')) continue;
      expect(
        parseNodes(node.body).every(n => n.kind === 'statement'),
        node.prelude,
      ).toBe(true);
    }
  });

  it('every token the question layer reads is the bridge’s or the kit’s own', () => {
    const declared = new Set([
      ...Object.keys(uiKitTokensFor('feedback')),
      ...[...stripComments(FOUNDATION).matchAll(/(--ah-[\w-]+)\s*:/g)].map(m => m[1]!),
    ]);
    const read = [...stripComments(LAYER).matchAll(/var\(\s*(--ah-[\w-]+)/g)].map(m => m[1]!);
    expect(read.length).toBeGreaterThan(10);
    expect(read.filter(name => !declared.has(name))).toEqual([]);
  });
});

// --------------------------------------------------- portable subset --

describe('portable subset admits the kit', () => {
  it('the allowlist names every class the kit defines (anti-vacuity: at least 40)', () => {
    const classes = kitClassesInCss();
    expect(classes.length).toBeGreaterThanOrEqual(40);
    expect(classes.filter(c => !FEEDBACK_PORTABLE_SUBSET.kitClasses.includes(c))).toEqual([]);
    for (const state of [
      'aria-selected',
      'aria-pressed',
      'aria-sort',
      'aria-expanded',
      'aria-label',
    ]) {
      expect(FEEDBACK_PORTABLE_SUBSET.aria).toHaveProperty(state);
    }
  });

  it('a form using every kit class and ARIA state validates as portable', () => {
    const html = everyKitClassForm();
    const report = validate(html);
    expect(report.violations).toEqual([]);
    expect(report.conforms).toBe(true);
    // Anti-vacuity: the form really holds each class.
    const { window } = new JSDOM(html);
    for (const cls of FEEDBACK_PORTABLE_SUBSET.kitClasses) {
      expect(window.document.getElementsByClassName(cls).length, cls).toBeGreaterThan(0);
    }
  });

  it('adding an external script makes it non-portable, with the script reported at its line', () => {
    const html = everyKitClassForm().replace(
      '</form>',
      '</form>\n<script src="https://example.com/x.js">\n</script>',
    );
    const report = validate(html);
    expect(report.conforms).toBe(false);
    expect(report.violations).toHaveLength(1);
    const [violation] = report.violations;
    expect(violation).toMatchObject({
      file: 'index.html',
      kind: 'element',
      name: 'script',
      detail: 'src https://example.com/x.js: not a file of the content directory',
    });
    expect(html.split('\n')[violation!.line - 1]).toContain(
      '<script src="https://example.com/x.js">',
    );
  });

  it('negative controls: a disallowed property, selector, element, handler and old class are reported', () => {
    const report = validate(
      form(
        `<div class="ah-callout ah-danger" onclick="x()">x</div>
         <iframe src="a.html"></iframe>
         <div style="position: absolute; color: var(--text-primary)">y</div>`,
        `<style>
  .a:hover { color: var(--ah-text); }
  @media (max-width: 10px) { .b { display: block; } }
  .c { background: url(x.png); display: contents; }
</style>`,
      ),
    );
    const found = report.violations.map(
      v => `${v.kind}:${v.name}${v.detail ? `(${v.detail})` : ''}`,
    );
    expect(found).toEqual(
      expect.arrayContaining([
        'class:ah-danger',
        'attribute:onclick',
        'element:iframe',
        'property:position',
        'value:color(var(--text-primary))',
        'selector:.a:hover',
        'at-rule:@media',
        'property:background',
        'value:display(contents)',
      ]),
    );
    expect(report.violations.every(v => v.line > 0)).toBe(true);
  });

  it('admits only the kit’s own stylesheet and helper in the head', () => {
    const foreign = validate(
      form(
        '',
        '<script src="https://cdn.example/lib.js"></script><link rel="stylesheet" href="mine.css" />',
      ),
    );
    expect(foreign.violations.map(v => v.name)).toEqual(['script', 'link']);
    expect(isPortableSelector('form > .ah-card p#x')).toBe(true);
    expect(isPortableSelector('a[href]')).toBe(false);
  });

  it('the templates validate: each gives its declared verdict and the reasons', () => {
    const expected: Record<string, string[]> = {
      // Markup only: the template to start from.
      'portable-decision': [],
      // A live chart on a slider: an inline script, portable (AFB-AREQ6).
      'chart-with-control': [],
      // Nested preview pages scaled by a script.
      'compare-designs': [
        'property:position',
        'property:overflow',
        'property:aspect-ratio',
        'property:position',
        'property:top',
        'property:left',
        'property:transform-origin',
        'property:pointer-events',
        'element:iframe',
        'element:iframe',
        'element:iframe',
      ],
      'confirm-diff-diagram': [
        'property:position',
        'property:overflow',
        'property:aspect-ratio',
        'property:position',
        'property:top',
        'property:left',
        'property:transform-origin',
        'element:iframe',
      ],
      // A video from the content directory: portable (AFB-AREQ6).
      'notice-video': [],
    };
    expect(templateNames().sort()).toEqual(Object.keys(expected).sort());
    for (const [name, reasons] of Object.entries(expected)) {
      const report = validate(template(name));
      expect(
        report.violations.map(v => `${v.kind}:${v.name}`),
        name,
      ).toEqual(reasons);
      expect(report.conforms, name).toBe(reasons.length === 0);
    }
  });

  it('the portable template renders its declared chart and submits with no script of its own', async () => {
    const page = open(template('portable-decision'));
    await page.flush();
    expect(page.document.querySelectorAll('figure[data-ah-chart] svg rect').length).toBe(4);
    const submit = page.document.querySelector('[data-ah-submit]') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    const choice = page.document.querySelector(
      '[name="retentionDays"][value="90"]',
    ) as HTMLInputElement;
    choice.checked = true;
    choice.dispatchEvent(new page.dom.window.Event('change', { bubbles: true }));
    submit.click();
    await page.flush();
    expect(page.submits()[0]!.payload!.response).toEqual({ retentionDays: 90, note: '' });
  });
});

// --------------------------------------- audio and safe SVG (UIK-M2c) --

describe('uik_m2c_portable_subset_admits_audio_and_safe_svg (AFB-AREQ7)', () => {
  const svgPage = (svg: string) => form(`<form class="ah-stack"><figure>${svg}</figure></form>`);

  it('the notice-audio and inline-svg-diagram fixtures validate as portable', () => {
    for (const name of ['notice-audio', 'inline-svg-diagram']) {
      const report = validate(fixture(name));
      expect(report.violations, name).toEqual([]);
      expect(report.conforms, name).toBe(true);
    }
  });

  it('anti-vacuity: the fixtures hold the media and every element and attribute of the safe SVG subset', () => {
    const audio = new JSDOM(fixture('notice-audio')).window.document;
    expect(audio.querySelectorAll('audio').length).toBeGreaterThanOrEqual(3);
    expect(audio.querySelectorAll('audio > source').length).toBeGreaterThanOrEqual(3);
    expect(audio.querySelector('audio[src]')).not.toBeNull();
    expect(audio.querySelector('source[src^="data:audio/"]')).not.toBeNull();

    const doc = new JSDOM(fixture('inline-svg-diagram')).window.document;
    const svg = doc.querySelector('svg')!;
    expect(svg.namespaceURI).toBe('http://www.w3.org/2000/svg');
    const inSvg = [svg, ...svg.querySelectorAll('*')];
    const tags = new Set(inSvg.map(el => el.localName));
    const names = new Set(inSvg.flatMap(el => [...el.attributes].map(a => a.name)));
    expect(FEEDBACK_PORTABLE_SUBSET.svg.elements.filter(t => !tags.has(t))).toEqual([]);
    expect(FEEDBACK_PORTABLE_SUBSET.svg.attributes.filter(a => !names.has(a))).toEqual([]);
    // The parser keeps the camelCase names the allowlist uses.
    expect(tags.has('clipPath')).toBe(true);
    expect(names.has('viewBox')).toBe(true);
    // An SVG file of the content directory and a data: SVG through img.
    expect(doc.querySelector('img[src$=".svg"]')).not.toBeNull();
    expect(doc.querySelector('img[src^="data:image/svg+xml"]')).not.toBeNull();
  });

  it('the fixtures still collect and submit through the kit', async () => {
    const page = open(fixture('inline-svg-diagram'));
    await page.flush();
    const choice = page.document.querySelector(
      '[name="topology"][value="shared"]',
    ) as HTMLInputElement;
    choice.checked = true;
    choice.dispatchEvent(new page.dom.window.Event('change', { bubbles: true }));
    (page.document.querySelector('[data-ah-submit]') as HTMLButtonElement).click();
    await page.flush();
    expect(page.submits()[0]!.payload!.response).toEqual({ topology: 'shared' });
  });

  it('the allowlist JSON names audio, svg and what svg forbids', () => {
    const json = JSON.parse(
      readFileSync(join(FEEDBACK_KIT_DIR, 'feedback-portable-subset.json'), 'utf8'),
    ) as FeedbackPortableSubset;
    expect(json.elements).toEqual(expect.arrayContaining(['audio', 'source', 'svg']));
    expect(json.elementAttributes['audio']).toEqual(['controls', 'preload', 'muted', 'loop']);
    expect(json.svg.elements).toContain('clipPath');
    expect(json.svg.forbidden).toEqual(
      expect.arrayContaining(['script', 'foreignObject', 'animate*', 'set', 'filter', 'image']),
    );
  });

  it('negative controls: external or script media sources are reported', () => {
    const report = validate(
      form(`<form>
  <audio controls src="https://example.com/a.mp3"></audio>
  <audio controls><source src="javascript:alert(1)" /></audio>
  <audio controls><source src="//cdn.example/a.ogg" /><source src="../outside.ogg" /></audio>
  <audio controls preload="eager" autoplay></audio>
  <audio src="data:text/html,x"></audio>
  <div><source src="a.ogg" /></div>
  <img src="https://example.com/d.svg" alt="" />
</form>`),
    );
    expect(reasons(report)).toEqual([
      'attribute:src(not a file of the content directory)',
      'attribute:src(not a file of the content directory)',
      'attribute:src(not a file of the content directory)',
      'attribute:src(leaves the content directory)',
      'attribute:preload(eager)',
      'attribute:autoplay',
      'attribute:src(not a file of the content directory)',
      'element:source(outside audio or video)',
      'attribute:src(not a file of the content directory)',
    ]);
    expect(report.violations.every(v => v.line > 0)).toBe(true);
  });

  it('negative controls: each forbidden SVG construct is one violation, at its line', () => {
    const cases: Array<[string, string[]]> = [
      [
        '<svg><foreignObject><div onclick="x()">html</div></foreignObject></svg>',
        ['element:foreignObject(forbidden in svg)'],
      ],
      ['<svg><script>alert(1)</script></svg>', ['element:script(forbidden in svg)']],
      [
        '<svg><filter id="f"><feGaussianBlur stdDeviation="2" /></filter></svg>',
        ['element:filter(forbidden in svg)'],
      ],
      [
        '<svg onclick="x()"><rect width="1" height="1" /></svg>',
        ['attribute:onclick(event handler)'],
      ],
      [
        '<svg><rect onload="x()" width="1" height="1" /></svg>',
        ['attribute:onload(event handler)'],
      ],
      [
        '<svg><image href="https://example.com/x.png" /></svg>',
        ['element:image(forbidden in svg)'],
      ],
      [
        '<svg><rect xlink:href="https://example.com/x" /></svg>',
        ['attribute:xlink:href(external reference)'],
      ],
      [
        '<svg><rect><animate attributeName="x" /><animateTransform /></rect><set /></svg>',
        [
          'element:animate(forbidden in svg)',
          'element:animateTransform(forbidden in svg)',
          'element:set(forbidden in svg)',
        ],
      ],
      ['<svg><use href="#a" /></svg>', ['element:use(forbidden in svg)']],
      ['<svg><style>rect { fill: red }</style></svg>', ['element:style(forbidden in svg)']],
      ['<svg><title>t</title></svg>', ['element:title(not in the safe SVG subset)']],
      [
        '<svg><rect fill="url(https://example.com/p.svg#g)" /></svg>',
        ['attribute:fill(url() outside the page)'],
      ],
      ['<svg><rect style="fill: red" /></svg>', ['attribute:style']],
      ['<svg role="button"></svg>', ['attribute:role(button)']],
      ['<svg xmlns="https://example.com/ns"></svg>', ['attribute:xmlns(https://example.com/ns)']],
    ];
    for (const [svg, expected] of cases) {
      const html = svgPage(`\n${svg}`);
      const report = validate(html);
      expect(reasons(report), svg).toEqual(expected);
      expect(report.conforms, svg).toBe(false);
      for (const v of report.violations) {
        expect(html.split('\n')[v.line - 1], svg).toContain(
          `<${v.kind === 'element' ? v.name : 'svg'}`,
        );
      }
    }
  });

  it('negative control: a safe svg with a fragment url() validates', () => {
    const report = validate(
      svgPage('<svg viewBox="0 0 10 10"><g><rect width="5" height="5" fill="url(#p)" /></g></svg>'),
    );
    expect(report.violations).toEqual([]);
  });

  it('falsifiers: the verdicts depend on audio, svg and the forbidden list', () => {
    const without = (
      change: (s: FeedbackPortableSubset) => void,
    ): Readonly<FeedbackPortableSubset> => {
      const copy = JSON.parse(JSON.stringify(FEEDBACK_PORTABLE_SUBSET)) as FeedbackPortableSubset;
      change(copy);
      return copy;
    };
    const noAudio = without(s => (s.elements = s.elements.filter(e => e !== 'audio')));
    expect(reasons(validate(fixture('notice-audio'), 'index.html', noAudio))).toContain(
      'element:audio',
    );
    const noSvg = without(s => (s.elements = s.elements.filter(e => e !== 'svg')));
    expect(reasons(validate(fixture('inline-svg-diagram'), 'index.html', noSvg))).toEqual([
      'element:svg',
    ]);
    const admitsForeign = without(s => s.svg.elements.push('foreignObject'));
    expect(
      reasons(
        validate(
          svgPage('<svg><foreignObject></foreignObject></svg>'),
          'index.html',
          admitsForeign,
        ),
      ),
    ).toEqual([]);
  });
});

// ------------------------------------------- video and author script --

/**
 * UIK-M2b, "uik_m2b_portable_subset_admits_video_and_local_script"
 * (specs/Agent-Feedback.md AFB-AREQ6): `<video>`/`<source>` from the content
 * directory and inline or content-directory `<script>` are portable; external
 * script and media URLs, disallowed CSS and unknown `ah-` classes are not.
 */
describe('uik_m2b_portable_subset_admits_video_and_local_script', () => {
  const kinds = (report: PortableReport) =>
    report.violations.map(v => `${v.kind}:${v.name}${v.detail ? `(${v.detail})` : ''}`);

  /** A form with a video (every media attribute), an inline and a local script. */
  const videoAndScriptForm = () =>
    form(
      `<form class="ah-stack">
  <figure>
    <video controls muted loop playsinline autoplay width="480" height="270" poster="assets/poster.png">
      <source src="assets/demo.webm" type="video/webm" />
      <source src="data:video/mp4;base64,AAAA" type="video/mp4" />
    </video>
    <figcaption>A recording.</figcaption>
  </figure>
  <video src="assets/demo.webm" poster="data:image/png;base64,AAAA" controls></video>
  <output id="n">0</output>
  <button type="submit" data-ah-submit>Go</button>
</form>
<script src="js/app.js"></script>
<script type="application/json" id="data">{"n": 1}</script>
<script>
  document.getElementById('n').textContent = '1';
</script>`,
      '<script>window.ready = true;</script>',
    );

  it('vacuity guard: notice-video and a video + inline/local script form are portable with no violations', () => {
    const video = template('notice-video');
    expect(video).toContain('<video');
    const videoReport = validate(video);
    expect(videoReport.violations).toEqual([]);
    expect(videoReport.conforms).toBe(true);

    const html = videoAndScriptForm();
    const { window } = new JSDOM(html);
    // Anti-vacuity: the form really holds the elements and attributes under test.
    expect(window.document.querySelectorAll('video').length).toBe(2);
    expect(window.document.querySelectorAll('video > source').length).toBe(2);
    expect(window.document.querySelectorAll('script:not([src])').length).toBe(3);
    expect(window.document.querySelectorAll('script[src="js/app.js"]').length).toBe(1);
    for (const attr of ['controls', 'muted', 'loop', 'playsinline', 'autoplay', 'poster']) {
      expect(window.document.querySelector(`video[${attr}]`), attr).not.toBeNull();
    }
    const report = validate(html);
    expect(report.violations).toEqual([]);
    expect(report.conforms).toBe(true);
  });

  it('negative control: an external <script src="https://example.com/x.js"> is a script-source violation', () => {
    const report = validate(form('<p>x</p><script src="https://example.com/x.js"></script>'));
    expect(report.conforms).toBe(false);
    expect(report.violations).toHaveLength(1);
    expect(report.violations[0]).toMatchObject({
      kind: 'element',
      name: 'script',
      detail: 'src https://example.com/x.js: not a file of the content directory',
    });
    expect(report.violations[0]!.line).toBeGreaterThan(0);
  });

  it('rejects every script source outside the content directory', () => {
    for (const src of [
      'https://example.com/x.js',
      'http://example.com/x.js',
      '//example.com/x.js',
      '/x.js',
      '../x.js',
      'js/../../x.js',
      'data:text/javascript,alert(1)',
      'javascript:alert(1)',
    ]) {
      const report = validate(form(`<script src="${src}"></script>`));
      expect(kinds(report), src).toEqual([
        expect.stringMatching(
          new RegExp(`^element:script\\(src ${src.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}: `),
        ),
      ]);
    }
    // A module or an unknown type, and attributes beyond src and type, stay outside.
    expect(kinds(validate(form('<script type="module">x()</script>')))).toEqual([
      'attribute:type(module)',
    ]);
    expect(kinds(validate(form('<script src="a.js" async></script>')))).toEqual([
      'attribute:async',
    ]);
  });

  it('rejects external video and poster sources and a source outside audio or video', () => {
    const report = validate(
      form(`<video src="https://example.com/v.webm" poster="//example.com/p.png" controls>
  <source src="https://example.com/v.mp4" type="video/mp4" />
  <source src="data:text/html,x" />
</video>
<source src="a.webm" />`),
    );
    expect(kinds(report)).toEqual([
      'attribute:src(not a file of the content directory)',
      'attribute:poster(not a file of the content directory)',
      'attribute:src(not a file of the content directory)',
      'attribute:src(not a file of the content directory)',
      'element:source(outside audio or video)',
    ]);
    expect(report.violations.every(v => v.line > 0)).toBe(true);
  });

  it('a scripted form still reports disallowed CSS and unknown ah- classes', () => {
    const report = validate(
      form(
        `<div class="ah-callout ah-danger" style="position: fixed">x</div>
<video src="a.webm" class="ah-video" controls></video>
<script>x()</script>`,
        '<style>.a:hover { color: red; } .b { transition: none; }</style>',
      ),
    );
    expect(kinds(report)).toEqual(
      expect.arrayContaining([
        'class:ah-danger',
        'property:position',
        'class:ah-video',
        'selector:.a:hover',
        'property:transition',
      ]),
    );
    expect(kinds(report).some(k => k.startsWith('element:'))).toBe(false);
  });

  it('falsifying mutations: an allowlist without video, or without script, rejects them', () => {
    const without = (element: string) => ({
      ...FEEDBACK_PORTABLE_SUBSET,
      elements: FEEDBACK_PORTABLE_SUBSET.elements.filter(e => e !== element),
    });
    const check = (html: string, subset = FEEDBACK_PORTABLE_SUBSET) => {
      const { window } = new JSDOM(html);
      return validatePortableForm(window.document, { source: html }, subset);
    };
    const video = template('notice-video');
    expect(check(video).conforms).toBe(true);
    expect(kinds(check(video, without('video')))).toEqual(['element:video']);
    const scripted = form('<p id="p">x</p><script>p.textContent = "y";</script>');
    expect(check(scripted).conforms).toBe(true);
    expect(kinds(check(scripted, without('script')))).toEqual(['element:script', 'element:script']);
  });
});

// ------------------------------------------------- legacy names gone --

/** The names the rename removed (UI-Kit.md § Tones, § Compatibility), as patterns. */
const LEGACY = [
  { name: '--ah-success', re: /--ah-success(?![\w-])/ },
  { name: '--ah-error', re: /--ah-error(?![\w-])/ },
  { name: '--ah-warning', re: /--ah-warning(?![\w-])/ },
  { name: '--ah-active', re: /--ah-active(?![\w-])/ },
  { name: 'ah-warning', re: /(?<![\w-])ah-warning(?![\w-])/ },
  { name: 'ah-danger', re: /(?<![\w-])ah-danger(?![\w-])/ },
  { name: 'ah-success', re: /(?<![\w-])ah-success(?![\w-])/ },
  { name: 'button.ah-primary', re: /(?<![\w-])ah-primary(?![\w-])/ },
  { name: 'button.ah-danger', re: /button\.ah-danger(?![\w-])/ },
];
const SCANNED = ['assets/feedback-kit', 'assets/ui-kit', 'webui/shared/src/lib', 'ah-lib/guides'];
const TEXT = new Set([
  '.css',
  '.js',
  '.mjs',
  '.ts',
  '.tsx',
  '.md',
  '.html',
  '.json',
  '.svg',
  '.txt',
]);

function filesUnder(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...filesUnder(path));
    else if (TEXT.has(extname(entry.name))) out.push(path);
  }
  return out;
}

/** `path: name` for each legacy name found in `text`. */
function legacyIn(path: string, text: string): string[] {
  return LEGACY.filter(({ re }) => re.test(text)).map(({ name }) => `${path}: ${name}`);
}

describe('legacy kit names are gone', () => {
  it('no scanned file names one, and each scanned directory was read (anti-vacuity)', () => {
    const found: string[] = [];
    const read: Record<string, number> = {};
    for (const dir of SCANNED) {
      const files = filesUnder(join(ROOT, dir));
      read[dir] = files.length;
      for (const file of files)
        found.push(...legacyIn(relative(ROOT, file), readFileSync(file, 'utf8')));
    }
    for (const dir of SCANNED) expect(read[dir], dir).toBeGreaterThan(0);
    expect(read['assets/feedback-kit']).toBeGreaterThanOrEqual(8);
    expect(found).toEqual([]);
  });

  it('the kit CSS defines no alias for them', () => {
    for (const css of [KIT_CSS, DOCUMENT_BUILD, LAYER, FOUNDATION]) {
      const declared = [...stripComments(css).matchAll(/(--ah-[\w-]+)\s*:/g)].map(m => m[1]!);
      expect(
        declared.filter(name =>
          ['--ah-success', '--ah-error', '--ah-warning', '--ah-active'].includes(name),
        ),
      ).toEqual([]);
      expect(stripComments(css)).not.toMatch(/\.ah-(warning|danger|success|primary)(?![\w-])/);
    }
  });

  it('falsifier: re-adding --ah-warning to the kit CSS is found', () => {
    const mutated = KIT_CSS.replace(':root {', ':root {\n  --ah-warning: var(--ah-tone-waiting);');
    expect(legacyIn('feedback-kit.css', mutated)).toEqual(['feedback-kit.css: --ah-warning']);
  });

  it('negative control: the tone names that replaced them are not mistaken for them', () => {
    expect(
      legacyIn(
        'x',
        '--ah-tone-warning ah-tone-success ah-btn-danger ah-btn-primary --ah-tone-error',
      ),
    ).toEqual([]);
  });
});

// ----------------------------------------- stored forms with old names --

describe('a stored form with an old name still renders', () => {
  it('renders, collects and submits; the old names match no kit rule', async () => {
    const page = open(
      form(`<form class="ah-stack">
        <div class="ah-callout ah-danger" id="old-callout">Careful</div>
        <p id="old-var" style="color: var(--ah-warning)">Warm</p>
        <input name="replicas" type="number" value="3" />
        <div class="ah-actions">
          <button type="button" class="ah-danger" name="approved" value="false" data-ah-type="boolean" data-ah-submit data-ah-secondary>No</button>
          <button type="submit" class="ah-primary" name="approved" value="true" data-ah-type="boolean" data-ah-submit>Yes</button>
        </div></form>`),
    );
    await page.flush();
    (page.document.querySelector('[value="true"]') as HTMLButtonElement).click();
    await page.flush();
    expect(page.submits()[0]!.payload!.response).toEqual({ replicas: 3, approved: true });
    // No rule of the kit selects the old classes, and no token of the old
    // name exists: the elements fall back to the kit's neutral colours
    // (computed in a browser by the visual check).
    const rules = [...page.document.styleSheets].flatMap(sheet => [...sheet.cssRules]);
    const selectors = rules.map(rule => (rule as CSSStyleRule).selectorText ?? '').join('\n');
    expect(selectors).toMatch(/\.ah-callout/);
    expect(selectors).not.toMatch(/\.ah-(danger|primary|warning)(?![\w-])/);
    expect(KIT_CSS).not.toMatch(/--ah-warning\s*:/);
  });
});

// ------------------------------------------------- theme while open --

describe('open form follows a theme switch (the page side)', () => {
  const daylight = { '--ah-action': '#1f883d', '--ah-page': '#ffffff' };

  it('applies ah.feedback.theme after init: base, id and tokens, replacing the previous ones', async () => {
    const page = open(form('<button data-ah-submit>Go</button>'));
    await page.parentSays('ah.feedback.init', {
      theme: 'dark',
      themeId: 'dark',
      tokens: { '--ah-action': '#8ff5ff', '--ah-brand': '#8ff5ff' },
    });
    const root = page.document.documentElement;
    expect(root.style.getPropertyValue('--ah-action')).toBe('#8ff5ff');
    const seen: unknown[] = [];
    page.dom.window.eval(
      'AhFeedback.onTheme(t => window.__themes = (window.__themes || []).concat([t]))',
    );
    await page.parentSays('ah.feedback.theme', {
      theme: 'light',
      themeId: 'daylight',
      tokens: daylight,
    });
    expect(root.getAttribute('data-theme')).toBe('light');
    expect(root.getAttribute('data-theme-id')).toBe('daylight');
    expect(root.style.getPropertyValue('--ah-action')).toBe('#1f883d');
    // A token the new theme does not send is the kit's own again, not the old theme's.
    expect(root.style.getPropertyValue('--ah-brand')).toBe('');
    seen.push(...(page.dom.window as unknown as { __themes: unknown[] }).__themes);
    expect(seen).toEqual([{ theme: 'light', themeId: 'daylight', tokens: daylight }]);
    expect(page.dom.window.eval('AhFeedback.context().themeId')).toBe('daylight');
    // The form keeps working.
    (page.document.querySelector('[data-ah-submit]') as HTMLButtonElement).click();
    await page.flush();
    expect(page.submits()).toHaveLength(1);
  });

  it('ignores a theme before init, from a frame it embeds, and with bad token values', async () => {
    const page = open(form('<iframe src="about:blank"></iframe>'));
    const root = page.document.documentElement;
    await page.parentSays('ah.feedback.theme', { theme: 'light', tokens: daylight });
    expect(root.getAttribute('data-theme')).toBeNull();
    await page.parentSays('ah.feedback.init', { theme: 'dark' });
    const nested = (page.document.querySelector('iframe') as HTMLIFrameElement).contentWindow;
    await page.parentSays('ah.feedback.theme', { theme: 'light', tokens: daylight }, nested);
    expect(root.getAttribute('data-theme')).toBe('dark');
    await page.parentSays('ah.feedback.theme', {
      theme: 'light',
      tokens: { '--ah-action': 'red; background: url(x)', '--ah-page': '#fff' },
    });
    expect(root.style.getPropertyValue('--ah-action')).toBe('');
    expect(root.style.getPropertyValue('--ah-page')).toBe('#fff');
  });

  it('negative control: a page that ignores the message keeps its opening theme and still submits', async () => {
    // A hand-written page (no kit helper): it reads init once and nothing else.
    const page = open(`<!doctype html><html><body><button id="go">Go</button><script>
      var opened = null;
      window.addEventListener('message', function (e) {
        var m = e.data;
        if (m && m.type === 'ah.feedback.init' && opened === null) {
          opened = m.payload.theme;
          document.documentElement.setAttribute('data-theme', opened);
        }
      });
      document.getElementById('go').addEventListener('click', function () {
        window.parent.postMessage({ protocol: 'ah.feedback.v1', version: '1.0.0', type: 'ah.feedback.submit', feedbackId: '${FEEDBACK_ID}', payload: { response: { ok: true } } }, '*');
      });
    </script></body></html>`);
    await page.parentSays('ah.feedback.init', { theme: 'dark' });
    await page.parentSays('ah.feedback.theme', { theme: 'light', tokens: daylight });
    expect(page.document.documentElement.getAttribute('data-theme')).toBe('dark');
    (page.document.getElementById('go') as HTMLButtonElement).click();
    await page.flush();
    expect(page.submits()[0]!.payload!.response).toEqual({ ok: true });
  });
});

// ------------------------------------------------- own script runs --

describe('a question form’s own script still runs (jsdom)', () => {
  it('chart-with-control: its script draws with the kit, it is portable, and it submits typed', async () => {
    // Inline author script is inside the portable subset (AFB-AREQ6).
    const report = validate(template('chart-with-control'));
    expect(report.violations).toEqual([]);
    expect(report.conforms).toBe(true);
    const page = open(template('chart-with-control'));
    // The page's script drew through the kit's chart (the shared module).
    expect(page.document.querySelectorAll('#plot svg path[data-series]').length).toBe(2);
    expect(page.document.querySelector('#plot .ah-chart-legend')).not.toBeNull();
    const slider = page.document.getElementById('budget') as HTMLInputElement;
    slider.value = '1536';
    slider.dispatchEvent(new page.dom.window.Event('input', { bubbles: true }));
    expect(page.document.querySelector('[data-marker]')!.getAttribute('data-marker')).toBe('1536');
    (page.document.querySelector('[data-ah-submit]') as HTMLButtonElement).click();
    await page.flush();
    expect(page.submits()[0]!.payload!.response).toEqual({ memoryBudgetMb: 1536, note: '' });
  });
});
