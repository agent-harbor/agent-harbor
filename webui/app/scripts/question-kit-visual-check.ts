/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Question Kit's browser checks (plan
 * milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M2), run by
 * `scripts/test-question-kit-visual.sh`:
 *
 * 1. "feedback kit templates render unchanged": each template is rendered
 *    with the kit of BEFORE_REV (the feedback kit before UIK-M2) and with
 *    this tree's, in Neon Cyan and Figma Clean. Each capture must be
 *    non-blank and each pair must submit the same typed values. The
 *    differences are written as a report (diff images, the changed bands and
 *    the elements in them) for a visual check against the foundation's
 *    intended changes, and this tree's captures must equal the pinned
 *    baseline (scripts/question-kit-baseline/) pixel for pixel, up to the
 *    raster's rounding, when the browser is the one that pinned it
 *    (`--update-baseline` pins them).
 * 2. "open form follows a theme switch": in the WebUI's frame (story
 *    Components/TaskDetails/FeedbackFormFrame), switching Neon Cyan to
 *    Daylight changes the open form's submit fill to Daylight's
 *    --action-primary, with no reload; a page that ignores the message keeps
 *    its opening theme and still submits (negative control).
 * 5. "a stored form with an old name still renders": a form using
 *    --ah-warning, ah-danger and ah-primary renders, those elements take the
 *    neutral look of the same element without the old name, and it submits.
 * 6. "a question form's own script still runs": chart-with-control in the
 *    sandboxed frame runs its script (draws and redraws its chart through
 *    the kit), its submit is the kit's as in a script-free form, and it
 *    submits (its portable false verdict is question-kit.test.ts's).
 *
 * Usage: npx tsx scripts/question-kit-visual-check.ts --storybook-url <url> --out <dir>
 *        [--update-baseline] [--skip-storybook | --only-storybook]
 * Everything is logged to <dir>/question-kit-visual-check.log.
 */

import { execFileSync } from 'node:child_process';
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { chromium, type Browser, type Frame, type Page } from 'playwright';

import { THEMES } from '../../shared/src/lib/themes';
import { resolveKitTokens } from './ui-kit/build';

const here = resolve(fileURLToPath(import.meta.url), '..');
const ROOT = resolve(here, '../../..');
const APP_CSS = readFileSync(resolve(here, '../src/app.css'), 'utf8');
/**
 * This tree's template captures, pinned (`--update-baseline`), and the
 * browser that pinned them (environment.json).
 */
const BASELINE = join(here, 'question-kit-baseline');
/**
 * Two captures of the same page are equal when no channel of any pixel
 * differs by more than this: the software raster rounds an anti-aliased
 * corner's edge pixel either way between page loads (measured on
 * 2026-12-17: up to 16 pixels a page, each by 1 or 2 in one channel), and a
 * colour, size or layout change a stylesheet makes moves far more.
 */
const RASTER_TOLERANCE = 2;
/** The feedback kit before UIK-M2 (UIK-M1's tip on agents). */
const BEFORE_REV = process.env['QUESTION_KIT_BEFORE_REV'] ?? '231c4850df';

const arg = (name: string): string | undefined => {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
};
const STORYBOOK = (arg('--storybook-url') ?? 'http://localhost:6098').replace(/\/$/, '');
const OUT = resolve(arg('--out') ?? 'question-kit-visual');
const UPDATE_BASELINE = process.argv.includes('--update-baseline');
const SKIP_STORYBOOK = process.argv.includes('--skip-storybook');
/** Only the checks in the WebUI's frame (while iterating on them). */
const ONLY_STORYBOOK = process.argv.includes('--only-storybook');
const LOG = join(OUT, 'question-kit-visual-check.log');

function log(line: string): void {
  appendFileSync(LOG, `${new Date().toISOString()} ${line}\n`);
}
const failures: string[] = [];
function check(ok: boolean, what: string): void {
  log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
  if (!ok) failures.push(what);
}

/** Neon Cyan and Figma Clean: the registry's `dark` and `light`. */
const BASE_THEMES = ['dark', 'light'] as const;

// ------------------------------------------------------ static kit server --

type Variant = 'before' | 'after';

const CONTENT_TYPES: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.webm': 'video/webm',
  '.png': 'image/png',
};

function fileAt(variant: Variant, path: string): Buffer | null {
  try {
    if (variant === 'after') return readFileSync(join(ROOT, path));
    return execFileSync('git', ['-C', ROOT, 'show', `${BEFORE_REV}:${path}`], {
      maxBuffer: 64 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'ignore'],
    });
  } catch {
    return null;
  }
}

function templatesOf(variant: Variant): string[] {
  const dir = 'assets/feedback-kit/templates';
  if (variant === 'after') {
    return readdirSync(join(ROOT, dir)).filter(n => statSync(join(ROOT, dir, n)).isDirectory());
  }
  return execFileSync('git', ['-C', ROOT, 'ls-tree', '--name-only', `${BEFORE_REV}:${dir}`], {
    encoding: 'utf8',
  })
    .split('\n')
    .filter(Boolean);
}

