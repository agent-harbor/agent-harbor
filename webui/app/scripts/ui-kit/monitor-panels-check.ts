/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser half of UIK-M4 (milestones/2026-12-16-Shared-UI-Kit.milestones.org):
 * the first-party monitors' web panels on the Extension Page Kit, run by
 * `ui-kit-visual-check.ts --checks monitors`.
 *
 * 1. Captures: every panel story below, in Neon Cyan (dark) and Figma Clean
 *    (light), as a PNG of the panel element and a JSON of its layout: the
 *    box of each landmark (header, banners, summary figure, bar, filter rows,
 *    tier box, table, header row, first row, develop set), the column
 *    headers, the row count and the panel's text. Written to
 *    `<out>/monitors/`.
 * 2. "migrated panels keep their layout": given `--monitors-baseline <dir>`,
 *    the `monitors/` directory of a run on the tree before the migration
 *    (40edb7c2d7), each capture is compared with its baseline. The structure
 *    must be the same (the same landmarks, column headers, row count and
 *    text); the pixels may differ only in landmarks a kit control replaced,
 *    each listed with that control in the report
 *    (`monitor-panels-diff-report.md`, with a diff image per capture).
 * 3. "migrated panels follow a theme switch": each panel's story is switched
 *    dark → light → dark from the toolbar's global (no reload), and the
 *    computed colours of its surface, table header, selected chip and a
 *    status dot (and the cloud-fit search field) take each theme's kit
 *    tokens, resolved through the panel's bridge.
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

import type { Browser, Page } from 'playwright';

import { THEMES } from '../../../shared/src/lib/themes';
import { resolveKitTokens } from './build';
import { imageTools, type ImageDiff } from './image-tools';

/** What the check needs from the script that runs it. */
export interface MonitorCheckContext {
  browser: Browser;
  page: Page;
  out: string;
  /** The `monitors/` directory of a baseline run, if comparing. */
  baseline: string | undefined;
  /**
   * A capture of the tree before the migration (`--monitors-before`): the
   * captures only, since the panels are not on the kit yet.
   */
  before: boolean;
  appCss: string;
  openStory: (page: Page, id: string, theme: string) => Promise<void>;
  switchTheme: (page: Page, theme: string) => Promise<void>;
  newPage: () => Promise<Page>;
  check: (ok: boolean, what: string) => void;
  log: (line: string) => void;
}

/** The themes the operator reviews: Neon Cyan and Figma Clean. */
export const MONITOR_THEMES = ['dark', 'light'] as const;

/** The panel stories compared, by plugin (ids from the stories' titles and exports). */
export const MONITOR_STORIES: ReadonlyArray<{ plugin: string; id: string }> = [
  ...[
    'real-snapshot',
    'real-filtered-pr-red',
    'real-one-cell',
    'hand-sessions-on-hub',
    'hand-empty',
    'hand-loading',
    'hand-forge-error',
    'hand-hub-unreachable',
  ].map(s => ({ plugin: 'promotion-monitor', id: `promotion-monitor-web-panel--${s}` })),
  ...[
    'workspace',
    'cursor-tier',
    'expanded',
    'develop-set',
    'develop-set-missing',
    'one-cell',
    'empty',
    'loading',
    'read-error',
  ].map(s => ({ plugin: 'cloud-fit-monitor', id: `cloud-fit-monitor-web-panel--${s}` })),
];

/**
 * The landmarks whose boxes are recorded, each found by a selector that
 * matches before the migration (the bespoke `.ahpm-*`/`.ahcf-*` classes)
 * and after it (the kit's classes), and the kit control that replaced its
 * bespoke look: the reason any difference inside it is intended.
 */
