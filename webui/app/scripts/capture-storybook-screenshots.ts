/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Capture Storybook story screenshots for visual design review.
 *
 * Usage:
 *   npx tsx scripts/capture-storybook-screenshots.ts [options]
 *
 * Review groups (the design campaign; groups live in design-review-groups.ts):
 *   --group <id>        Capture a review group: its stories x sizes x themes
 *                       (repeatable). Output: <output-dir>/<group>/<story>-<size>-<theme>.png
 *                       and <output-dir>/manifest.json (merged across runs).
 *   --list-groups       List the review groups with their story counts and exit
 *   --dry-run           Print the capture matrix and exit (with --group or --view)
 *   --round <name>      Name of the capture round (default: the date and time);
 *                       the default output dir is ~/.cache/ah/design-captures/<round>/
 *   --sizes <a,b>       Override the sizes (900,1280,1600,1920 or the old names)
 *   --themes <a,b>      Override the themes: any theme ids (dark, light, nocturne,
 *                       fjord, onyx, solar-dark, solar-light, daylight), `both`
 *                       (dark,light) or `all` (every theme)
 *   --wait-for <css>    Also wait for this selector to be visible before each shot
 *   --max-png-kb <n>    PNGs above this also get a JPEG review copy (default 400)
 *   --window-controls <none|macos|windows|linux-right|linux-left>
 *                       Render with the Storybook `windowControls` global: draws
 *                       the desktop app's OS window controls (the macOS traffic
 *                       lights, the Windows buttons, Electron's Linux buttons at
 *                       the right or the left) over full-page stories with the
 *                       production safe area applied from a simulated overlay
 *                       (WUI-SH-9). Screenshots end in -wc-<value>; the manifest
 *                       records it.
 *   --no-reuse          Re-shoot everything. By default a (story, size, theme,
 *                       window controls) already captured in this round, by this
 *                       run or an earlier one (manifest.json), is not shot again:
 *                       its PNG (and JPEG) is hard-linked into the other group's
 *                       directory and its manifest row copied. A shot whose play
 *                       function failed is always re-shot.
 *   --chunk <i>/<n>     Capture only the i-th (1-based) of n equal slices of the
 *                       deduplicated shot list, so one run stays under ~150 s (the
 *                       tool runner kills runs over ~180 s). The slices do not
 *                       depend on what the round already holds, so the n chunks can
 *                       run one after another or at the same time into one round;
 *                       each merges its rows into manifest.json under a lock file.
 *
 * View groups (the original mode; Storybook title prefixes):
 *   --view <name>       Capture only this view group
 *   --story <id>        Capture only this story id (repeatable; with --view or
 *                       --group, only the ids inside that group)
 *   --size <name>       Capture only this viewport size (wide|desktop|tablet|mobile|pixel|phone360|900|1280|1600|1920)
 *   --list              List available views and exit
 *   --theme <name>      Capture in this WebUI theme (a theme id, both or all); each
 *                       screenshot name then ends in the theme. Without it
 *                       stories render in the Storybook default theme.
 *
 * Common:
 *   --storybook-url     Storybook URL (default: http://localhost:6006)
 *   --output-dir        Output directory (default: screenshots/, or the round's
 *                       directory with --group/--round)
 *
 * Every capture waits for the story's play function to finish (stories that
 * open a popup click its trigger there), so a popup-open story is captured open.
 */

