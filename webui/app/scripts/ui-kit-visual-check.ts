/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's browser checks (plan milestones/2026-12-16-Shared-UI-Kit.milestones.org,
 * UIK-M1), against a running Storybook (`just test-ui-kit-visual` starts one):
 *
 * 1. "ui-kit scoped build does not leak": representative WebUI stories
 *    (the dashboard, task details, settings) render pixel-identically with
 *    and without the scoped build, in Neon Cyan, Figma Clean and Fjord. The
 *    falsifier is run too: a scoped build with one element rule unscoped
 *    must make a story differ, or the check is not seeing anything.
 * 2. "ui-kit catalog visual snapshots": the `Design System/UI Kit` stories
 *    in every theme of the registry, written to the output directory; each
 *    theme's capture differs from the others; and a theme switch from the
 *    toolbar's global (no reload) changes the computed colours of a kit
 *    button, badge and input to the new theme's values, in the panel and in
 *    the document.
 * 3. "extension panel follows a theme switch" (UIK-M3): the `Design
 *    System/Extension Page Kit` story, a kit fragment morphed into
 *    `PluginPanelGrid` by the real client runtime, takes each theme's colours
 *    in its table header, badge and primary button when the toolbar switches
 *    among Neon Cyan, Figma Clean and Fjord (no reload); the same markup
 *    without `ah-kit` beside it renders identically with and without the kit.
 * 4. The first-party monitors on the kit (UIK-M4, scripts/ui-kit/monitor-panels-check.ts):
 *    "migrated panels keep their layout" (captures of the promotion and
 *    cloud-fit panels in Neon Cyan and Figma Clean, compared with a baseline
 *    run's) and "migrated panels follow a theme switch".
 *
 * Usage: npx tsx scripts/ui-kit-visual-check.ts --storybook-url <url> --out <dir>
 *          [--checks leak,catalog,extension,monitors]   (default: all four)
 *          [--monitors-baseline <dir>]   the monitors/ directory of a run on the
 *                                        tree before the migration: compare with it
 *          [--monitors-before]           this run is that baseline (captures only)
 * Everything is logged to <dir>/ui-kit-visual-check.log; the console gets a
 * summary, and the log's path and size on failure.
 */

import { createHash } from 'node:crypto';
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { chromium, type Browser, type Page } from 'playwright';

import { THEMES } from '../../shared/src/lib/themes';
import { resolveKitTokens } from './ui-kit/build';
import { monitorsCheck } from './ui-kit/monitor-panels-check';

const here = resolve(fileURLToPath(import.meta.url), '..');
const APP_CSS = readFileSync(resolve(here, '../src/app.css'), 'utf8');
/**
 * What the preview injects as #ah-ui-kit-scoped (.storybook/preview.tsx): the
 * scoped build followed by the Extension Page Kit's layer.
 */
const SCOPED_CSS = [
  readFileSync(resolve(here, '../../../assets/ui-kit/built/ah-ui-kit.scoped.css'), 'utf8'),
  readFileSync(resolve(here, '../../../assets/ui-kit/built/extension-kit.css'), 'utf8'),
].join('\n');

const arg = (name: string): string | undefined => {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
};
const STORYBOOK = (arg('--storybook-url') ?? 'http://localhost:6098').replace(/\/$/, '');
const OUT = resolve(arg('--out') ?? 'ui-kit-visual');
const LOG = join(OUT, 'ui-kit-visual-check.log');
const CHECKS = new Set(
  (arg('--checks') ?? 'leak,catalog,extension,monitors').split(',').map(c => c.trim()),
);
const MONITORS_BASELINE = arg('--monitors-baseline');

function log(line: string): void {
  appendFileSync(LOG, `${new Date().toISOString()} ${line}\n`);
}

const failures: string[] = [];
function check(ok: boolean, what: string): void {
  log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
  if (!ok) failures.push(what);
}

const LEAK_THEMES = ['dark', 'light', 'fjord'];
const CATALOG_STORIES = ['design-system-ui-kit--in-a-panel', 'design-system-ui-kit--in-a-document'];

interface IndexEntry {
  id: string;
  title: string;
  name: string;
  type: string;
  tags?: string[];
}

/**
 * Representative WebUI stories, one per area (dashboard, task details,
 * settings), each the first candidate that renders. The `Pages/*` stories
 * are left out on purpose: they replay recorded agent sessions, and a cold
 * recording cache starts interactive recordings, minutes of work and gigabytes
 * of memory a styling check must not trigger.
 */
const AREAS: Record<string, string[]> = {
  dashboard: ['Admin/FleetDashboard'],
  // The first two render a table (the dashboard and settings candidates do not).
  'task details': [
    'Task Details/Cards/Agent Prompts',
    'Components/TaskDetails/AgentAvatar',
    'Task Details/MilestoneTracker',
    'Task Details/InstructionsCard',
    'Task Details/SessionBreadcrumbs',
    'Components/TaskDetails/ModifiedFiles',
  ],
  settings: [
    'Platform/Settings/OrgSettingsPage',
    'Components/Settings/ExtensionsDefaultEditors',
    'Platform/Portal/SettingsPage',
  ],
};

async function representativeStories(page: Page): Promise<IndexEntry[]> {
  const index = (await (await fetch(`${STORYBOOK}/index.json`)).json()) as {
    entries: Record<string, IndexEntry>;
  };
  const stories = Object.values(index.entries).filter(e => e.type === 'story');
  const chosen: IndexEntry[] = [];
  for (const [area, titles] of Object.entries(AREAS)) {
    let found: IndexEntry | undefined;
    for (const title of titles) {
      const story = stories.find(e => e.title === title && !(e.tags ?? []).includes('skip-test'));
      if (!story) continue;
      if (await renders(page, story.id)) {
        found = story;
        break;
      }
      log(`${area}: ${story.id} cannot be compared here; trying the next candidate`);
    }
    if (!found) throw new Error(`no ${area} story renders`);
    log(`${area}: ${found.id}`);
    chosen.push(found);
  }
  return chosen;
}

/**
 * Whether a story can be compared: it reaches a completed render within a
 * minute (no error display), and its capture survives a stylesheet rewrite
 * that changes no style (below).
 */
async function renders(page: Page, id: string): Promise<boolean> {
  try {
    await openStory(page, id, 'dark', 60_000);
  } catch (error) {
    log(`  ${id}: ${(error as Error).message.split('\n')[0]}`);
    return false;
  }
  // The negative control the leak comparison relies on: rewriting the kit's
  // stylesheet with the same text (a style recalculation that changes no
  // style) must leave the capture as it was. A page that repaints on any
  // stylesheet change (a canvas terminal) fails it and is not compared.
  const first = await shot(page);
  await setKitCss(page, SCOPED_CSS);
  await page.waitForTimeout(500);
  await settle(page);
  const second = await shot(page);
  if (!first.equals(second)) {
    log(`  ${id}: not comparable (an unchanged stylesheet rewrite changes its capture)`);
    return false;
  }
  return true;
}

async function openStory(page: Page, id: string, theme: string, timeout = 180_000): Promise<void> {
  await page.goto(`${STORYBOOK}/iframe.html?id=${id}&viewMode=story&globals=theme:${theme}`, {
    waitUntil: 'load',
    timeout,
  });
  // Ready once the render reached a terminal phase (Storybook's
  // StoryRender: `completed`, or `afterEach`/`finished` after a play
  // function; `errored` is reported, not waited on).
  const handle = await page.waitForFunction(
    () => {
      const phase = (window as { __STORYBOOK_PREVIEW__?: { currentRender?: { phase?: string } } })
        .__STORYBOOK_PREVIEW__?.currentRender?.phase;
      // Storybook's error display (a failed import, a thrown render) is terminal too.
      if (document.body.classList.contains('sb-show-errordisplay')) return 'error-display';
      return phase && ['completed', 'finished', 'afterEach', 'errored', 'aborted'].includes(phase)
        ? phase
        : false;
    },
    undefined,
    { timeout },
  );
  const phase = await handle.jsonValue();
  log(`opened ${id} in ${theme}: ${phase}`);
  if (phase !== 'completed' && phase !== 'finished' && phase !== 'afterEach') {
    throw new Error(`${id} in ${theme} ended in phase ${phase}`);
  }
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await settle(page);
}

/** Two frames, so a style change has been laid out and painted. */
async function settle(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise<void>(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))),
  );
}

