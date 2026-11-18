/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Measure how quickly Storybook stories populate under simulated network
 * conditions (specs/WebUI-Testing-Architecture.md, WTA-AREQ12).
 *
 * Each story is opened in a fresh Playwright page at
 * `<storybook-url>/iframe.html?id=<story>&globals=network:<profile>`. The
 * script collects the readiness marks the page records
 * (`ready:<element>:first` for first content, `ready:<element>` for
 * completion; see webui/shared/src/lib/readiness.ts) until no new mark has
 * appeared for `--quiet-ms`, or until `--timeout-ms`, and writes one JSON
 * document with a result per (story, profile).
 *
 * Usage:
 *   npx tsx scripts/measure-story-readiness.ts --story <id> [--story <id>...]
 *     [--profile <id|name>...]   network profiles (default: every profile)
 *     [--storybook-url <url>]    default http://127.0.0.1:6061
 *     [--quiet-ms <n>]           settle window after the last mark (default 1500)
 *     [--timeout-ms <n>]         per-run limit (default 30000)
 *     [--width <px> --height <px>] viewport (default 1280x720)
 *     [--output <file>]          write JSON there instead of stdout
 *
 * Bare arguments are taken as story ids. Profiles are listed in
 * src/stories/stand-in-network.ts (instant, lan, broadband, 4g, slow-3g).
 * Exit status: 0 when every run loaded (a story without marks reports an
 * empty `marks` array), 1 when a run failed to load, 2 on bad arguments.
 */

import { chromium, type Page } from 'playwright';
import { writeFileSync } from 'fs';

import {
  NETWORK_PROFILES,
  resolveNetworkProfile,
  type NetworkProfileId,
} from '../src/stories/stand-in-network';

interface Options {
  stories: string[];
  profiles: NetworkProfileId[];
  storybookUrl: string;
  quietMs: number;
  timeoutMs: number;
  width: number;
  height: number;
  output: string | undefined;
}

interface MarkResult {
  /** Mark name without the `ready:` prefix, e.g. `changes:first`. */
  name: string;
  element: string;
  phase: 'first' | 'complete';
  /** Milliseconds from navigation start of the story iframe. */
  ms: number;
}

interface RunResult {
  story: string;
  /** The profile requested on the URL. */
  profile: string;
  /** The profile the page actually ran under (the URL's profile, which a story's declared default does not replace). */
  effectiveProfile: string | null;
  url: string;
  marks: MarkResult[];
  firstMarkMs: number | null;
  lastMarkMs: number | null;
  /** Per element: first content and completion times. */
  elements: Record<string, { firstMs: number | null; completeMs: number | null }>;
  /** Time from navigation start until the story root had content. */
  renderedMs: number | null;
  /** True when the quiet window elapsed; false when the timeout cut the run short. */
  settled: boolean;
  error?: string;
}

function usage(message: string): never {
  console.error(`measure-story-readiness: ${message}`);
  console.error(
    'usage: measure-story-readiness.ts --story <id>... [--profile <id>...] [--storybook-url <url>] ' +
      '[--quiet-ms <n>] [--timeout-ms <n>] [--width <px>] [--height <px>] [--output <file>]',
  );
  process.exit(2);
}

function parseArgs(argv: string[]): Options {
  const options: Options = {
    stories: [],
    profiles: [],
    storybookUrl: 'http://127.0.0.1:6061',
    quietMs: 1500,
    timeoutMs: 30000,
    width: 1280,
    height: 720,
    output: undefined,
  };
  const ids = new Map<string, NetworkProfileId>(
    (Object.keys(NETWORK_PROFILES) as NetworkProfileId[]).map(id => [id, id]),
  );
  const value = (i: number, flag: string) => {
    const v = argv[i];
    if (v === undefined) usage(`${flag} needs a value`);
    return v;
  };
  const number = (i: number, flag: string) => {
    const n = Number(value(i, flag));
    if (!Number.isFinite(n) || n < 0) usage(`${flag} needs a non-negative number`);
    return n;
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i] as string;
    switch (arg) {
      case '--story':
        options.stories.push(value(++i, arg));
        break;
      case '--profile': {
        const raw = value(++i, arg);
        const profile = resolveNetworkProfile(raw);
        const id = [...ids.keys()].find(
          key => NETWORK_PROFILES[key as NetworkProfileId] === profile,
        ) as NetworkProfileId | undefined;
        if (!id) usage(`unknown profile '${raw}' (known: ${[...ids.keys()].join(', ')})`);
        options.profiles.push(id);
        break;
      }
      case '--storybook-url':
        options.storybookUrl = value(++i, arg).replace(/\/+$/, '');
        break;
      case '--quiet-ms':
        options.quietMs = number(++i, arg);
        break;
      case '--timeout-ms':
        options.timeoutMs = number(++i, arg);
        break;
      case '--width':
        options.width = number(++i, arg);
        break;
      case '--height':
        options.height = number(++i, arg);
        break;
      case '--output':
        options.output = value(++i, arg);
        break;
      case '--help':
      case '-h':
        usage('help');
        break;
      default:
        if (arg.startsWith('--')) usage(`unknown option ${arg}`);
        options.stories.push(arg);
    }
  }
  if (options.stories.length === 0) usage('no story ids given');
  if (options.profiles.length === 0) options.profiles = [...ids.values()];
  return options;
}