export const LANDMARKS: ReadonlyArray<{ name: string; selector: string; kit: string }> = [
  {
    name: 'panel',
    selector: '[data-ah-panel]',
    kit: '`ah-panel`: the Analytics tile surface (card fill, quiet hairline, 12 px radius, 16 px inset, 12 px gap); the kit base type, 14 px, and the 72-character measure of prose',
  },
  {
    name: 'header',
    selector: '[data-ah-panel] > header',
    kit: '`ah-panel-head` and `ah-panel-meta`: the title in the heading colour, the meta muted at 12 px beside it (no longer pushed to the right edge)',
  },
  {
    name: 'banner',
    selector: '[data-ah-panel] > [role="status"], [data-ah-panel] > [role="alert"]',
    kit: '`ah-callout ah-tone-<state>` with an `ah-dot`: a tinted fill with no edge, the words in the tone’s text colour',
  },
  {
    name: 'figure',
    selector: '.ahpm-figure, .ahcf-figure',
    kit: 'the headline figure in the kit heading colour and type scale (`--ah-text-2xl`)',
  },
  {
    name: 'bar',
    selector: '.ahpm-bar, .ahcf-bar, .ah-stacked-bar',
    kit: '`ah-stacked-bar`: an 8 px bar on a track, parts in the tone colour',
  },
  {
    name: 'filters',
    selector: '[data-ah-panel] nav',
    kit: '`ah-toolbar` of `ah-chip` buttons: a fill without an edge, `aria-pressed` the brand fill and edge, sans 12 px',
  },
  {
    name: 'tier box',
    selector: '[data-tier]',
    kit: '`ah-card` with kit fields (`input[type=number]`) and a kit `table`',
  },
  {
    name: 'table',
    selector: '[data-ah-panel] table:not([class*="rent"]):not(.ahcf-rent table)',
    kit: '`ah-table` in `ah-scroll-x`: sticky header on the page surface, quiet row rules, the hover fill, `num` cells, the first column pinned (the plugins keep their dense 12 px type and 6×8 px cells)',
  },
  {
    name: 'header row',
    selector: '[data-ah-panel] table thead tr',
    kit: '`ah-table` header: secondary text, 500 weight, the hairline under it; sortable headers draw the `aria-sort` arrow',
  },
  {
    name: 'first row',
    selector: '[data-ah-panel] table tbody tr',
    kit: '`ah-table` row with kit `ah-dot`/`ah-badge` status marks and `ah-mono` names',
  },
  {
    name: 'closing note',
    selector: '[data-ah-panel] > p:last-child',
    kit: '`ah-empty` for an empty state (centred, a 24 px inset, muted) and `ah-muted` notes (muted, 12 px)',
  },
  {
    name: 'develop set',
    selector: '[data-devset]',
    kit: '`ah-card` with kit `ah-stacked-bar` overlap bars and kit checkbox buttons',
  },
];

/**
 * The status colours that change because each plugin's tones are now the
 * kit's nine states (UI-Kit.md § Tones), on the web and in the TUI.
 */
const TONE_CHANGES = [
  'Tones: each phase, verdict and status is one of the kit’s nine states, the same on the web and in the TUI (the web colour is the theme’s `--status-<state>`):',
  '',
  '| Panel | Item | Before (web / TUI) | After: kit state (web / TUI) |',
  '| --- | --- | --- | --- |',
  '| promotion | pr-closed-unmerged | `--status-active` sky / magenta | `waiting`: amber / yellow bold |',
  '| promotion | pr-pending, checks running, loading | `--brand-primary` cyan / cyan | `active`: sky / blue |',
  '| promotion | stabilising | secondary text grey / blue | `queued`: violet / dim |',
  '| promotion | to-promote | muted text grey / default | `paused`: slate / dim |',
  '| promotion | in-sync, no-agents-branch, unknown, no checks | `--status-neutral` / bright black | `neutral`: unchanged / default |',
  '| promotion | awaiting input (marker, badge, line) | `--status-warning` orange / red bold | `waiting`: amber / yellow bold |',
  '| cloud fit | incomplete | `--status-neutral` grey / bright black | `queued`: violet / dim |',
  '| cloud fit | unmeasured (verdict, freshness) | muted text grey / default | `skipped`: grey / dim |',
  '| cloud fit | the tier’s hardware line (TUI) | cyan | `accent`: green |',
  '| both | status words (badges, banners) | the tone mixed 60 % into the body text | the kit’s `--status-<state>-text` on the tone’s 9 % tint |',
];

interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** What a capture records besides its PNG. */
export interface PanelLayout {
  width: number;
  height: number;
  landmarks: Record<string, Box | null>;
  headers: string[];
  rows: number;
  text: string;
  kitRoot: boolean;
}

const fileKey = (id: string, theme: string) => `${id}-${theme}`;