async function shot(page: Page): Promise<Buffer> {
  return page.screenshot({ fullPage: false, animations: 'disabled', caret: 'hide' });
}

/** Replaces the injected scoped build's text (null removes it). */
async function setKitCss(page: Page, css: string | null): Promise<void> {
  await page.evaluate(text => {
    const style = document.getElementById('ah-ui-kit-scoped');
    if (!style) throw new Error('the preview did not inject #ah-ui-kit-scoped');
    style.textContent = text ?? '';
  }, css);
  await settle(page);
}

const digest = (png: Buffer) => createHash('sha256').update(png).digest('hex').slice(0, 16);

/**
 * Every element's computed style under the story root (pseudo-elements too),
 * as one string per element: what a stylesheet can change, independent of
 * how the page is painted.
 */
async function computedStyles(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    const elements = [...document.querySelectorAll('#storybook-root *')];
    elements.forEach((el, i) => {
      for (const pseudo of [null, '::before', '::after']) {
        const style = getComputedStyle(el, pseudo);
        const parts: string[] = [];
        for (let k = 0; k < style.length; k++) {
          const name = style.item(k);
          parts.push(`${name}:${style.getPropertyValue(name)}`);
        }
        out.push(`${i}<${el.tagName.toLowerCase()}>${pseudo ?? ''} ${parts.join(';')}`);
      }
    });
    return out;
  });
}