/** A stored form written for kit 1: the old status token, callout and button names. */
const OLD_NAMES_PAGE = `<!doctype html><html lang="en"><head><meta charset="utf-8" />
<link rel="stylesheet" href="/api/v1/feedback-kit.css" />
<script src="/api/v1/feedback-client.js"></script></head><body>
<form class="ah-stack">
  <div class="ah-callout ah-danger" id="old-callout">Careful: an old callout modifier.</div>
  <div class="ah-callout" id="plain-callout">A plain callout.</div>
  <div class="ah-callout ah-tone-error" id="tone-callout">A tone callout.</div>
  <p id="old-var" style="color: var(--ah-warning)">Text in an old status token.</p>
  <p id="plain-text">Plain text.</p>
  <input name="replicas" type="number" value="3" />
  <div class="ah-actions">
    <button type="button" id="plain-button">Plain</button>
    <button type="button" class="ah-danger" id="old-danger" name="approved" value="false" data-ah-type="boolean" data-ah-submit data-ah-secondary>No</button>
    <button type="submit" class="ah-primary" id="old-primary" name="approved" value="true" data-ah-type="boolean" data-ah-submit>Yes</button>
  </div>
</form></body></html>`;

async function serve(variant: Variant): Promise<{ server: Server; base: string }> {
  const server = createServer((req, res) => {
    const path = decodeURIComponent((req.url ?? '').split('?')[0] ?? '');
    let body: Buffer | null = null;
    let type = 'text/plain; charset=utf-8';
    const kit = /^\/api\/v1\/(feedback-kit\.css|feedback-client\.js)$/.exec(path);
    const content = /^\/api\/v1\/tasks\/[^/]+\/feedback\/([^/]+)\/content\/(.*)$/.exec(path);
    if (kit) {
      body = fileAt(variant, `assets/feedback-kit/${kit[1]}`);
      type = CONTENT_TYPES[extname(kit[1]!)]!;
    } else if (content && content[1] === 'fb-old-names' && variant === 'after') {
      body = Buffer.from(OLD_NAMES_PAGE);
      type = CONTENT_TYPES['.html']!;
    } else if (content && !content[2]!.split('/').includes('..')) {
      const rest =
        content[2] === '' || content[2]!.endsWith('/') ? `${content[2]}index.html` : content[2]!;
      body = fileAt(variant, `assets/feedback-kit/templates/${content[1]}/${rest}`);
      type = CONTENT_TYPES[extname(rest)] ?? 'application/octet-stream';
    }
    if (!body) {
      res.writeHead(404);
      res.end('not found');
      return;
    }
    res.writeHead(200, { 'Content-Type': type });
    res.end(body);
  });
  await new Promise<void>(done => server.listen(0, '127.0.0.1', done));
  return { server, base: `http://127.0.0.1:${(server.address() as AddressInfo).port}` };
}

// --------------------------------------------------------------- helpers --

/** Records what the page posts to its parent (itself, at the top level). */
const RECORD_POSTS = `
  window.__sent = [];
  window.addEventListener('message', function (e) {
    var d = e.data;
    if (d && d.protocol === 'ah.feedback.v1' && d.type !== 'ah.feedback.init') window.__sent.push(d);
  });`;

/**
 * A page with the helper tsx's keepNames expects: it wraps a named function
 * inside a page.evaluate callback in __name(), which the page lacks (defined
 * as a string so it is not itself transformed).
 */
async function newPage(
  browser: Browser,
  options: Parameters<Browser['newPage']>[0] = {},
): Promise<Page> {
  const page = await browser.newPage(options);
  await page.addInitScript('globalThis.__name = globalThis.__name || (fn => fn);');
  return page;
}

async function settle(page: Page | Frame): Promise<void> {
  await page.evaluate(async () => {
    await document.fonts.ready;
    // Time-based animations only: a scroll-driven one (the submit row's
    // fade) never finishes.
    await Promise.all(
      document
        .getAnimations()
        .filter(a => a.timeline === document.timeline)
        .map(a => a.finished.catch(() => undefined)),
    );
    await new Promise<void>(done =>
      requestAnimationFrame(() => requestAnimationFrame(() => done())),
    );
  });
}

/** `#rrggbb` as getComputedStyle reports an opaque colour. */
function asComputed(value: string): string {
  const m = /^#([0-9a-f]{6})$/i.exec(value.trim());
  if (!m) return value.trim();
  const [r, g, b] = [0, 2, 4].map(i => parseInt(m[1]!.slice(i, i + 2), 16));
  return `rgb(${r}, ${g}, ${b})`;
}

function kitToken(themeId: string, name: string): string {
  const theme = THEMES.find(t => t.id === themeId);
  if (!theme) throw new Error(`no theme ${themeId} in the registry`);
  return asComputed(resolveKitTokens(APP_CSS, theme, 'feedback')[name]!);
}

interface ImageStats {
  width: number;
  height: number;
  colours: number;
  inked: number;
}