async function readMarks(page: Page): Promise<MarkResult[]> {
  return page.evaluate(() =>
    performance
      .getEntriesByType('mark')
      .filter(mark => mark.name.startsWith('ready:'))
      .map(mark => {
        const name = mark.name.slice('ready:'.length);
        const first = name.endsWith(':first');
        return {
          name,
          element: first ? name.slice(0, -':first'.length) : name,
          phase: first ? ('first' as const) : ('complete' as const),
          ms: Math.round(mark.startTime * 10) / 10,
        };
      })
      .sort((a, b) => a.ms - b.ms),
  );
}

async function measure(page: Page, options: Options, story: string, profile: string) {
  const url =
    `${options.storybookUrl}/iframe.html?id=${encodeURIComponent(story)}` +
    `&viewMode=story&globals=network:${encodeURIComponent(profile)}`;
  const result: RunResult = {
    story,
    profile,
    effectiveProfile: null,
    url,
    marks: [],
    firstMarkMs: null,
    lastMarkMs: null,
    elements: {},
    renderedMs: null,
    settled: false,
  };
  const deadline = Date.now() + options.timeoutMs;
  try {
    await page.goto(url, { waitUntil: 'load', timeout: options.timeoutMs });
    await page.waitForFunction(
      () => {
        const root = document.getElementById('storybook-root');
        return root !== null && root.childElementCount > 0;
      },
      undefined,
      { timeout: Math.max(1, deadline - Date.now()), polling: 25 },
    );
    result.renderedMs = await page.evaluate(() => Math.round(performance.now() * 10) / 10);
    // Storybook shows a story that threw by adding this class to <body>.
    const storyError = await page.evaluate(() =>
      document.body.classList.contains('sb-show-errordisplay')
        ? document.getElementById('error-message')?.textContent || 'story error'
        : null,
    );
    if (storyError) throw new Error(storyError);

    // Settle: no new mark for quietMs, measured from render or the last mark.
    let count = -1;
    let quietSince = Date.now();
    while (Date.now() < deadline) {
      const marks = await readMarks(page);
      if (marks.length !== count) {
        count = marks.length;
        quietSince = Date.now();
        result.marks = marks;
      } else if (Date.now() - quietSince >= options.quietMs) {
        result.settled = true;
        break;
      }
      await page.waitForTimeout(50);
    }
    result.effectiveProfile = await page.evaluate(() => window.__AH_NETWORK_PROFILE__ ?? null);
  } catch (error) {
    result.error =
      error instanceof Error ? (error.message.split('\n')[0] ?? error.message) : String(error);
  }
  const times = result.marks.map(mark => mark.ms);
  result.firstMarkMs = times.length ? Math.min(...times) : null;
  result.lastMarkMs = times.length ? Math.max(...times) : null;
  for (const mark of result.marks) {
    const entry = (result.elements[mark.element] ??= { firstMs: null, completeMs: null });
    if (mark.phase === 'first') entry.firstMs = mark.ms;
    else entry.completeMs = mark.ms;
  }
  return result;
}

declare global {
  interface Window {
    __AH_NETWORK_PROFILE__?: string;
  }
}

async function main(): Promise<void> {
  const options = parseArgs(process.argv.slice(2));
  const browser = await chromium.launch();
  const runs: RunResult[] = [];
  try {
    for (const story of options.stories) {
      for (const profile of options.profiles) {
        // A fresh context per run: nothing cached, navigation start is ours.
        const context = await browser.newContext({
          viewport: { width: options.width, height: options.height },
        });
        const page = await context.newPage();
        const run = await measure(page, options, story, profile);
        runs.push(run);
        console.error(
          `${story} @ ${profile}: ${run.error ? `error: ${run.error}` : `${run.marks.length} marks`}` +
            (run.lastMarkMs !== null ? `, last at ${run.lastMarkMs} ms` : '') +
            (run.error || run.settled ? '' : ' (timed out before settling)'),
        );
        await context.close();
      }
    }
  } finally {
    await browser.close();
  }
  const report = {
    storybookUrl: options.storybookUrl,
    quietMs: options.quietMs,
    timeoutMs: options.timeoutMs,
    viewport: { width: options.width, height: options.height },
    profiles: Object.fromEntries(options.profiles.map(id => [id, NETWORK_PROFILES[id]])),
    runs,
  };
  const json = `${JSON.stringify(report, (_key, v) => (v === Infinity ? null : v), 2)}\n`;
  if (options.output) writeFileSync(options.output, json);
  else process.stdout.write(json);
  if (runs.some(run => run.error)) process.exitCode = 1;
}

main().catch(error => {
  console.error(error);
  process.exit(1);
});