/** The elements whose computed style differs between two snapshots (first few). */
function styleDifferences(a: string[], b: string[]): string[] {
  const diffs: string[] = [];
  if (a.length !== b.length) diffs.push(`element count ${a.length} vs ${b.length}`);
  for (let i = 0; i < Math.min(a.length, b.length) && diffs.length < 5; i++) {
    if (a[i] === b[i]) continue;
    const pa = a[i]!.split(';');
    const pb = new Set(b[i]!.split(';'));
    const changed = pa.filter(x => !pb.has(x)).slice(0, 4);
    diffs.push(`${a[i]!.split(' ')[0]}: ${changed.join(' | ')}`);
  }
  return diffs;
}

// ------------------------------------------------------------------ leak --

/** The scoped build with one element rule's scope removed: the falsifier. */
function unscopedButtonRule(css: string): string {
  const scoped = '  button:where(.ah-kit, .ah-kit *) {';
  if (!css.includes(scoped)) throw new Error('the scoped build has no button rule to unscope');
  return css.replace(scoped, '  button {');
}

async function leakCheck(page: Page): Promise<void> {
  const stories = await representativeStories(page);
  check(stories.length === 3, `three representative stories: ${stories.map(s => s.id).join(', ')}`);
  let falsified = false;
  const seen = { table: 0, button: 0, input: 0 };
  for (const story of stories) {
    for (const theme of LEAK_THEMES) {
      await openStory(page, story.id, theme);
      // Anti-vacuity: the pages compared hold the elements the kit styles.
      const counts = await page.evaluate(() => ({
        table: document.querySelectorAll('#storybook-root table').length,
        button: document.querySelectorAll('#storybook-root button').length,
        input: document.querySelectorAll('#storybook-root input, #storybook-root textarea').length,
      }));
      seen.table += counts.table;
      seen.button += counts.button;
      seen.input += counts.input;
      const withKit = await shot(page);
      const stylesWith = await computedStyles(page);
      await setKitCss(page, null);
      const without = await shot(page);
      const stylesWithout = await computedStyles(page);
      const styleDiffs = styleDifferences(stylesWith, stylesWithout);
      check(
        styleDiffs.length === 0 && stylesWith.length > 0,
        `no computed style changes: ${story.id} in ${theme} (${stylesWith.length / 3} elements)${styleDiffs.length ? ': ' + styleDiffs.join('; ') : ''}`,
      );
      const same = withKit.equals(without);
      if (!same) {
        writeFileSync(join(OUT, `leak-${story.id}-${theme}-with.png`), withKit);
        writeFileSync(join(OUT, `leak-${story.id}-${theme}-without.png`), without);
      }
      check(same, `no leak: ${story.id} in ${theme} (${digest(withKit)} vs ${digest(without)})`);
      await setKitCss(page, unscopedButtonRule(SCOPED_CSS));
      const mutated = await shot(page);
      if (!mutated.equals(without)) falsified = true;
      log(`falsifier on ${story.id} in ${theme}: ${mutated.equals(without) ? 'same' : 'differs'}`);
      await setKitCss(page, SCOPED_CSS);
    }
  }
  check(
    seen.table > 0 && seen.button > 0 && seen.input > 0,
    `the compared pages render tables, buttons and inputs (${JSON.stringify(seen)})`,
  );
  check(falsified, 'falsifier: an unscoped kit button rule changes at least one WebUI story');
}