import { chromium, type Browser, type Page } from 'playwright';
import { createHash } from 'crypto';
import { execFileSync } from 'child_process';
import {
  closeSync,
  copyFileSync,
  existsSync,
  linkSync,
  mkdirSync,
  openSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'fs';
import { homedir } from 'os';
import { resolve, join, dirname, relative } from 'path';
import { fileURLToPath } from 'url';

import {
  DESIGN_SIZES,
  DESIGN_THEMES,
  REVIEW_GROUPS,
  type EntryOptions,
  type GroupEntry,
} from './design-review-groups';
import { THEME_IDS } from '../../shared/src/lib/themes';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const SIZES: Record<string, { width: number; height: number }> = {
  wide: { width: 1920, height: 1080 },
  desktop: { width: 1280, height: 720 },
  tablet: { width: 768, height: 1024 },
  mobile: { width: 390, height: 844 },
  // A Pixel 7, beside `mobile` (an iPhone 13) for the `phone` review group.
  pixel: { width: 412, height: 915 },
  // A 360 px phone, for the `phone` group's on-screen keyboard story.
  phone360: { width: 360, height: 640 },
  // The design campaign's sizes, named by width (specs/Design-System/WebUI/README.md).
  ...Object.fromEntries(DESIGN_SIZES.map(w => [w, { width: Number(w), height: 1000 }])),
};

/**
 * Every WebUI theme, as the Storybook `theme` toolbar global names them
 * (.storybook/preview.tsx reads the same registry). A group's default stays
 * DESIGN_THEMES (dark, light).
 */
const THEMES: string[] = [...THEME_IDS];

const platformExists = existsSync(resolve(__dirname, '../../../platform/src'));

interface StoryEntry {
  id: string;
  title: string;
  name: string;
  type: 'story' | 'docs';
}

interface StorybookIndex {
  v: number;
  entries: Record<string, StoryEntry>;
}

interface ViewGroup {
  description: string;
  storyIds: string[];
}

interface Options {
  view?: string;
  groups: string[];
  stories: string[];
  size?: string;
  sizes: string[];
  storybookUrl: string;
  outputDir?: string;
  round?: string;
  list: boolean;
  listGroups: boolean;
  dryRun: boolean;
  themes: string[];
  waitFor?: string;
  maxPngKb: number;
  /** The `windowControls` Storybook global (WINDOW_CONTROLS); unset leaves Storybook's default. */
  windowControls?: string;
  reuse: boolean;
  /** `--chunk i/n`: the 1-based slice index and the slice count. */
  chunk?: { index: number; count: number };
}

/** The values of the Storybook `windowControls` global (.storybook/window-controls.tsx). */
const WINDOW_CONTROLS = ['none', 'macos', 'windows', 'linux-right', 'linux-left'];

/** One screenshot to take. */
interface Shot {
  group: string;
  storyId: string;
  title: string;
  sizeName: string;
  theme: string | null;
  /** The `windowControls` global, when the run sets it. */
  windowControls: string | null;
  waitFor?: string;
}

/** A manifest row: one screenshot taken. */
interface ManifestEntry {
  group: string;
  storyId: string;
  title: string;
  size: string;
  width: number;
  height: number;
  theme: string | null;
  /** The Storybook `windowControls` global it was taken with (null: not set, Storybook's `none`). */
  windowControls?: string | null;
  file: string;
  sha256: string;
  bytes: number;
  /** A JPEG copy for review, written when the PNG is above --max-png-kb. */
  review?: { file: string; sha256: string; bytes: number };
  /** The story's render phase when captured; `errored` means its play function failed. */
  phase: string;
  timestamp: string;
  gitHead: string;
}

const list = (value: string | undefined): string[] =>
  (value ?? '')
    .split(',')
    .map(v => v.trim())
    .filter(Boolean);

const expandThemes = (values: string[]): string[] =>
  values.flatMap(t => (t === 'both' ? [...DESIGN_THEMES] : t === 'all' ? [...THEMES] : [t]));

/**
 * Parse CLI arguments into a structured options object.
 */
function parseArgs(argv: string[]): Options {
  const args = argv.slice(2);
  const opts: Options = {
    groups: [],
    stories: [],
    sizes: [],
    storybookUrl: 'http://localhost:6006',
    list: false,
    listGroups: false,
    dryRun: false,
    themes: [],
    maxPngKb: 400,
    reuse: true,
  };

  /** The value after a flag ('' when missing). */
  const next = (i: number) => args[i] ?? '';
  for (let i = 0; i < args.length; i++) {
    switch (args[i]) {
      case '--view':
        opts.view = next(++i);
        break;
      case '--group':
        opts.groups.push(...list(args[++i]));
        break;
      case '--story': {
        const id = args[++i];
        if (id) opts.stories.push(id);
        break;
      }
      case '--size':
        opts.size = next(++i);
        break;
      case '--sizes':
        opts.sizes = list(args[++i]);
        break;
      case '--storybook-url':
        opts.storybookUrl = args[++i] ?? opts.storybookUrl;
        break;
      case '--output-dir': {
        const dir = args[++i];
        if (dir) opts.outputDir = resolve(dir);
        break;
      }
      case '--round':
        opts.round = next(++i);
        break;
      case '--list':
        opts.list = true;
        break;
      case '--list-groups':
        opts.listGroups = true;
        break;
      case '--dry-run':
        opts.dryRun = true;
        break;
      case '--theme':
      case '--themes':
        opts.themes = expandThemes(list(args[++i]));
        break;
      case '--wait-for':
        opts.waitFor = next(++i);
        break;
      case '--max-png-kb':
        opts.maxPngKb = Number(args[++i] ?? opts.maxPngKb);
        break;
      case '--window-controls':
        opts.windowControls = next(++i);
        break;
      case '--no-reuse':
        opts.reuse = false;
        break;
      case '--chunk': {
        const value = next(++i);
        const match = /^(\d+)\/(\d+)$/.exec(value);
        const index = Number(match?.[1]);
        const count = Number(match?.[2]);
        if (!match || count < 1 || index < 1 || index > count) {
          console.error(`Bad --chunk "${value}": expected <i>/<n> with 1 <= i <= n`);
          process.exit(1);
        }
        opts.chunk = { index, count };
        break;
      }
      default:
        console.warn(`Unknown argument: ${args[i]}`);
    }
  }

  for (const t of opts.themes) {
    if (!THEMES.includes(t)) {
      console.error(`Unknown theme "${t}". Available: ${THEMES.join(', ')}, both, all`);
      process.exit(1);
    }
  }
  if (opts.windowControls !== undefined && !WINDOW_CONTROLS.includes(opts.windowControls)) {
    console.error(
      `Unknown --window-controls "${opts.windowControls}". Available: ${WINDOW_CONTROLS.join(', ')}`,
    );
    process.exit(1);
  }
  if (opts.size) opts.sizes = [opts.size];
  for (const size of opts.sizes) {
    if (!SIZES[size]) {
      console.error(`Unknown size "${size}". Available: ${Object.keys(SIZES).join(', ')}`);
      process.exit(1);
    }
  }
  for (const group of opts.groups) {
    if (!REVIEW_GROUPS[group]) {
      console.error(
        `Unknown review group "${group}". Available: ${Object.keys(REVIEW_GROUPS).join(', ')}`,
      );
      process.exit(1);
    }
  }
  return opts;
}

/**
 * Fetch the Storybook index.json and return all story entries.
 */
async function fetchStorybookIndex(storybookUrl: string): Promise<StorybookIndex> {
  const indexUrl = `${storybookUrl}/index.json`;
  const response = await fetch(indexUrl);
  if (!response.ok) {
    throw new Error(
      `Failed to fetch Storybook index at ${indexUrl} (${response.status}). ` +
        'Is Storybook running? Start it with: just webui-storybook',
    );
  }
  return (await response.json()) as StorybookIndex;
}

/** The renderable stories (not docs pages), without platform ones when the submodule is absent. */
function storyEntries(index: StorybookIndex): StoryEntry[] {
  return Object.values(index.entries).filter(
    entry => entry.type === 'story' && !(entry.title.startsWith('Platform') && !platformExists),
  );
}

/**
 * Group stories by their title path prefix (first segment before '/').
 * Only includes renderable stories (type === 'story'), not docs pages.
 */
function groupStoriesByPrefix(index: StorybookIndex): Record<string, ViewGroup> {
  const groups: Record<string, ViewGroup> = {};

  for (const entry of storyEntries(index)) {
    // Use the full title path as the group key, normalized to kebab-case
    const prefix = entry.title.split('/')[0] ?? entry.title;
    const groupKey = prefix.toLowerCase().replace(/\s+/g, '-');

    let group = groups[groupKey];
    if (!group) {
      group = {
        description: prefix,
        storyIds: [],
      };
      groups[groupKey] = group;
    }
    group.storyIds.push(entry.id);
  }

  return groups;
}

/** A review group's entries resolved against the index: story ids with their options, and the ids it names that do not exist. */
function resolveGroup(
  groupId: string,
  index: StorybookIndex,
): { stories: (EntryOptions & { id: string; title: string })[]; missing: string[] } {
  const group = REVIEW_GROUPS[groupId]!;
  const entries = storyEntries(index);
  const byId = new Map(entries.map(e => [e.id, e]));
  const seen = new Set<string>();
  const stories: (EntryOptions & { id: string; title: string })[] = [];
  const missing: string[] = [];
  const add = (entry: StoryEntry, options: EntryOptions) => {
    if (seen.has(entry.id)) return;
    seen.add(entry.id);
    stories.push({ ...options, id: entry.id, title: entry.title });
  };
  for (const raw of group.entries as GroupEntry[]) {
    const entry = typeof raw === 'string' ? { id: raw } : raw;
    const { sizes, themes, waitFor } = entry;
    const options: EntryOptions = {
      ...(sizes ? { sizes } : {}),
      ...(themes ? { themes } : {}),
      ...(waitFor ? { waitFor } : {}),
    };
    if ('id' in entry) {
      const found = byId.get(entry.id);
      if (found) add(found, options);
      else missing.push(entry.id);
    } else {
      const matches = entries.filter(e =>
        'title' in entry ? e.title === entry.title : e.title.startsWith(entry.titlePrefix),
      );
      if (matches.length === 0)
        missing.push('title' in entry ? entry.title : `${entry.titlePrefix}*`);
      for (const match of matches) add(match, options);
    }
  }
  return { stories, missing };
}

/** The screenshots a review group asks for, with the command line's overrides. */
function groupShots(groupId: string, index: StorybookIndex, opts: Options): Shot[] {
  const group = REVIEW_GROUPS[groupId]!;
  const { stories, missing } = resolveGroup(groupId, index);
  for (const id of missing) console.warn(`  [${groupId}] not in Storybook, skipped: ${id}`);
  const wanted = opts.stories.length > 0 ? new Set(opts.stories) : null;
  const shots: Shot[] = [];
  for (const story of stories) {
    if (wanted && !wanted.has(story.id)) continue;
    const sizes = opts.sizes.length > 0 ? opts.sizes : (story.sizes ?? group.sizes ?? DESIGN_SIZES);
    const themes =
      opts.themes.length > 0 ? opts.themes : (story.themes ?? group.themes ?? DESIGN_THEMES);
    const waitFor = opts.waitFor ?? story.waitFor;
    for (const sizeName of sizes) {
      for (const theme of themes) {
        shots.push({
          group: groupId,
          storyId: story.id,
          title: story.title,
          sizeName,
          theme,
          windowControls: opts.windowControls ?? null,
          ...(waitFor ? { waitFor } : {}),
        });
      }
    }
  }
  return shots;
}

/** A PNG smaller than this is a blank (single-colour) frame. */
const BLANK_PNG_BYTES = 12 * 1024;

/** The phases in which Storybook has finished a story, its play function included. */
const DONE_PHASES = ['finished', 'completed', 'errored', 'aborted'];

/**
 * Wait for a Storybook story iframe to be fully rendered, its play function
 * finished. Returns the render phase (`errored` when the play function threw).
 */
async function waitForStoryReady(page: Page, waitFor?: string): Promise<string> {
  // Wait for the storybook root to have content
  await page.waitForFunction(
    () => {
      const root = document.getElementById('storybook-root');
      return root && root.children.length > 0;
    },
    { timeout: 10000 },
  );

  // Wait for the play function (a popup-open story clicks its trigger there):
  // the preview's current render reaches a final phase once play has run.
  await page.waitForFunction(
    (done: string[]) => {
      const preview = (window as { __STORYBOOK_PREVIEW__?: { currentRender?: { phase?: string } } })
        .__STORYBOOK_PREVIEW__;
      return done.includes(preview?.currentRender?.phase ?? '');
    },
    DONE_PHASES,
    { timeout: 30000 },
  );
  const phase = await page.evaluate(
    () =>
      (window as { __STORYBOOK_PREVIEW__?: { currentRender?: { phase?: string } } })
        .__STORYBOOK_PREVIEW__?.currentRender?.phase ?? 'unknown',
  );

  // A story that renders asynchronously (e.g. an xterm.js terminal it imports
  // on mount) marks an element `data-story-loading` until it has drawn.
  await page.waitForFunction(() => !document.querySelector('[data-story-loading]'), {
    timeout: 15000,
  });

  if (waitFor) await page.locator(waitFor).first().waitFor({ state: 'visible', timeout: 15000 });

  // Wait for web fonts to load
  await page.evaluate(() => document.fonts.ready);

  // Allow CSS transitions and animations to settle
  await page.waitForTimeout(300);
  return phase;
}

/** Open a story at a size and theme and wait until it is ready; returns the render phase, or null when it failed to load. */
async function openStory(
  page: Page,
  storybookUrl: string,
  shot: Shot,
  size: { width: number; height: number },
): Promise<string | null> {
  // Storybook reads story globals from the iframe URL
  // (`globals=<name>:<value>;<name>:<value>`).
  const globalEntries = [
    ...(shot.theme ? [`theme:${shot.theme}`] : []),
    ...(shot.windowControls ? [`windowControls:${shot.windowControls}`] : []),
  ];
  const globals = globalEntries.length > 0 ? `&globals=${globalEntries.join(';')}` : '';
  const url = `${storybookUrl}/iframe.html?id=${encodeURIComponent(shot.storyId)}&viewMode=story${globals}`;
  try {
    await page.setViewportSize(size);
    await page.goto(url, { waitUntil: 'load', timeout: 15000 });
    const phase = await waitForStoryReady(page, shot.waitFor);
    if (phase === 'errored') {
      console.warn(
        `\n  WARN ${shot.storyId}: its play function failed (the popup may not be open)`,
      );
    }
    return phase;
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    console.warn(
      `\n  SKIP ${shot.storyId} @ ${shot.sizeName}${shot.theme ? ` (${shot.theme})` : ''}: ${msg}`,
    );
    return null;
  }
}

const sha256 = (buffer: Buffer) => createHash('sha256').update(buffer).digest('hex');

function gitHead(): string {
  try {
    return execFileSync('git', ['rev-parse', 'HEAD'], { cwd: __dirname, encoding: 'utf8' }).trim();
  } catch {
    return 'unknown';
  }
}

/** The default round name: the local date and time, e.g. 2026-11-21-1530. */
function defaultRound(): string {
  const d = new Date();
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}`;
}

/** Launch Chromium the way this machine needs it. */
async function launchBrowser(): Promise<Browser> {
  const launchOptions: Record<string, unknown> = { headless: true };

  // Prefer system Chrome on macOS (Nix-provided Chromium crashes with SIGBUS
  // due to DYLD_LIBRARY_PATH interference with Chrome's Mach IPC).
  if (process.env['PLAYWRIGHT_CHROMIUM_EXECUTABLE']) {
    launchOptions['executablePath'] = process.env['PLAYWRIGHT_CHROMIUM_EXECUTABLE'];
  } else if (
    process.platform === 'darwin' &&
    existsSync('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome')
  ) {
    launchOptions['executablePath'] =
      '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
    // Clear DYLD vars that cause Chrome crashes in Nix devshells
    delete process.env['DYLD_LIBRARY_PATH'];
    delete process.env['DYLD_FALLBACK_LIBRARY_PATH'];
  }

  console.log('Launching browser...');
  return chromium.launch(launchOptions);
}

/** Print the capture matrix (--dry-run). */
function printMatrix(shots: Shot[]): void {
  const byStory = new Map<string, Shot[]>();
  for (const shot of shots) {
    const key = `${shot.group}\t${shot.storyId}`;
    byStory.set(key, [...(byStory.get(key) ?? []), shot]);
  }
  let lastGroup = '';
  for (const [key, list] of byStory) {
    const [group, storyId] = key.split('\t');
    if (group !== lastGroup) {
      const count = new Set(shots.filter(s => s.group === group).map(s => s.storyId)).size;
      console.log(`\n[${group}] ${count} stories`);
      lastGroup = group!;
    }
    const sizes = [...new Set(list.map(s => s.sizeName))].join(',');
    const themes = [...new Set(list.map(s => s.theme ?? 'default'))].join(',');
    console.log(`  ${storyId}  ${sizes}  ${themes}`);
  }
  console.log(`\n${shots.length} screenshots`);
}

/** --list-groups: every review group with its story count; and Pages/* stories no group holds. */
function listGroups(index: StorybookIndex): void {
  console.log('\nReview groups (scripts/design-review-groups.ts):\n');
  const covered = new Set<string>();
  for (const [id, group] of Object.entries(REVIEW_GROUPS)) {
    const { stories, missing } = resolveGroup(id, index);
    stories.forEach(s => covered.add(s.id));
    const note = missing.length > 0 ? ` (${missing.length} not in Storybook)` : '';
    console.log(
      `  ${id.padEnd(26)} ${String(stories.length).padStart(4)} stories${note} — ${group.description}`,
    );
  }
  const uncovered = storyEntries(index).filter(
    e => (e.title === 'Pages' || e.title.startsWith('Pages/')) && !covered.has(e.id),
  );
  if (uncovered.length > 0) {
    console.log(`\nPages/* stories in no group: ${uncovered.map(e => e.id).join(', ')}`);
  }
  console.log(
    `\nSizes: ${DESIGN_SIZES.join(', ')} (and ${Object.keys(SIZES)
      .filter(s => !(DESIGN_SIZES as readonly string[]).includes(s))
      .join(', ')}); themes: ${THEMES.join(', ')}`,
  );
}

/** The file-name suffix of a `windowControls` global ('' when unset or `none`). */
function windowControlsSuffix(windowControls: string | null): string {
  return windowControls && windowControls !== 'none' ? `-wc-${windowControls}` : '';
}

/** What makes two screenshots the same picture: the story, size, theme and window controls. */
function shotKey(shot: {
  storyId: string;
  sizeName?: string;
  size?: string;
  theme: string | null;
  windowControls?: string | null;
}): string {
  return [
    shot.storyId,
    shot.sizeName ?? shot.size,
    shot.theme ?? 'default',
    shot.windowControls ?? 'none',
  ].join('|');
}

/** The 1-based `index`-th of `count` near-equal contiguous slices of `items`. */
function chunkOf<T>(items: T[], index: number, count: number): T[] {
  const from = Math.floor(((index - 1) * items.length) / count);
  const to = Math.floor((index * items.length) / count);
  return items.slice(from, to);
}

interface Manifest {
  round?: string;
  storybookUrl?: string;
  runs?: unknown[];
  entries?: ManifestEntry[];
}

function readManifest(path: string): Manifest {
  return existsSync(path) ? (JSON.parse(readFileSync(path, 'utf8')) as Manifest) : {};
}

/**
 * Run `update` on the round's manifest under a lock file, so chunks capturing
 * into one round at the same time do not lose each other's rows. A lock older
 * than a minute is a crashed run's and is broken.
 */
async function withManifestLock(manifestPath: string, update: () => void): Promise<void> {
  const lockPath = `${manifestPath}.lock`;
  for (let attempt = 0; ; attempt++) {
    try {
      closeSync(openSync(lockPath, 'wx'));
      break;
    } catch (err) {
      if ((err as NodeJS.ErrnoException).code !== 'EEXIST') throw err;
      try {
        if (Date.now() - statSync(lockPath).mtimeMs > 60_000) rmSync(lockPath, { force: true });
      } catch {
        // The holder released it meanwhile.
      }
      if (attempt > 600) throw new Error(`Timed out waiting for ${lockPath}`);
      await new Promise(done => setTimeout(done, 100));
    }
  }
  try {
    update();
  } finally {
    rmSync(lockPath, { force: true });
  }
}

/** Hard-link `from` to `to` (replacing `to`); a copy where a link cannot be made. */
function linkInto(from: string, to: string): void {
  if (resolve(from) === resolve(to)) return;
  mkdirSync(dirname(to), { recursive: true });
  rmSync(to, { force: true });
  try {
    linkSync(from, to);
  } catch {
    copyFileSync(from, to);
  }
}

/** The screenshot's path in the round without its extension: <group>/<story>-<size>-<theme>[-wc-<v>]. */
function shotBase(outputDir: string, shot: Shot): string {
  const safeId = shot.storyId.replace(/[^a-zA-Z0-9-]/g, '_');
  return join(
    outputDir,
    shot.group,
    `${safeId}-${shot.sizeName}-${shot.theme ?? 'default'}${windowControlsSuffix(shot.windowControls)}`,
  );
}

/** Capture review groups into the round's directory and merge the manifest. */
async function captureGroups(opts: Options, index: StorybookIndex): Promise<void> {
  const allShots = opts.groups.flatMap(group => groupShots(group, index, opts));
  // The deduplicated list: one picture per key; the other groups' shots of it
  // are hard links. Chunks slice this list, which depends only on the
  // arguments, never on what the round holds, so concurrent chunks agree.
  const byKey = new Map<string, Shot[]>();
  for (const shot of allShots) {
    const key = opts.reuse ? shotKey(shot) : `${shotKey(shot)}|${shot.group}`;
    byKey.set(key, [...(byKey.get(key) ?? []), shot]);
  }
  let keys = [...byKey.keys()];
  if (opts.chunk) keys = chunkOf(keys, opts.chunk.index, opts.chunk.count);
  const shots = keys.flatMap(key => byKey.get(key)!);
  if (opts.dryRun) {
    printMatrix(shots);
    console.log(
      `${keys.length} distinct pictures${opts.chunk ? ` (chunk ${opts.chunk.index}/${opts.chunk.count} of ${byKey.size})` : ''}`,
    );
    return;
  }
  const round = opts.round ?? defaultRound();
  const outputDir = opts.outputDir ?? join(homedir(), '.cache/ah/design-captures', round);
  mkdirSync(outputDir, { recursive: true });
  const manifestPath = join(outputDir, 'manifest.json');
  const head = gitHead();

  // What the round already holds (earlier runs, finished chunks): reusable
  // rows whose files are still there and whose play function did not fail.
  const existing = new Map<string, ManifestEntry>();
  if (opts.reuse) {
    for (const entry of readManifest(manifestPath).entries ?? []) {
      if (entry.phase === 'errored' || !existsSync(join(outputDir, entry.file))) continue;
      if (entry.review && !existsSync(join(outputDir, entry.review.file))) continue;
      existing.set(shotKey(entry), entry);
    }
  }

  /** The row of `shot` made from an already-taken `source`: its files hard-linked into the shot's path. */
  const reuseRow = (shot: Shot, source: ManifestEntry): ManifestEntry => {
    const base = shotBase(outputDir, shot);
    linkInto(join(outputDir, source.file), `${base}.png`);
    const row: ManifestEntry = {
      ...source,
      group: shot.group,
      title: shot.title,
      file: relative(outputDir, `${base}.png`),
    };
    if (source.review) {
      linkInto(join(outputDir, source.review.file), `${base}.jpg`);
      row.review = { ...source.review, file: relative(outputDir, `${base}.jpg`) };
    } else {
      rmSync(`${base}.jpg`, { force: true });
    }
    return row;
  };

  const taken: ManifestEntry[] = [];
  let skipped = 0;
  let reused = 0;
  const toShoot = keys.filter(key => !existing.has(key));
  console.log(
    `Capturing ${toShoot.length} pictures (${shots.length} screenshots, ` +
      `${shots.length - toShoot.length} from earlier runs of the round) into ${outputDir}...\n`,
  );

  const browser = toShoot.length > 0 ? await launchBrowser() : null;
  const page = browser ? await (await browser.newContext()).newPage() : null;
  for (const key of keys) {
    const [first, ...others] = byKey.get(key)!;
    let source = existing.get(key);
    let firstRow: ManifestEntry | undefined;
    if (source) {
      firstRow = reuseRow(first!, source);
      reused++;
    } else {
      const shot = first!;
      const size = SIZES[shot.sizeName]!;
      let phase = await openStory(page!, opts.storybookUrl, shot, size);
      if (phase === null) {
        skipped += 1 + others.length;
        continue;
      }
      const base = shotBase(outputDir, shot);
      mkdirSync(dirname(base), { recursive: true });
      let png = await page!.screenshot({ path: `${base}.png`, fullPage: true });
      // A frame of one colour (a story caught before it painted) compresses to
      // a few KB: open the story again once and shoot it again.
      if (png.length < BLANK_PNG_BYTES) {
        process.stderr.write(`\n  WARN ${shot.storyId}: a blank frame; capturing it again`);
        const again = await openStory(page!, opts.storybookUrl, shot, size);
        if (again !== null) {
          phase = again;
          png = await page!.screenshot({ path: `${base}.png`, fullPage: true });
        }
      }
      firstRow = {
        group: shot.group,
        storyId: shot.storyId,
        title: shot.title,
        size: shot.sizeName,
        width: size.width,
        height: size.height,
        theme: shot.theme,
        windowControls: shot.windowControls,
        file: relative(outputDir, `${base}.png`),
        sha256: sha256(png),
        bytes: png.length,
        phase,
        timestamp: new Date().toISOString(),
        gitHead: head,
      };
      // Reviewers get images up to ~400 KB: a larger PNG also gets a JPEG copy.
      if (png.length > opts.maxPngKb * 1024) {
        const jpeg = await page!.screenshot({
          path: `${base}.jpg`,
          fullPage: true,
          type: 'jpeg',
          quality: 80,
        });
        firstRow.review = {
          file: relative(outputDir, `${base}.jpg`),
          sha256: sha256(jpeg),
          bytes: jpeg.length,
        };
      } else if (existsSync(`${base}.jpg`)) {
        rmSync(`${base}.jpg`);
      }
      source = firstRow;
    }
    taken.push(firstRow);
    for (const other of others) {
      taken.push(reuseRow(other, source));
      reused++;
    }
    process.stdout.write(
      `  ${taken.length}/${shots.length} ${first!.storyId} @ ${first!.sizeName} ${first!.theme}\r`,
    );
  }
  await browser?.close();

  // One manifest per round: this run's rows replace earlier rows for the same
  // files. Merged under the lock, re-reading what concurrent chunks wrote.
  await withManifestLock(manifestPath, () => {
    const previous = readManifest(manifestPath);
    const files = new Set(taken.map(e => e.file));
    const manifest: Manifest = {
      round,
      storybookUrl: opts.storybookUrl,
      runs: [
        ...(previous.runs ?? []),
        {
          timestamp: new Date().toISOString(),
          gitHead: head,
          groups: opts.groups,
          args: process.argv.slice(2),
          ...(opts.windowControls ? { windowControls: opts.windowControls } : {}),
          ...(opts.chunk ? { chunk: `${opts.chunk.index}/${opts.chunk.count}` } : {}),
          captured: taken.length - reused,
          reused,
          skipped,
        },
      ],
      entries: [...(previous.entries ?? []).filter(e => !files.has(e.file)), ...taken],
    };
    const temporary = `${manifestPath}.${process.pid}.tmp`;
    writeFileSync(temporary, `${JSON.stringify(manifest, null, 2)}\n`);
    renameSync(temporary, manifestPath);
  });

  const failedPlays = taken.filter(e => e.phase === 'errored').length;
  const bytes = taken.reduce((sum, e) => sum + statSync(join(outputDir, e.file)).size, 0);
  console.log(
    `\n\nDone. Captured: ${taken.length - reused}, Reused: ${reused}, Skipped: ${skipped}, ` +
      `Play failures: ${failedPlays}, ${(bytes / 1024 / 1024).toFixed(1)} MB of PNG`,
  );
  console.log(`Screenshots saved to: ${outputDir}`);
  console.log(`Manifest: ${manifestPath}`);
}

async function main(): Promise<void> {
  const opts = parseArgs(process.argv);

  // Fetch story index from Storybook
  console.log(`Fetching Storybook index from ${opts.storybookUrl}...`);
  let index: StorybookIndex;
  try {
    index = await fetchStorybookIndex(opts.storybookUrl);
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }

  if (opts.listGroups) {
    listGroups(index);
    return;
  }
  if (opts.groups.length > 0) {
    await captureGroups(opts, index);
    return;
  }
  // --round without --group: the view groups below, into the round's directory.
  const outputDir =
    opts.outputDir ??
    (opts.round
      ? join(homedir(), '.cache/ah/design-captures', opts.round)
      : resolve(__dirname, '../screenshots'));

  const viewGroups = groupStoriesByPrefix(index);
  const groupNames = Object.keys(viewGroups).sort();

  // --list: print available views and exit
  if (opts.list) {
    console.log('\nAvailable view groups:\n');
    for (const name of groupNames) {
      const group = viewGroups[name]!;
      console.log(`  ${name} (${group.storyIds.length} stories) — ${group.description}`);
    }
    console.log(`\nAvailable sizes: ${Object.keys(SIZES).join(', ')}`);
    console.log('Review groups: --list-groups');
    return;
  }

  // Validate --view filter
  if (opts.view && !viewGroups[opts.view]) {
    console.error(
      `Unknown view group "${opts.view}". Available: ${groupNames.join(', ')}\n` +
        'Use --list to see all groups.',
    );
    process.exit(1);
  }

  // Determine which groups and sizes to capture
  let targetGroups: Record<string, ViewGroup> = opts.view
    ? { [opts.view]: viewGroups[opts.view]! }
    : viewGroups;
  if (opts.stories.length > 0) {
    const wanted = new Set(opts.stories);
    targetGroups = Object.fromEntries(
      Object.entries(targetGroups)
        .map(([k, g]) => [k, { ...g, storyIds: g.storyIds.filter(id => wanted.has(id)) }] as const)
        .filter(([, g]) => g.storyIds.length > 0),
    );
    const found = new Set(Object.values(targetGroups).flatMap(g => g.storyIds));
    const missing = opts.stories.filter(id => !found.has(id));
    if (missing.length > 0) {
      console.error(`Unknown story id(s): ${missing.join(', ')}`);
      process.exit(1);
    }
  }
  const sizeNames = opts.sizes.length > 0 ? opts.sizes : ['wide', 'desktop', 'tablet', 'mobile'];
  const targetThemes: (string | null)[] = opts.themes.length > 0 ? opts.themes : [null];
  const titles = new Map(storyEntries(index).map(e => [e.id, e.title]));

  if (opts.dryRun) {
    printMatrix(
      Object.entries(targetGroups).flatMap(([group, g]) =>
        g.storyIds.flatMap(storyId =>
          sizeNames.flatMap(sizeName =>
            targetThemes.map(theme => ({
              group,
              storyId,
              title: titles.get(storyId) ?? '',
              sizeName,
              theme,
              windowControls: opts.windowControls ?? null,
            })),
          ),
        ),
      ),
    );
    return;
  }

  // Clean output directory on full regeneration (no filters)
  if (
    !opts.view &&
    opts.sizes.length === 0 &&
    opts.stories.length === 0 &&
    !opts.round &&
    existsSync(outputDir)
  ) {
    console.log(`Cleaning output directory: ${outputDir}`);
    rmSync(outputDir, { recursive: true });
  }
  mkdirSync(outputDir, { recursive: true });

  const browser = await launchBrowser();
  const context = await browser.newContext();
  const page: Page = await context.newPage();

  let captured = 0;
  let skipped = 0;
  const totalStories = Object.values(targetGroups).reduce(
    (sum, g) => sum + (g?.storyIds.length ?? 0),
    0,
  );
  const totalScreenshots = totalStories * sizeNames.length * targetThemes.length;

  console.log(
    `Capturing ${totalScreenshots} screenshots ` +
      `(${totalStories} stories x ${sizeNames.length} sizes x ${targetThemes.length} themes)...\n`,
  );

  for (const [groupName, groupEntry] of Object.entries(targetGroups)) {
    const group = groupEntry!;
    console.log(`[${groupName}] ${group.description} (${group.storyIds.length} stories)`);

    for (const storyId of group.storyIds) {
      for (const sizeName of sizeNames) {
        for (const theme of targetThemes) {
          const shot: Shot = {
            group: groupName,
            storyId,
            title: '',
            sizeName,
            theme,
            windowControls: opts.windowControls ?? null,
          };
          const phase = await openStory(page, opts.storybookUrl, shot, SIZES[sizeName]!);
          if (phase === null) {
            skipped++;
            continue;
          }
          // Sanitize story ID for use as filename (replace -- and special chars)
          const safeId = storyId.replace(/[^a-zA-Z0-9-]/g, '_');
          const filename = `${safeId}-${sizeName}${theme ? `-${theme}` : ''}${windowControlsSuffix(shot.windowControls)}.png`;
          await page.screenshot({ path: join(outputDir, filename), fullPage: true });
          captured++;
          process.stdout.write(`  ${captured}/${totalScreenshots} ${storyId} @ ${sizeName}\r`);
        }
      }
    }
    console.log('');
  }

  await browser.close();

  console.log(`\nDone. Captured: ${captured}, Skipped: ${skipped}`);
  console.log(`Screenshots saved to: ${outputDir}`);
}

main().catch(err => {
  console.error('Fatal error:', err);
  process.exit(1);
});