interface ImageDiff {
  sameSize: boolean;
  /** Pixels with a channel differing by more than the tolerance. */
  changed: number;
  /** The largest channel difference anywhere. */
  maxDelta: number;
  total: number;
  bands: Array<[number, number, number, number]>;
  diffPng: string;
}

/** Runs image analysis in a blank page's canvas (no image library needed). */
async function imageTools(browser: Browser) {
  const page = await newPage(browser);
  await page.setContent('<!doctype html><canvas></canvas>');
  const load = `async function load(src) {
      const img = new Image(); img.src = src; await img.decode();
      const c = document.createElement('canvas'); c.width = img.width; c.height = img.height;
      const x = c.getContext('2d'); x.drawImage(img, 0, 0);
      return { w: img.width, h: img.height, d: x.getImageData(0, 0, img.width, img.height).data };
    }`;
  await page.addScriptTag({ content: `window.__load = ${load};` });
  const url = (png: Buffer) => `data:image/png;base64,${png.toString('base64')}`;
  return {
    async stats(png: Buffer): Promise<ImageStats> {
      return page.evaluate(async src => {
        const { w, h, d } = await (
          window as unknown as {
            __load: (s: string) => Promise<{ w: number; h: number; d: Uint8ClampedArray }>;
          }
        ).__load(src);
        const colours = new Set<number>();
        const bg = [d[0], d[1], d[2]];
        let inked = 0;
        for (let i = 0; i < d.length; i += 4) {
          colours.add((d[i]! << 16) | (d[i + 1]! << 8) | d[i + 2]!);
          if (
            Math.abs(d[i]! - bg[0]!) + Math.abs(d[i + 1]! - bg[1]!) + Math.abs(d[i + 2]! - bg[2]!) >
            24
          )
            inked++;
        }
        return { width: w, height: h, colours: colours.size, inked: inked / (w * h) };
      }, url(png));
    },
    async diff(a: Buffer, b: Buffer, tolerance = 0): Promise<ImageDiff> {
      return page.evaluate(
        async ([sa, sb, tol]) => {
          const L = (
            window as unknown as {
              __load: (s: string) => Promise<{ w: number; h: number; d: Uint8ClampedArray }>;
            }
          ).__load;
          const A = await L(sa as string);
          const B = await L(sb as string);
          const w = Math.max(A.w, B.w);
          const h = Math.max(A.h, B.h);
          const c = document.createElement('canvas');
          c.width = w;
          c.height = h;
          const x = c.getContext('2d')!;
          const out = x.createImageData(w, h);
          let changed = 0;
          let maxDelta = 0;
          const rows = new Array<boolean>(h).fill(false);
          const xs: Array<[number, number]> = new Array(h);
          for (let y = 0; y < h; y++) {
            for (let px = 0; px < w; px++) {
              const o = (y * w + px) * 4;
              const inA = px < A.w && y < A.h;
              const inB = px < B.w && y < B.h;
              const ia = (y * A.w + px) * 4;
              const ib = (y * B.w + px) * 4;
              const delta =
                inA && inB
                  ? Math.max(
                      Math.abs(A.d[ia]! - B.d[ib]!),
                      Math.abs(A.d[ia + 1]! - B.d[ib + 1]!),
                      Math.abs(A.d[ia + 2]! - B.d[ib + 2]!),
                    )
                  : 255;
              maxDelta = Math.max(maxDelta, delta);
              const same = delta <= (tol as number);
              if (same) {
                const g = (A.d[ia]! + A.d[ia + 1]! + A.d[ia + 2]!) / 3;
                out.data[o] = out.data[o + 1] = out.data[o + 2] = 128 + g / 4;
              } else {
                changed++;
                rows[y] = true;
                const r = xs[y];
                xs[y] = r ? [Math.min(r[0], px), Math.max(r[1], px)] : [px, px];
                out.data[o] = 255;
                out.data[o + 1] = 0;
                out.data[o + 2] = 64;
              }
              out.data[o + 3] = 255;
            }
          }
          x.putImageData(out, 0, 0);
          // [top, bottom, left, right] of each run of changed rows (gaps under 9 px joined).
          const bands: Array<[number, number, number, number]> = [];
          for (let y = 0; y < h; y++) {
            if (!rows[y]) continue;
            const [l, r] = xs[y]!;
            const last = bands[bands.length - 1];
            if (last && y - last[1] <= 8) {
              last[1] = y;
              last[2] = Math.min(last[2], l);
              last[3] = Math.max(last[3], r);
            } else bands.push([y, y, l, r]);
          }
          return {
            sameSize: A.w === B.w && A.h === B.h,
            changed,
            maxDelta,
            total: w * h,
            bands,
            diffPng: c.toDataURL('image/png'),
          };
        },
        [url(a), url(b), tolerance] as const,
      );
    },
    close: () => page.close(),
  };
}

// ---------------------------------------------- 1: templates, before/after --