// ------------------------------------------------------- catalog snapshots --

/** `#rrggbb` → `rgb(r, g, b)`, as getComputedStyle reports an opaque colour. */
function asComputed(value: string): string {
  const m = /^#([0-9a-f]{6})$/i.exec(value.trim());
  if (!m) return value.trim();
  const [r, g, b] = [0, 2, 4].map(i => parseInt(m[1]!.slice(i, i + 2), 16));
  return `rgb(${r}, ${g}, ${b})`;
}

interface Probe {
  button: string;
  badge: string;
  input: string;
}

/** The computed colours of a kit button, badge and input, in the panel or the frame. */
async function probe(page: Page, where: 'panel' | 'document'): Promise<Probe> {
  // A colour change can animate (the kit's transitions): read the end state.
  await page.evaluate(async () => {
    const frame = document.querySelector(
      '[data-testid="ui-kit-document-frame"]',
    ) as HTMLIFrameElement | null;
    const docs = [document, ...(frame?.contentDocument ? [frame.contentDocument] : [])];
    await Promise.all(
      docs.flatMap(d => d.getAnimations().map(a => a.finished.catch(() => undefined))),
    );
  });
  await settle(page);
  return page.evaluate(w => {
    const root =
      w === 'panel'
        ? document
        : (document.querySelector('[data-testid="ui-kit-document-frame"]') as HTMLIFrameElement)
            .contentDocument!;
    const css = (selector: string, property: string) => {
      const el = root.querySelector(selector);
      if (!el) throw new Error(`no ${selector}`);
      return getComputedStyle(el).getPropertyValue(property);
    };
    return {
      button: css('.ah-btn-primary', 'background-color'),
      badge: css('.ah-badge.ah-tone-success', 'color'),
      input: css('input[type="search"]', 'background-color'),
    };
  }, where);
}

function expected(themeId: string): Probe {
  const theme = THEMES.find(t => t.id === themeId)!;
  const kit = resolveKitTokens(APP_CSS, theme, 'feedback');
  return {
    button: asComputed(kit['--ah-action']!),
    badge: asComputed(kit['--ah-tone-success-text']!),
    input: asComputed(kit['--ah-input']!),
  };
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
    {
      timeout: 30_000,
    },
  );
  await settle(page);
}