/** Waits for the plugin's frame in its box and reads its layout. */
async function readLayout(page: Page): Promise<PanelLayout> {
  await page.waitForSelector('.ah-plugin-box [data-ah-panel]', { timeout: 60_000 });
  // Fonts and any time-based transition, then two frames.
  await page.evaluate(async () => {
    await document.fonts.ready;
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
  return page.evaluate(landmarks => {
    const panel = document.querySelector('.ah-plugin-box [data-ah-panel]') as HTMLElement;
    const origin = panel.getBoundingClientRect();
    const box = (el: Element | null) => {
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return {
        x: Math.round(r.left - origin.left),
        y: Math.round(r.top - origin.top),
        w: Math.round(r.width),
        h: Math.round(r.height),
      };
    };
    const found: Record<string, { x: number; y: number; w: number; h: number } | null> = {};
    for (const l of landmarks)
      found[l.name] = box(panel.matches(l.selector) ? panel : panel.querySelector(l.selector));
    // The panel's text, independent of CSS (a narrow box hides some words)
    // and of the glyphs a kit control draws itself (sort arrows, the
    // expand chevron) where the bespoke markup wrote them as text.
    const walker = document.createTreeWalker(panel, NodeFilter.SHOW_TEXT);
    let text = '';
    for (let n = walker.nextNode(); n; n = walker.nextNode()) {
      if (n.parentElement?.closest('style')) continue;
      text += ` ${n.textContent ?? ''}`;
    }
    const norm = (s: string) =>
      s
        .replace(/[▸▾↑↓↕]/g, ' ')
        .replace(/\s+/g, ' ')
        .trim();
    const table = panel.querySelector('table:not([class*="rent"])');
    return {
      width: Math.round(origin.width),
      height: Math.round(origin.height),
      landmarks: found,
      headers: [...(table?.querySelectorAll('thead th') ?? [])].map(th =>
        norm(th.textContent ?? ''),
      ),
      rows: table?.querySelectorAll('tbody > tr').length ?? 0,
      text: norm(text),
      kitRoot: panel.classList.contains('ah-kit'),
    };
  }, LANDMARKS);
}

/** 1: capture every story in both themes. */
async function capture(
  ctx: MonitorCheckContext,
): Promise<Map<string, { png: Buffer; layout: PanelLayout }>> {
  const dir = join(ctx.out, 'monitors');
  mkdirSync(dir, { recursive: true });
  const captures = new Map<string, { png: Buffer; layout: PanelLayout }>();
  for (const story of MONITOR_STORIES) {
    for (const theme of MONITOR_THEMES) {
      await ctx.openStory(ctx.page, story.id, theme);
      const layout = await readLayout(ctx.page);
      const png = await ctx.page
        .locator('.ah-plugin-box [data-ah-panel]')
        .screenshot({ animations: 'disabled', caret: 'hide' });
      const key = fileKey(story.id, theme);
      writeFileSync(join(dir, `${key}.png`), png);
      writeFileSync(join(dir, `${key}.json`), `${JSON.stringify(layout, null, 2)}\n`);
      // Anti-vacuity: the panel rendered with its words.
      ctx.check(
        layout.height > 40 && layout.text.length > 10,
        `monitors: ${key} renders (${layout.width}x${layout.height}, ${layout.rows} rows, kit root ${layout.kitRoot})`,
      );
      captures.set(key, { png, layout });
    }
  }
  return captures;
}

const sameBox = (a: Box | null, b: Box | null) =>
  a === null || b === null ? a === b : a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
const fmtBox = (b: Box | null) => (b ? `${b.w}×${b.h} at (${b.x}, ${b.y})` : '—');

/** The landmarks a band of changed pixels overlaps (in the panel's coordinates). */
function landmarksIn(layout: PanelLayout, band: [number, number, number, number]): string[] {
  const [top, bottom, left, right] = band;
  return LANDMARKS.filter(l => l.name !== 'panel')
    .filter(l => {
      const b = layout.landmarks[l.name];
      return b && b.y <= bottom && b.y + b.h >= top && b.x <= right && b.x + b.w >= left;
    })
    .map(l => l.name);
}

/** 2: compare with the baseline run and write the report. */
async function compare(
  ctx: MonitorCheckContext,
  captures: Map<string, { png: Buffer; layout: PanelLayout }>,
): Promise<void> {
  const base = ctx.baseline!;
  const dir = join(ctx.out, 'monitors');
  const tools = await imageTools(await ctx.newPage());
  const report: string[] = [
    '# Monitor panels: before and after the Extension Page Kit (UIK-M4)',
    '',
    `Before: \`${base}\` (the tree before the migration). After: \`${dir}\`.`,
    'Each capture is the panel element in its story, at a 1280 px wide viewport.',
    '',
    'Kit controls that replace a bespoke look, the reason a landmark may differ:',
    '',
    ...LANDMARKS.map(l => `- **${l.name}**: ${l.kit}`),
    '',
    ...TONE_CHANGES,
    '',
  ];
  let compared = 0;
  try {
    for (const [key, now] of captures) {
      const pngFile = join(base, `${key}.png`);
      const jsonFile = join(base, `${key}.json`);
      if (!existsSync(pngFile) || !existsSync(jsonFile)) {
        ctx.check(false, `monitors: the baseline has ${key}`);
        continue;
      }
      compared++;
      const was = JSON.parse(readFileSync(jsonFile, 'utf8')) as PanelLayout;
      const d: ImageDiff = await tools.diff(readFileSync(pngFile), now.png);
      const diffPng = Buffer.from(d.diffPng.split(',')[1]!, 'base64');
      writeFileSync(join(dir, `${key}-diff.png`), diffPng);
      // The review sheet: before | after | diff.
      writeFileSync(
        join(dir, `${key}-compare.png`),
        await tools.sideBySide([
          { png: readFileSync(pngFile), caption: 'before (bespoke styles)' },
          { png: now.png, caption: 'after (Extension Page Kit)' },
          { png: diffPng, caption: 'changed pixels (red)' },
        ]),
      );
      // The structure stays: the same landmarks, columns, rows and words.
      const present = (l: PanelLayout) =>
        LANDMARKS.map(m => `${m.name}:${l.landmarks[m.name] ? 1 : 0}`).join(',');
      ctx.check(
        present(was) === present(now.layout),
        `monitors: ${key} keeps its landmarks (${present(now.layout)})`,
      );
      ctx.check(
        JSON.stringify(was.headers) === JSON.stringify(now.layout.headers),
        `monitors: ${key} keeps its columns (${now.layout.headers.join(' | ')})`,
      );
      ctx.check(
        was.rows === now.layout.rows,
        `monitors: ${key} keeps its rows (${was.rows} → ${now.layout.rows})`,
      );
      ctx.check(
        was.text === now.layout.text,
        `monitors: ${key} keeps its text${was.text === now.layout.text ? '' : `: before «${was.text.slice(0, 300)}» after «${now.layout.text.slice(0, 300)}»`}`,
      );
      const moved = LANDMARKS.filter(
        l => !sameBox(was.landmarks[l.name] ?? null, now.layout.landmarks[l.name] ?? null),
      );
      // Every changed band lies in a landmark a kit control replaced (all of
      // them are, so this holds while a band touches any landmark at all;
      // a band in none is a difference nobody listed).
      const bandsOutside = d.bands.filter(
        b => landmarksIn(now.layout, b).length === 0 && landmarksIn(was, b).length === 0,
      );
      const share = ((100 * d.changed) / d.total).toFixed(1);
      report.push(
        `## ${key}`,
        '',
        `![before | after | diff](${key}-compare.png) — before: \`${pngFile}\`, after: \`${key}.png\`, diff: \`${key}-diff.png\``,
        '',
        `Size ${was.width}×${was.height} → ${now.layout.width}×${now.layout.height}; ${share} % of pixels differ in ${d.bands.length} band(s).`,
        '',
        '| Landmark | Before | After | Kit control |',
        '| --- | --- | --- | --- |',
        ...moved.map(
          l =>
            `| ${l.name} | ${fmtBox(was.landmarks[l.name] ?? null)} | ${fmtBox(now.layout.landmarks[l.name] ?? null)} | ${l.kit.split(':')[0]} |`,
        ),
        ...(moved.length === 0 ? ['| (no landmark moved or resized) | | | |'] : []),
        '',
        ...(bandsOutside.length
          ? [`Bands outside every landmark: ${JSON.stringify(bandsOutside)}`, '']
          : []),
      );
      ctx.check(
        bandsOutside.length === 0,
        `monitors: ${key}: every changed band lies in a kit-replaced landmark${bandsOutside.length ? ` (outside: ${JSON.stringify(bandsOutside)})` : ''}`,
      );
    }
  } finally {
    await tools.close();
  }
  ctx.check(
    compared === MONITOR_STORIES.length * MONITOR_THEMES.length,
    `monitors: compared ${compared} captures with the baseline`,
  );
  writeFileSync(join(dir, 'monitor-panels-diff-report.md'), `${report.join('\n')}\n`);
  ctx.log(`monitors report: ${join(dir, 'monitor-panels-diff-report.md')}`);
}

/** The probes of the theme switch: an element, a property and the kit token it must show. */
const PROBES: Record<
  string,
  ReadonlyArray<{ selector: string; property: string; token: string }>
> = {
  'promotion-monitor-web-panel--real-snapshot': [
    { selector: '[data-ah-panel]', property: 'background-color', token: '--ah-card' },
    { selector: '[data-ah-panel] thead th', property: 'color', token: '--ah-text-secondary' },
    { selector: '[data-ah-panel] thead th', property: 'background-color', token: '--ah-page' },
    {
      selector: '[data-ah-panel] .ah-chip[aria-pressed="true"]',
      property: 'background-color',
      token: '--ah-brand-light',
    },
    {
      selector: '[data-ah-panel] tr[data-phase="pr-red"] .ah-dot',
      property: 'background-color',
      token: '--ah-tone-error',
    },
  ],
  'cloud-fit-monitor-web-panel--workspace': [
    { selector: '[data-ah-panel]', property: 'background-color', token: '--ah-card' },
    { selector: '[data-ah-panel] thead th', property: 'background-color', token: '--ah-page' },
    {
      selector: '[data-ah-panel] .ah-chip[aria-pressed="true"]',
      property: 'background-color',
      token: '--ah-brand-light',
    },
    {
      selector: '[data-ah-panel] tr[data-verdict="fits"] .ah-dot.ah-tone-success',
      property: 'background-color',
      token: '--ah-tone-success',
    },
    {
      selector: '[data-ah-panel] input[type="search"]',
      property: 'background-color',
      token: '--ah-input',
    },
  ],
};

/** 3: the theme switch, live, for one story of each plugin. */
async function themeSwitch(ctx: MonitorCheckContext): Promise<void> {
  for (const [story, probes] of Object.entries(PROBES)) {
    // What each probe must read in a theme: the kit token's value through
    // the panel's bridge, serialized by the browser the way the computed
    // style is (a probe element in the page takes the literal value).
    const expected = async (themeId: string) => {
      const theme = THEMES.find(t => t.id === themeId)!;
      const kit = resolveKitTokens(ctx.appCss, theme, 'panel');
      return ctx.page.evaluate(
        list =>
          list.map(({ property, value }) => {
            const el = document.createElement('div');
            el.style.setProperty(property, value);
            document.body.append(el);
            const v = getComputedStyle(el).getPropertyValue(property);
            el.remove();
            return v;
          }),
        probes.map(p => ({ property: p.property, value: kit[p.token]! })),
      );
    };
    const read = () =>
      ctx.page.evaluate(
        list =>
          list.map(({ selector, property }) => {
            const el = document.querySelector(selector);
            return el ? getComputedStyle(el).getPropertyValue(property) : `missing ${selector}`;
          }),
        probes.map(p => ({ selector: p.selector, property: p.property })),
      );
    await ctx.openStory(ctx.page, story, 'dark');
    await readLayout(ctx.page);
    await ctx.page.evaluate(() => ((window as { __uiKitNoReload?: number }).__uiKitNoReload = 1));
    let previous: string[] | null = null;
    for (const theme of ['dark', 'light', 'dark']) {
      if (previous) await ctx.switchTheme(ctx.page, theme);
      await readLayout(ctx.page);
      const now = await read();
      const want = await expected(theme);
      probes.forEach((p, i) =>
        ctx.check(
          now[i] === want[i],
          `monitors theme: ${story} in ${theme}: ${p.selector} ${p.property} = ${p.token} (${now[i]} vs ${want[i]})`,
        ),
      );
      if (previous) {
        const prev = previous;
        ctx.check(
          now.every((v, i) => v !== prev[i]),
          `monitors theme: ${story}: every probe changed on switching to ${theme}`,
        );
      }
      previous = now;
    }
    const stillSamePage = await ctx.page.evaluate(
      () => (window as { __uiKitNoReload?: number }).__uiKitNoReload === 1,
    );
    ctx.check(stillSamePage, `monitors theme: ${story}: the switches did not reload the page`);
  }
}

/** Runs the monitors' captures, the comparison (with a baseline) and the theme switch. */
export async function monitorsCheck(ctx: MonitorCheckContext): Promise<void> {
  const captures = await capture(ctx);
  if (ctx.before) {
    ctx.log('monitors: a baseline capture (--monitors-before): no comparison, no theme probes');
    return;
  }
  // The migrated panels opt in to the kit (spec § The Extension Page Kit).
  for (const [key, c] of captures)
    ctx.check(c.layout.kitRoot, `monitors: ${key} has the ah-kit root`);
  if (ctx.baseline) await compare(ctx, captures);
  else ctx.log('monitors: no --monitors-baseline: captures only, no before/after comparison');
  await themeSwitch(ctx);
}