/** What each template's check does before submitting, and the press that submits. */
const INTERACTIONS: Record<string, { act: string; submit: string }> = {
  'chart-with-control': {
    act: `const s = document.getElementById('budget'); s.value = '2048'; s.dispatchEvent(new Event('input', { bubbles: true }));`,
    submit: '[data-ah-submit]',
  },
  'compare-designs': {
    act: `const r = document.querySelector('[name="layout"][value="b"]'); r.checked = true; r.dispatchEvent(new Event('change', { bubbles: true }));
          const t = document.querySelector('[name="reason"]'); t.value = 'denser'; t.dispatchEvent(new Event('input', { bubbles: true }));`,
    submit: '[data-ah-submit]',
  },
  'confirm-diff-diagram': {
    act: `const c = document.querySelector('[name="offPeak"]'); c.checked = false; c.dispatchEvent(new Event('change', { bubbles: true }));`,
    submit: 'button[value="true"]',
  },
  'notice-video': {
    act: `const i = document.querySelector('[name="remark"]'); i.value = 'show the ETA'; i.dispatchEvent(new Event('input', { bubbles: true }));`,
    submit: '[data-ah-submit]',
  },
  'portable-decision': {
    act: `const r = document.querySelector('[name="retentionDays"][value="90"]'); r.checked = true; r.dispatchEvent(new Event('change', { bubbles: true }));`,
    submit: '[data-ah-submit]',
  },
};

interface Capture {
  png: Buffer;
  submitted: unknown;
  boxes: Array<{ what: string; top: number; bottom: number; area: number }>;
}

async function captureTemplate(
  browser: Browser,
  base: string,
  template: string,
  theme: (typeof BASE_THEMES)[number],
  viewportHeight = 900,
): Promise<Capture> {
  const page = await newPage(browser, {
    viewport: { width: 720, height: viewportHeight },
    deviceScaleFactor: 1,
    reducedMotion: 'reduce',
  });
  try {
    page.on('pageerror', error => log(`page error (${template}, ${theme}): ${error.message}`));
    await page.addInitScript(RECORD_POSTS);
    await page.goto(`${base}/api/v1/tasks/task-1/feedback/${template}/content/`, {
      waitUntil: 'load',
    });
    // The parent's init, as the WebUI sends its base theme (no host tokens:
    // the kit's own defaults for the theme are what is compared).
    await page.evaluate(
      ([id, t]) =>
        window.postMessage(
          {
            protocol: 'ah.feedback.v1',
            version: '1.0.0',
            type: 'ah.feedback.init',
            feedbackId: id,
            payload: { theme: t, themeId: t },
          },
          '*',
        ),
      [template, theme] as const,
    );
    await page.waitForFunction(
      t => document.documentElement.getAttribute('data-theme') === t,
      theme,
    );
    // The theme's colour change runs the kit's transitions (the motion tokens'
    // durations, which a page with no host does not zero): let them end.
    await page.waitForTimeout(600);
    await page.evaluate(async () => {
      // A video shows one fixed frame: paused, at its start, decoded.
      for (const v of document.querySelectorAll('video')) {
        v.pause();
        if (v.readyState < 2)
          await new Promise(done => v.addEventListener('loadeddata', done, { once: true }));
        // A seek to a fixed time (not 0: a seek to where it is may not fire).
        const seeked = new Promise(done => v.addEventListener('seeked', done, { once: true }));
        v.currentTime = Math.min(0.5, (v.duration || 1) / 2);
        await Promise.race([seeked, new Promise(done => setTimeout(done, 5000))]);
      }
    });
    // The whole page in the viewport from the start, so the capture resizes
    // nothing (a resize reflows around a vanishing scrollbar and moves the
    // submit row's scroll-driven fade): a taller page is opened again at its
    // height. The video's picture is masked: the frame a decoder shows is
    // not the kit's to pin.
    const height = await page.evaluate(() => Math.ceil(document.documentElement.scrollHeight));
    if (height > viewportHeight) {
      await page.close();
      return captureTemplate(browser, base, template, theme, height);
    }
    await settle(page);
    const png = await page.screenshot({
      animations: 'disabled',
      caret: 'hide',
      mask: [page.locator('video')],
      maskColor: '#808080',
    });
    const boxes = await page.evaluate(() =>
      [...document.body.querySelectorAll('*')].map(el => {
        const r = el.getBoundingClientRect();
        const cls = [...el.classList].map(c => `.${c}`).join('');
        return {
          what: `${el.tagName.toLowerCase()}${cls}`,
          top: r.top + scrollY,
          bottom: r.bottom + scrollY,
          area: r.width * r.height,
        };
      }),
    );
    const flow = INTERACTIONS[template];
    if (!flow) throw new Error(`no interaction for template ${template}`);
    await page.evaluate(flow.act);
    await page.click(flow.submit);
    await page.waitForTimeout(50);
    const submitted = await page.evaluate(
      () =>
        (
          window as unknown as { __sent: Array<{ type: string; payload?: { response?: unknown } }> }
        ).__sent.find(m => m.type === 'ah.feedback.submit')?.payload?.response ?? null,
    );
    return { png, submitted, boxes };
  } finally {
    if (!page.isClosed()) await page.close();
  }
}