async function catalogCheck(page: Page): Promise<void> {
  for (const story of CATALOG_STORIES) {
    const digests = new Set<string>();
    for (const theme of THEMES) {
      await openStory(page, story, theme.id);
      const png = await shot(page);
      writeFileSync(join(OUT, `catalog-${story}-${theme.id}.png`), png);
      const height = await page.evaluate(
        s =>
          s.endsWith('panel')
            ? (document.querySelector('[data-testid="ui-kit-catalog"]')?.getBoundingClientRect()
                .height ?? 0)
            : (document
                .querySelector('[data-testid="ui-kit-document-frame"]')
                ?.getBoundingClientRect().height ?? 0),
        story,
      );
      check(height > 600, `catalog ${story} renders in ${theme.id} (height ${Math.round(height)})`);
      digests.add(digest(png));
    }
    check(
      digests.size === THEMES.length,
      `catalog ${story}: ${digests.size} distinct captures for ${THEMES.length} themes`,
    );
  }

  for (const [story, where] of [
    [CATALOG_STORIES[0]!, 'panel'],
    [CATALOG_STORIES[1]!, 'document'],
  ] as const) {
    await openStory(page, story, 'dark');
    await page.evaluate(() => ((window as { __uiKitNoReload?: number }).__uiKitNoReload = 1));
    let previous = await probe(page, where);
    check(
      JSON.stringify(previous) === JSON.stringify(expected('dark')),
      `${where} in dark: ${JSON.stringify(previous)} = ${JSON.stringify(expected('dark'))}`,
    );
    for (const theme of ['light', 'fjord']) {
      await switchTheme(page, theme);
      const now = await probe(page, where);
      const want = expected(theme);
      check(
        JSON.stringify(now) === JSON.stringify(want),
        `${where} after switching to ${theme}: ${JSON.stringify(now)} = ${JSON.stringify(want)}`,
      );
      check(
        now.button !== previous.button &&
          now.badge !== previous.badge &&
          now.input !== previous.input,
        `${where}: the button, badge and input all changed on switching to ${theme}`,
      );
      previous = now;
    }
    const stillSamePage = await page.evaluate(
      () => (window as { __uiKitNoReload?: number }).__uiKitNoReload === 1,
    );
    check(stillSamePage, `${where}: the theme switches did not reload the page`);
  }
}

// ------------------------------------------------- extension panel (UIK-M3) --

const EXTENSION_STORY = 'design-system-extension-page-kit--in-the-panel-grid';
const KIT_FRAGMENT = '[data-testid="kit-fragment"]';
const PLAIN_FRAGMENT = '[data-testid="plain-fragment"]';

interface PanelProbe {
  thColor: string;
  thBackground: string;
  badgeColor: string;
  buttonBackground: string;
}

/** The computed colours of the kit fragment's table header, badge and primary button. */
async function panelProbe(page: Page): Promise<PanelProbe> {
  await page.evaluate(async () => {
    await Promise.all(document.getAnimations().map(a => a.finished.catch(() => undefined)));
  });
  await settle(page);
  return page.evaluate(root => {
    const css = (selector: string, property: string) => {
      const el = document.querySelector(`${root} ${selector}`);
      if (!el) throw new Error(`no ${root} ${selector}`);
      return getComputedStyle(el).getPropertyValue(property);
    };
    return {
      thColor: css('[data-testid="kit-th"]', 'color'),
      thBackground: css('[data-testid="kit-th"]', 'background-color'),
      badgeColor: css('[data-testid="kit-badge"]', 'color'),
      buttonBackground: css('[data-testid="kit-primary"]', 'background-color'),
    };
  }, KIT_FRAGMENT);
}

/** What the panel probe must read in a theme: its tokens through the panel's bridge. */
function panelExpected(themeId: string): PanelProbe {
  const theme = THEMES.find(t => t.id === themeId)!;
  const kit = resolveKitTokens(APP_CSS, theme, 'panel');
  return {
    // The probed header is the sorted one (aria-sort), drawn in the heading colour.
    thColor: asComputed(kit['--ah-heading']!),
    thBackground: asComputed(kit['--ah-page']!),
    badgeColor: asComputed(kit['--ah-tone-success-text']!),
    buttonBackground: asComputed(kit['--ah-action']!),
  };
}

