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
 * Options:
 *   --view <name>       Capture only this view group
 *   --story <id>        Capture only this story id (repeatable; with --view,
 *                       only the ids inside that group)
 *   --size <name>       Capture only this viewport size (wide|desktop|tablet|mobile)
 *   --storybook-url     Storybook URL (default: http://localhost:6006)
 *   --output-dir        Output directory (default: screenshots/)
 *   --list              List available views and exit
 *   --theme <name>      Capture in this WebUI theme (dark|light|both); each
 *                       screenshot name then ends in the theme. Without it
 *                       stories render in the Storybook default theme.
 */

import { chromium, type Browser, type Page } from 'playwright';
import { existsSync, mkdirSync, rmSync } from 'fs';
import { resolve, join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = dirname(__filename);

const SIZES: Record<string, { width: number; height: number }> = {
  wide: { width: 1920, height: 1080 },
  desktop: { width: 1280, height: 720 },
  tablet: { width: 768, height: 1024 },
  mobile: { width: 390, height: 844 },
};

/** The WebUI themes, as the Storybook `theme` toolbar global names them (.storybook/preview.tsx). */
const THEMES = ['dark', 'light'];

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

/**
 * Parse CLI arguments into a structured options object.
 */
function parseArgs(argv: string[]): {
  view?: string;
  stories: string[];
  size?: string;
  storybookUrl: string;
  outputDir: string;
  list: boolean;
  themes: string[];
} {
  const args = argv.slice(2);
  let view: string | undefined;
  let size: string | undefined;
  let storybookUrl = 'http://localhost:6006';
  let outputDir = resolve(__dirname, '../screenshots');
  let list = false;
  let themes: string[] = [];
  const stories: string[] = [];

  for (let i = 0; i < args.length; i++) {
    switch (args[i]) {
      case '--view':
        view = args[++i];
        break;
      case '--story': {
        const id = args[++i];
        if (id) stories.push(id);
        break;
      }
      case '--size':
        size = args[++i];
        break;
      case '--storybook-url':
        storybookUrl = args[++i] ?? storybookUrl;
        break;
      case '--output-dir':
        outputDir = resolve(args[++i] ?? outputDir);
        break;
      case '--list':
        list = true;
        break;
      case '--theme': {
        const t = args[++i];
        themes = t === 'both' ? [...THEMES] : t ? [t] : [];
        break;
      }
      default:
        console.warn(`Unknown argument: ${args[i]}`);
    }
  }

  for (const t of themes) {
    if (!THEMES.includes(t)) {
      console.error(`Unknown theme "${t}". Available: ${THEMES.join(', ')}, both`);
      process.exit(1);
    }
  }

  if (size && !SIZES[size]) {
    console.error(`Unknown size "${size}". Available: ${Object.keys(SIZES).join(', ')}`);
    process.exit(1);
  }

  return {
    ...(view !== undefined ? { view } : {}),
    stories,
    ...(size !== undefined ? { size } : {}),
    storybookUrl,
    outputDir,
    list,
    themes,
  };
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

/**
 * Group stories by their title path prefix (first segment before '/').
 * Only includes renderable stories (type === 'story'), not docs pages.
 */
function groupStoriesByPrefix(index: StorybookIndex): Record<string, ViewGroup> {
  const groups: Record<string, ViewGroup> = {};

  for (const entry of Object.values(index.entries)) {
    if (entry.type !== 'story') continue;

    // Skip platform stories if the submodule is not checked out
    if (entry.title.startsWith('Platform') && !platformExists) continue;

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

/**
 * Wait for a Storybook story iframe to be fully rendered.
 */
async function waitForStoryReady(page: Page): Promise<void> {
  // Wait for the storybook root to have content
  await page.waitForFunction(
    () => {
      const root = document.getElementById('storybook-root');
      return root && root.children.length > 0;
    },
    { timeout: 10000 },
  );

  // A story that renders asynchronously (e.g. an xterm.js terminal it imports
  // on mount) marks an element `data-story-loading` until it has drawn.
  await page.waitForFunction(() => !document.querySelector('[data-story-loading]'), {
    timeout: 15000,
  });

  // Wait for web fonts to load
  await page.evaluate(() => document.fonts.ready);

  // Allow CSS transitions and animations to settle
  await page.waitForTimeout(300);
}

/**
 * Capture a screenshot of a single story at a given viewport size.
 */
async function captureStory(
  page: Page,
  storybookUrl: string,
  storyId: string,
  sizeName: string,
  size: { width: number; height: number },
  outputDir: string,
  theme: string | null,
): Promise<string | null> {
  // Storybook reads story globals from the iframe URL (`globals=<name>:<value>`).
  const globals = theme ? `&globals=theme:${theme}` : '';
  const url = `${storybookUrl}/iframe.html?id=${encodeURIComponent(storyId)}&viewMode=story${globals}`;

  try {
    await page.setViewportSize(size);
    await page.goto(url, { waitUntil: 'load', timeout: 15000 });
    await waitForStoryReady(page);
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    console.warn(`  SKIP ${storyId} @ ${sizeName}${theme ? ` (${theme})` : ''}: ${msg}`);
    return null;
  }

  // Sanitize story ID for use as filename (replace -- and special chars)
  const safeId = storyId.replace(/[^a-zA-Z0-9-]/g, '_');
  const filename = `${safeId}-${sizeName}${theme ? `-${theme}` : ''}.png`;
  const filepath = join(outputDir, filename);

  await page.screenshot({ path: filepath, fullPage: true });
  return filepath;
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
  const targetSizes = opts.size ? { [opts.size]: SIZES[opts.size]! } : SIZES;

  // Clean output directory on full regeneration (no filters)
  if (!opts.view && !opts.size && opts.stories.length === 0 && existsSync(opts.outputDir)) {
    console.log(`Cleaning output directory: ${opts.outputDir}`);
    rmSync(opts.outputDir, { recursive: true });
  }
  mkdirSync(opts.outputDir, { recursive: true });

  // Launch browser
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
  const browser: Browser = await chromium.launch(launchOptions);
  const context = await browser.newContext();
  const page: Page = await context.newPage();

  let captured = 0;
  let skipped = 0;
  const totalStories = Object.values(targetGroups).reduce(
    (sum, g) => sum + (g?.storyIds.length ?? 0),
    0,
  );
  const targetThemes: (string | null)[] = opts.themes.length > 0 ? opts.themes : [null];
  const totalScreenshots = totalStories * Object.keys(targetSizes).length * targetThemes.length;

  console.log(
    `Capturing ${totalScreenshots} screenshots ` +
      `(${totalStories} stories x ${Object.keys(targetSizes).length} sizes x ${targetThemes.length} themes)...\n`,
  );

  for (const [groupName, groupEntry] of Object.entries(targetGroups)) {
    const group = groupEntry!;
    console.log(`[${groupName}] ${group.description} (${group.storyIds.length} stories)`);

    for (const storyId of group.storyIds) {
      for (const [sizeName, sizeEntry] of Object.entries(targetSizes)) {
        const size = sizeEntry!;
        for (const theme of targetThemes) {
          const result = await captureStory(
            page,
            opts.storybookUrl,
            storyId,
            sizeName,
            size,
            opts.outputDir,
            theme,
          );
          if (result) {
            captured++;
            process.stdout.write(`  ${captured}/${totalScreenshots} ${storyId} @ ${sizeName}\r`);
          } else {
            skipped++;
          }
        }
      }
    }
    console.log('');
  }

  await browser.close();

  console.log(`\nDone. Captured: ${captured}, Skipped: ${skipped}`);
  console.log(`Screenshots saved to: ${opts.outputDir}`);
}

main().catch(err => {
  console.error('Fatal error:', err);
  process.exit(1);
});