/** The intended foundation changes the report lists for the visual check (UI-Kit.md). */
const INTENDED = [
  'callouts: a tinted fill in the tone text colour, no 3 px left edge bar (border rule 7)',
  'ah-grid: the 8 px gutter-grid gap (was the 12 px gap)',
  'defaults regenerated from app.css (the drifted control edge #56688f is #5f73a0 again, and the other hand-copied values)',
  'buttons: ah-btn-danger reads the error tone (edge and text); the submit is the theme action as before',
  'select: the kit chevron; checkbox and radio unchanged',
  'pre: no edge (an inset fill); blockquote rule in the structural hairline',
  'focus ring: the system token (--ah-focus-width in --ah-focus), not a 2 px brand outline',
  'chosen label.ah-card: the brand tint fill besides its brand edge',
  'charts: the shared chart module (its tick steps), the same palette',
  'table rows: the quiet hairline (--ah-border-quiet)',
];

async function templatesCheck(browser: Browser): Promise<void> {
  const before = await serve('before');
  const after = await serve('after');
  const tools = await imageTools(browser);
  const report: string[] = [
    '# Question kit: templates before and after UIK-M2',
    '',
    `Before: the kit at ${BEFORE_REV}; after: this tree. Browser ${browser.version()}, viewport 720 px.`,
    '',
    'Intended foundation changes (specs/Design-System/UI-Kit.md) the differences should all come from:',
    '',
    ...INTENDED.map(line => `- ${line}`),
    '',
  ];
  const captured: Record<string, Buffer> = {};
  try {
    const old = new Set(templatesOf('before'));
    const templates = templatesOf('after');
    check(templates.length >= 5, `templates: ${templates.join(', ')}`);
    for (const template of templates) {
      for (const theme of BASE_THEMES) {
        const key = `${template}-${theme}`;
        const now = await captureTemplate(browser, after.base, template, theme);
        writeFileSync(join(OUT, `${key}-after.png`), now.png);
        const stats = await tools.stats(now.png);
        check(
          stats.colours > 8 && stats.inked > 0.02 && stats.height > 300,
          `${key}: the capture is not blank (${stats.width}x${stats.height}, ${stats.colours} colours, ${(stats.inked * 100).toFixed(1)} % inked)`,
        );
        check(
          now.submitted !== null &&
            typeof now.submitted === 'object' &&
            Object.keys(now.submitted as object).length > 0,
          `${key}: the submit posts a non-empty response ${JSON.stringify(now.submitted)}`,
        );
        // Determinism, the negative control of the pixel baseline: a second
        // capture of the same tree is identical.
        const again = await captureTemplate(browser, after.base, template, theme);
        const repeat = await tools.diff(now.png, again.png, RASTER_TOLERANCE);
        if (repeat.changed > 0) writeFileSync(join(OUT, `${key}-after-again.png`), again.png);
        check(
          repeat.sameSize && repeat.changed === 0,
          `${key}: two captures of this tree are identical (largest channel difference ${repeat.maxDelta}${repeat.changed ? `; ${repeat.changed} pixels past ${RASTER_TOLERANCE} in ${JSON.stringify(repeat.bands)}` : ''})`,
        );
        captured[key] = now.png;
        if (!old.has(template)) {
          report.push(`## ${key}`, '', 'New in UIK-M2: no capture before.', '');
          continue;
        }
        const was = await captureTemplate(browser, before.base, template, theme);
        writeFileSync(join(OUT, `${key}-before.png`), was.png);
        check(
          JSON.stringify(was.submitted) === JSON.stringify(now.submitted),
          `${key}: the same typed values before and after (${JSON.stringify(was.submitted)})`,
        );
        const d = await tools.diff(was.png, now.png);
        writeFileSync(
          join(OUT, `${key}-diff.png`),
          Buffer.from(d.diffPng.split(',')[1]!, 'base64'),
        );
        const share = ((100 * d.changed) / d.total).toFixed(2);
        log(
          `${key}: ${d.changed} of ${d.total} pixels differ (${share} %), ${d.bands.length} band(s)`,
        );
        report.push(
          `## ${key}`,
          '',
          `${share} % of pixels differ${d.sameSize ? '' : ' (the height changed)'}; diff: \`${key}-diff.png\`.`,
          '',
        );
        for (const [top, bottom, left, right] of d.bands.slice(0, 12)) {
          const inside = now.boxes
            .filter(
              b => b.top <= bottom && b.bottom >= top && b.area > 0 && b.what !== 'form.ah-stack',
            )
            .sort((a, b) => a.area - b.area)
            .slice(0, 4)
            .map(b => `\`${b.what}\``);
          report.push(
            `- y ${top}–${bottom}, x ${left}–${right}: ${inside.join(', ') || '(page background)'}`,
          );
        }
        report.push('');
      }
    }
  } finally {
    await tools.close();
    before.server.close();
    after.server.close();
  }
  writeFileSync(join(OUT, 'question-kit-diff-report.md'), `${report.join('\n')}\n`);
  log(`report: ${join(OUT, 'question-kit-diff-report.md')}`);

  const environment = { browser: browser.version(), platform: process.platform };
  const pinnedEnv = join(BASELINE, 'environment.json');
  if (UPDATE_BASELINE) {
    mkdirSync(BASELINE, { recursive: true });
    for (const name of readdirSync(BASELINE))
      if (name.endsWith('.png')) rmSync(join(BASELINE, name));
    for (const [key, png] of Object.entries(captured))
      writeFileSync(join(BASELINE, `${key}.png`), png);
    writeFileSync(pinnedEnv, `${JSON.stringify(environment, null, 2)}\n`);
    log(`pinned ${Object.keys(captured).length} captures in ${BASELINE}`);
    return;
  }
  if (!existsSync(pinnedEnv)) {
    check(
      false,
      `no pinned baseline (${BASELINE}); run with --update-baseline after reviewing the report`,
    );
    return;
  }
  const pinned = JSON.parse(readFileSync(pinnedEnv, 'utf8')) as typeof environment;
  if (pinned.browser !== environment.browser || pinned.platform !== environment.platform) {
    log(
      `SKIP pixel baseline: pinned with ${pinned.browser} on ${pinned.platform}, running ${environment.browser} on ${environment.platform}`,
    );
    return;
  }
  const tools2 = await imageTools(browser);
  try {
    const keys = readdirSync(BASELINE)
      .filter(n => n.endsWith('.png'))
      .map(n => n.slice(0, -4));
    check(
      keys.sort().join() === Object.keys(captured).sort().join(),
      `the baseline pins the same captures (${keys.length})`,
    );
    for (const [key, png] of Object.entries(captured)) {
      const file = join(BASELINE, `${key}.png`);
      if (!existsSync(file)) continue;
      const d = await tools2.diff(readFileSync(file), png, RASTER_TOLERANCE);
      if (d.changed > 0)
        writeFileSync(
          join(OUT, `${key}-baseline-diff.png`),
          Buffer.from(d.diffPng.split(',')[1]!, 'base64'),
        );
      check(
        d.sameSize && d.changed === 0,
        `${key}: pixel-identical to the pinned baseline (largest channel difference ${d.maxDelta}${d.changed ? `; ${d.changed} pixels differ in ${JSON.stringify(d.bands)}` : ''})`,
      );
    }
  } finally {
    await tools2.close();
  }
}