/** Every element's computed style under `selector` (the element included). */
async function subtreeStyles(page: Page, selector: string): Promise<string[]> {
  return page.evaluate(sel => {
    const root = document.querySelector(sel);
    if (!root) throw new Error(`no ${sel}`);
    const out: string[] = [];
    [root, ...root.querySelectorAll('*')].forEach((el, i) => {
      for (const pseudo of [null, '::before', '::after']) {
        const style = getComputedStyle(el, pseudo);
        const parts: string[] = [];
        for (let k = 0; k < style.length; k++) {
          const name = style.item(k);
          parts.push(`${name}:${style.getPropertyValue(name)}`);
        }
        out.push(`${i}<${el.tagName.toLowerCase()}>${pseudo ?? ''} ${parts.join(';')}`);
      }
    });
    return out;
  }, selector);
}

async function extensionCheck(page: Page): Promise<void> {
  const themes = ['dark', 'light', 'fjord'];
  // Negative control in every theme: the fragment without `ah-kit` renders
  // identically with and without the kit; the kit fragment beside it does not
  // (so switching the stylesheet off is seen at all).
  for (const theme of themes) {
    await openStory(page, EXTENSION_STORY, theme);
    const plain = page.locator(PLAIN_FRAGMENT);
    const kit = page.locator(KIT_FRAGMENT);
    const plainWith = await plain.screenshot({ animations: 'disabled', caret: 'hide' });
    const plainStylesWith = await subtreeStyles(page, PLAIN_FRAGMENT);
    const kitStylesWith = await subtreeStyles(page, KIT_FRAGMENT);
    await setKitCss(page, null);
    const plainWithout = await plain.screenshot({ animations: 'disabled', caret: 'hide' });
    const plainStylesWithout = await subtreeStyles(page, PLAIN_FRAGMENT);
    const kitStylesWithout = await subtreeStyles(page, KIT_FRAGMENT);
    await setKitCss(page, SCOPED_CSS);
    const diffs = styleDifferences(plainStylesWith, plainStylesWithout);
    if (!plainWith.equals(plainWithout)) {
      writeFileSync(join(OUT, `extension-plain-${theme}-with.png`), plainWith);
      writeFileSync(join(OUT, `extension-plain-${theme}-without.png`), plainWithout);
    }
    check(
      plainWith.equals(plainWithout) && diffs.length === 0 && plainStylesWith.length > 30,
      `negative control: the fragment without ah-kit is unchanged by the kit in ${theme} (${plainStylesWith.length / 3} elements)${diffs.length ? ': ' + diffs.join('; ') : ''}`,
    );
    check(
      styleDifferences(kitStylesWith, kitStylesWithout).length > 0,
      `the kit fragment changes when the kit is switched off in ${theme} (the toggle is seen)`,
    );
    writeFileSync(
      join(OUT, `extension-panel-${theme}.png`),
      await kit.screenshot({ animations: 'disabled', caret: 'hide' }),
    );
  }

  // The theme switch, live: no reload, every probed colour follows.
  await openStory(page, EXTENSION_STORY, 'dark');
  const vacuity = await page.evaluate(root => {
    const el = document.querySelector(root);
    return {
      kitRoot: !!el?.classList.contains('ah-kit'),
      th: el?.querySelectorAll('th').length ?? 0,
      badge: el?.querySelectorAll('.ah-badge').length ?? 0,
      primary: el?.querySelectorAll('.ah-btn-primary').length ?? 0,
      chart: el?.querySelectorAll('figure[data-ah-chart] svg rect').length ?? 0,
      box: !!el?.parentElement?.matches('.ah-plugin-box[data-ah-contribution]'),
    };
  }, KIT_FRAGMENT);
  check(
    vacuity.kitRoot &&
      vacuity.th >= 1 &&
      vacuity.badge >= 1 &&
      vacuity.primary >= 1 &&
      vacuity.chart > 0 &&
      vacuity.box,
    `vacuity: the fragment has the ah-kit root in a runtime box, a table header, a badge, a primary button and a drawn chart (${JSON.stringify(vacuity)})`,
  );
  await page.evaluate(() => ((window as { __uiKitNoReload?: number }).__uiKitNoReload = 1));
  let previous = await panelProbe(page);
  check(
    JSON.stringify(previous) === JSON.stringify(panelExpected('dark')),
    `extension panel in dark: ${JSON.stringify(previous)} = ${JSON.stringify(panelExpected('dark'))}`,
  );
  for (const theme of themes.slice(1)) {
    await switchTheme(page, theme);
    const now = await panelProbe(page);
    const want = panelExpected(theme);
    check(
      JSON.stringify(now) === JSON.stringify(want),
      `extension panel after switching to ${theme}: ${JSON.stringify(now)} = ${JSON.stringify(want)}`,
    );
    check(
      now.thColor !== previous.thColor &&
        now.thBackground !== previous.thBackground &&
        now.badgeColor !== previous.badgeColor &&
        now.buttonBackground !== previous.buttonBackground,
      `extension panel: the table header, badge and primary button all changed on switching to ${theme}`,
    );
    previous = now;
  }
  const stillSamePage = await page.evaluate(
    () => (window as { __uiKitNoReload?: number }).__uiKitNoReload === 1,
  );
  check(stillSamePage, 'extension panel: the theme switches did not reload the page');
}

// ------------------------------------------------------------------- main --

async function launch(): Promise<Browser> {
  const executablePath = process.env['PLAYWRIGHT_CHROMIUM_EXECUTABLE'];
  return chromium.launch({ headless: true, ...(executablePath ? { executablePath } : {}) });
}

async function main(): Promise<void> {
  mkdirSync(OUT, { recursive: true });
  writeFileSync(LOG, '');
  log(`storybook ${STORYBOOK}`);
  const browser = await launch();
  try {
    // Reduced motion: the preview's motion setting follows it (Design-System.md
    // → Motion), so transitions take no time and captures are not mid-way.
    const page = await browser.newPage({
      viewport: { width: 1280, height: 900 },
      deviceScaleFactor: 1,
      reducedMotion: 'reduce',
    });
    page.on('pageerror', error => log(`page error: ${error.message}`));
    // tsx compiles this script with esbuild's keepNames, which wraps a named
    // function inside a page.evaluate callback in a __name() call; the page
    // has no such helper. Defined as a string so it is not itself transformed.
    await page.addInitScript('globalThis.__name = globalThis.__name || (fn => fn);');
    if (CHECKS.has('leak')) await leakCheck(page);
    if (CHECKS.has('catalog')) await catalogCheck(page);
    if (CHECKS.has('extension')) await extensionCheck(page);
    if (CHECKS.has('monitors')) {
      await monitorsCheck({
        browser,
        page,
        out: OUT,
        baseline: MONITORS_BASELINE ? resolve(MONITORS_BASELINE) : undefined,
        before: process.argv.includes('--monitors-before'),
        appCss: APP_CSS,
        openStory: (p, id, theme) => openStory(p, id, theme),
        switchTheme,
        newPage: async () => {
          const p = await browser.newPage({ deviceScaleFactor: 1 });
          await p.addInitScript('globalThis.__name = globalThis.__name || (fn => fn);');
          return p;
        },
        check,
        log,
      });
    }
    check(CHECKS.size > 0, `checks run: ${[...CHECKS].join(', ')}`);
  } catch (error) {
    failures.push(`aborted: ${(error as Error).stack ?? error}`);
    log(`ABORT ${(error as Error).stack ?? error}`);
  } finally {
    await browser.close();
  }
  if (failures.length > 0) {
    const size = existsSync(LOG) ? statSync(LOG).size : 0;
    console.error(`ui-kit visual check: ${failures.length} failure(s); log ${LOG} (${size} bytes)`);
    for (const f of failures.slice(0, 10)) console.error(`  ${f.split('\n')[0]}`);
    process.exit(1);
  }
  console.log(`ui-kit visual check: passed; log ${LOG}`);
}

void main();