// -------------------------------------------- 5: stored form, old names --

async function oldNamesCheck(browser: Browser): Promise<void> {
  const after = await serve('after');
  const page = await newPage(browser, {
    viewport: { width: 720, height: 900 },
    deviceScaleFactor: 1,
    reducedMotion: 'reduce',
  });
  try {
    await page.addInitScript(RECORD_POSTS);
    await page.goto(`${after.base}/api/v1/tasks/task-1/feedback/fb-old-names/content/`, {
      waitUntil: 'load',
    });
    await page.evaluate(() =>
      window.postMessage(
        {
          protocol: 'ah.feedback.v1',
          version: '1.0.0',
          type: 'ah.feedback.init',
          feedbackId: 'fb-old-names',
          payload: { theme: 'dark' },
        },
        '*',
      ),
    );
    await page.waitForFunction(() => document.documentElement.hasAttribute('data-ah-hosted'));
    await settle(page);
    const look = await page.evaluate(() => {
      const css = (id: string, p: string) =>
        getComputedStyle(document.getElementById(id)!).getPropertyValue(p);
      return {
        oldCallout: css('old-callout', 'background-color'),
        plainCallout: css('plain-callout', 'background-color'),
        toneCallout: css('tone-callout', 'background-color'),
        oldVar: css('old-var', 'color'),
        plainText: css('plain-text', 'color'),
        oldDanger: `${css('old-danger', 'border-color')} ${css('old-danger', 'color')} ${css('old-danger', 'background-color')}`,
        plainButton: `${css('plain-button', 'border-color')} ${css('plain-button', 'color')} ${css('plain-button', 'background-color')}`,
        oldPrimaryHeight: document.getElementById('old-primary')!.getBoundingClientRect().height,
      };
    });
    log(`old names: ${JSON.stringify(look)}`);
    check(
      look.oldCallout === look.plainCallout,
      `ah-danger callout takes the plain callout's fill (${look.oldCallout})`,
    );
    check(
      look.toneCallout !== look.plainCallout,
      `negative control: a tone callout differs from the plain one (${look.toneCallout})`,
    );
    check(
      look.oldVar === look.plainText,
      `var(--ah-warning) falls back to the text colour (${look.oldVar})`,
    );
    check(
      look.oldDanger === look.plainButton,
      `button.ah-danger is a plain button (${look.oldDanger})`,
    );
    check(look.oldPrimaryHeight > 0, 'the old primary renders');
    await page.click('#old-primary');
    await page.waitForTimeout(50);
    const submitted = await page.evaluate(
      () =>
        (
          window as unknown as { __sent: Array<{ type: string; payload?: { response?: unknown } }> }
        ).__sent.find(m => m.type === 'ah.feedback.submit')?.payload?.response ?? null,
    );
    check(
      JSON.stringify(submitted) === JSON.stringify({ replicas: 3, approved: true }),
      `the stored form submits ${JSON.stringify(submitted)}`,
    );
  } finally {
    await page.close();
    after.server.close();
  }
}

// ------------------------------------- 2 and 6: in the WebUI's frame --

async function openStory(page: Page, id: string, theme: string): Promise<void> {
  await page.goto(`${STORYBOOK}/iframe.html?id=${id}&viewMode=story&globals=theme:${theme}`, {
    waitUntil: 'load',
    timeout: 180_000,
  });
  await page.waitForFunction(
    () => {
      const phase = (window as { __STORYBOOK_PREVIEW__?: { currentRender?: { phase?: string } } })
        .__STORYBOOK_PREVIEW__?.currentRender?.phase;
      return phase && ['completed', 'finished', 'afterEach', 'errored'].includes(phase);
    },
    undefined,
    { timeout: 180_000 },
  );
}

/** The form's frame, once it has been told the theme (init). */
async function formFrame(page: Page, hosted = true): Promise<Frame> {
  const handle = await page.waitForSelector('[data-testid="question-kit-frame"]', {
    timeout: 60_000,
  });
  const frame = await handle.contentFrame();
  if (!frame) throw new Error('the form frame has no document');
  await frame.waitForLoadState('load');
  if (hosted)
    await frame.waitForFunction(
      () => document.documentElement.hasAttribute('data-ah-hosted'),
      undefined,
      { timeout: 30_000 },
    );
  else
    await frame.waitForFunction(
      () => document.documentElement.hasAttribute('data-theme'),
      undefined,
      { timeout: 30_000 },
    );
  await settle(frame);
  return frame;
}

async function switchTheme(page: Page, theme: string): Promise<void> {
  await page.evaluate(id => {
    const channel = (
      window as { __STORYBOOK_ADDONS_CHANNEL__?: { emit: (e: string, p: unknown) => void } }
    ).__STORYBOOK_ADDONS_CHANNEL__;
    if (!channel) throw new Error('no Storybook channel in the preview');
    channel.emit('updateGlobals', { globals: { theme: id } });
  }, theme);
  await page.waitForFunction(
    id => document.documentElement.getAttribute('data-theme') === id,
    theme,
    { timeout: 30_000 },
  );
}

const submitFill = (frame: Frame) =>
  frame.evaluate(
    () =>
      getComputedStyle(document.querySelector('[data-ah-submit]:not([data-ah-secondary])')!)
        .backgroundColor,
  );

async function themeSwitchCheck(page: Page): Promise<void> {
  await openStory(page, 'components-taskdetails-feedbackformframe--kit-form', 'dark');
  let frame = await formFrame(page);
  const neon = kitToken('dark', '--ah-action');
  const daylight = kitToken('daylight', '--ah-action');
  check(neon !== daylight, `Neon Cyan's and Daylight's action differ (${neon} vs ${daylight})`);
  const opening = await submitFill(frame);
  check(opening === neon, `the open form's submit is Neon Cyan's action (${opening} = ${neon})`);
  await page.evaluate(() => ((window as { __noReload?: number }).__noReload = 1));
  await frame.evaluate(() => ((window as { __noReload?: number }).__noReload = 1));
  await switchTheme(page, 'daylight');
  // The frame is told; its tokens change without a reload.
  const told = await frame
    .waitForFunction(
      () => document.documentElement.getAttribute('data-theme-id') === 'daylight',
      undefined,
      { timeout: 10_000 },
    )
    .then(() => true)
    .catch(() => false);
  check(told, 'the open form was told the new theme (data-theme-id daylight)');
  await settle(frame);
  const after = await submitFill(frame);
  check(
    after === daylight,
    `after switching to Daylight the submit is Daylight's --action-primary (${after} = ${daylight})`,
  );
  const kept = await frame
    .evaluate(() => (window as { __noReload?: number }).__noReload === 1)
    .catch(() => false);
  const keptTop = await page.evaluate(() => (window as { __noReload?: number }).__noReload === 1);
  check(kept && keptTop, 'neither the page nor the form reloaded');
  frame = await formFrame(page);
  await frame.evaluate(() => {
    const r = document.querySelector('[name="retentionDays"][value="365"]') as HTMLInputElement;
    r.checked = true;
    r.dispatchEvent(new Event('change', { bubbles: true }));
  });
  await frame.click('[data-ah-submit]');
  const response = await page
    .waitForFunction(
      () => document.querySelector('[data-testid="question-kit-response"]')?.textContent || false,
      undefined,
      { timeout: 10_000 },
    )
    .then(h => h.jsonValue())
    .catch(() => '');
  check(
    response === '{"retentionDays":365,"note":""}',
    `the form submits after the switch: ${response}`,
  );

  // Negative control: a page that ignores the message keeps its opening theme.
  await openStory(page, 'components-taskdetails-feedbackformframe--ignores-theme', 'dark');
  const plain = await formFrame(page, false);
  const bgBefore = await plain.evaluate(
    () => getComputedStyle(document.documentElement).backgroundColor,
  );
  await switchTheme(page, 'daylight');
  await page.waitForTimeout(500);
  const state = await plain.evaluate(() => ({
    theme: document.documentElement.getAttribute('data-theme'),
    bg: getComputedStyle(document.documentElement).backgroundColor,
  }));
  check(
    state.theme === 'dark' && state.bg === bgBefore,
    `a page ignoring the message keeps its opening theme (${JSON.stringify(state)})`,
  );
  await plain.click('#go');
  const sent = await page
    .waitForFunction(
      () => document.querySelector('[data-testid="question-kit-response"]')?.textContent || false,
      undefined,
      { timeout: 10_000 },
    )
    .then(h => h.jsonValue())
    .catch(() => '');
  check(sent === '{"sent":true}', `the page ignoring the message still submits: ${sent}`);
}

async function ownScriptCheck(page: Page): Promise<void> {
  // Its verdict, portable false for its script, is the validator's, checked
  // in src/__tests__/question-kit.test.ts (no browser needed).
  await openStory(page, 'components-taskdetails-feedbackformframe--kit-form', 'dark');
  const kitFill = await submitFill(await formFrame(page));
  await openStory(page, 'components-taskdetails-feedbackformframe--scripted-form', 'dark');
  const sandbox = await page.getAttribute('[data-testid="question-kit-frame"]', 'sandbox');
  check(sandbox === 'allow-scripts', `the form runs in the sandboxed frame (sandbox="${sandbox}")`);
  const frame = await formFrame(page);
  const origin = await frame.evaluate(() => window.origin);
  check(origin === 'null', `the form's origin is opaque (${origin})`);
  const drawn = await frame.evaluate(
    () => document.querySelectorAll('#plot svg path[data-series]').length,
  );
  check(drawn === 2, `its script drew the chart through the kit (${drawn} series)`);
  await frame.evaluate(() => {
    const s = document.getElementById('budget') as HTMLInputElement;
    s.value = '1536';
    s.dispatchEvent(new Event('input', { bubbles: true }));
  });
  const marker = await frame.evaluate(() =>
    document.querySelector('[data-marker]')?.getAttribute('data-marker'),
  );
  check(marker === '1536', `its script redraws on the slider (marker ${marker})`);
  const fill = await submitFill(frame);
  check(
    fill === kitFill,
    `its submit is the kit's, as in a script-free form (${fill} = ${kitFill})`,
  );
  await frame.click('[data-ah-submit]');
  const response = await page
    .waitForFunction(
      () => document.querySelector('[data-testid="question-kit-response"]')?.textContent || false,
      undefined,
      { timeout: 10_000 },
    )
    .then(h => h.jsonValue())
    .catch(() => '');
  check(
    response === '{"memoryBudgetMb":1536,"note":""}',
    `it submits its typed values: ${response}`,
  );
}

// ------------------------------------------------------------------ main --

async function main(): Promise<void> {
  mkdirSync(OUT, { recursive: true });
  writeFileSync(LOG, '');
  log(`storybook ${STORYBOOK}; before ${BEFORE_REV}`);
  const executablePath = process.env['PLAYWRIGHT_CHROMIUM_EXECUTABLE'];
  const browser = await chromium.launch({
    headless: true,
    // Pixel baselines need a deterministic raster: software rasterization, a
    // fixed colour profile, grayscale text with no hinting.
    args: [
      '--disable-gpu',
      '--disable-gpu-rasterization',
      '--force-color-profile=srgb',
      '--disable-lcd-text',
      '--font-render-hinting=none',
    ],
    ...(executablePath ? { executablePath } : {}),
  });
  try {
    if (ONLY_STORYBOOK) {
      log('SKIP the template and stored-form checks (--only-storybook)');
    } else {
      await templatesCheck(browser);
      await oldNamesCheck(browser);
    }
    if (!SKIP_STORYBOOK) {
      const page = await newPage(browser, {
        viewport: { width: 1280, height: 900 },
        deviceScaleFactor: 1,
        reducedMotion: 'reduce',
      });
      page.on('pageerror', error => log(`page error: ${error.message}`));
      await themeSwitchCheck(page);
      await ownScriptCheck(page);
    } else {
      log('SKIP the WebUI frame checks (--skip-storybook)');
    }
  } catch (error) {
    failures.push(`aborted: ${(error as Error).stack ?? error}`);
    log(`ABORT ${(error as Error).stack ?? error}`);
  } finally {
    await browser.close();
  }
  if (failures.length > 0) {
    const size = existsSync(LOG) ? statSync(LOG).size : 0;
    console.error(
      `question-kit visual check: ${failures.length} failure(s); log ${LOG} (${size} bytes)`,
    );
    for (const f of failures.slice(0, 15)) console.error(`  ${f.split('\n')[0]}`);
    process.exit(1);
  }
  console.log(`question-kit visual check: passed; log ${LOG}`);
}

void main();
