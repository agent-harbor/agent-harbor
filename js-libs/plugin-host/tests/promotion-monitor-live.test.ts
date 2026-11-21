// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PMON-M2 "promotion-monitor panel renders on web": the real promotion monitor
 * in the real live plugin host (`src/serve.ts`, the process `ah-rest-server`
 * supervises, its worker threads, its NDJSON wire), over the phase fixtures.
 *
 * The host is started as the supervisor starts it, with an enablement file
 * (`AH_PLUGIN_HOST_ENABLEMENT_FILE`) that enables the monitor for one tenant
 * and carries its options (protocol 1.2): the 99 repositories of the
 * 2026-11-04 capture and `refresh-interval = "10m"`. `AH_PLUGIN_HTTP_FIXTURES`
 * points the monitor at `tests/fixtures/promotion-monitor/live/`, whose
 * recording replays the captured GraphQL responses
 * (`captured-2026-11-04/`) at the capture's clock, so no network is used and
 * the reader, the phase model and the renderers all run as in production.
 *
 * Checked on the frames the host writes to stdout:
 *
 * 1. the web frame lists every repository once, with the phase promotion-status
 *    computed for it (the capture's `index.json` `expected`, not this plugin's
 *    output), in promotion-status's urgency order, and every pull request it
 *    names as an `https` link with `data-ah-action="open-pr:<repo>"`; the
 *    frame carries `span: "row"`; the Session column shows "—" (owning
 *    sessions arrive in PMON-M3);
 * 2. the plugin schedules its next read 10 min out (the header's
 *    `next <time datetime>`, which the poller's armed delay sets);
 * 3. a `plugin/options` line setting `refresh-interval = "1m"` reschedules it
 *    1 min out, in the same worker: no new `activate` (no loading frame), no
 *    new read (the refresh time unchanged).
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import {
  appendFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PHASES, UNCLASSIFIED } from '../plugins/promotion-monitor/phases.mjs';
import { referencePluginsDir } from './helpers.js';

// A child process with real worker threads on a loaded host.
vi.setConfig({ testTimeout: 120_000 });

const TENANT = 'tenant-live';
const PANEL = 'promotion-monitor:promotions';
const FIXTURES = fileURLToPath(new URL('./fixtures/promotion-monitor', import.meta.url));
const RECORDING_DIR = join(FIXTURES, 'live');
const CLOCK_MS = Date.parse(
  (
    JSON.parse(readFileSync(join(RECORDING_DIR, 'promotion-monitor.json'), 'utf8')) as {
      clock: string;
    }
  ).clock,
);

type Expected = { phase: string; stabilisation: string | null; pr: number | null };
const INDEX = JSON.parse(
  readFileSync(join(FIXTURES, 'captured-2026-11-04/index.json'), 'utf8'),
) as { batches: { repos: string[] }[]; expected: Record<string, Expected> };
const REPOS = INDEX.batches.flatMap(b => b.repos);

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;
const cleanups: (() => void)[] = [];

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-promotion-monitor-live-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  for (const c of cleanups.splice(0)) c();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- the live host ------------------------------------------------------------

type WebFrame = { html: string; span?: unknown };

/** The real `serve.ts` over the reference plugins, the monitor enabled for {@link TENANT}. */
function serveMonitor(options: Record<string, unknown>): {
  child: ChildProcessWithoutNullStreams;
  web: WebFrame[];
  tui: string[];
  ready: Promise<void>;
  send: (msg: unknown) => void;
} {
  const repo = fileURLToPath(new URL('../../../', import.meta.url));
  const tsx = join(repo, 'node_modules/.bin/tsx');
  expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
  const dir = mkdtempSync(join(tmpdir(), 'ah-pmon-live-'));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  const enablement = join(dir, 'enablement.json');
  writeFileSync(
    enablement,
    JSON.stringify({
      tenants: { [TENANT]: ['promotion-monitor'] },
      options: { [TENANT]: { 'promotion-monitor': options } },
    }),
  );
  const child = spawn(tsx, [fileURLToPath(new URL('../src/serve.ts', import.meta.url))], {
    env: {
      ...process.env,
      AH_PLUGIN_HOST_PLUGINS_DIR: referencePluginsDir(),
      AH_PLUGIN_HOST_ENABLEMENT_FILE: enablement,
      AH_PLUGIN_HTTP_FIXTURES: RECORDING_DIR,
    },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  cleanups.push(() => child.kill('SIGTERM'));
  child.stderr.on('data', (d: Buffer) => log(`stderr: ${d.toString().trimEnd()}`));
  const web: WebFrame[] = [];
  const tui: string[] = [];
  const ready = new Promise<void>((resolve, reject) => {
    child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line.slice(0, 400)}`);
      const msg = JSON.parse(line) as {
        method: string;
        tenant?: string;
        params: Record<string, unknown>;
      };
      if (msg.params?.['contributionId'] === PANEL && msg.method === 'panel/web/frame') {
        web.push({ html: String(msg.params['html']), span: msg.params['span'] });
      } else if (msg.params?.['contributionId'] === PANEL && msg.method === 'panel/tui/frame') {
        tui.push(String(msg.params['ansi']));
      } else if (msg.method === 'ready') {
        resolve();
      }
    });
  });
  const send = (msg: unknown) => {
    log(`stdin: ${JSON.stringify(msg)}`);
    child.stdin.write(`${JSON.stringify(msg)}\n`);
  };
  return { child, web, tui, ready, send };
}

async function until(pred: () => boolean, what: string, ms = 90_000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}; log: ${logPath}`);
    await new Promise(r => setTimeout(r, 25));
  }
}

// ---- reading a frame ----------------------------------------------------------

/** The table rows of a web frame: repository, phase, and the row's markup. */
function rowsOf(html: string): { repo: string; phase: string; markup: string }[] {
  return [
    ...html.matchAll(/<tr ([^>]*data-repo="([^"]*)" data-phase="([^"]*)"[^>]*)>(.*?)<\/tr>/gs),
  ].map(m => ({ repo: m[2]!, phase: m[3]!, markup: m[4]! }));
}

/** The `datetime` of the header's next read, if the frame shows one. */
function nextRefresh(html: string): string | undefined {
  return /data-ah-next-refresh>next <time datetime="([^"]+)">/.exec(html)?.[1];
}

/** The `datetime` of the header's last refresh, if the frame shows one. */
function refreshedAt(html: string): string | undefined {
  return /refreshed <time datetime="([^"]+)">/.exec(html)?.[1];
}

const loaded = (f: WebFrame) =>
  f.html.includes('data-ah-status="ready"') && rowsOf(f.html).length > 0;
const ORDER = [...PHASES, ...UNCLASSIFIED];

describe('promotion-monitor panel renders on web', () => {
  it('lists every repository with its phase and pull request, and reschedules on an options update', async () => {
    const host = serveMonitor({ repos: REPOS, 'refresh-interval': '10m' });
    await host.ready;
    await until(() => host.web.some(loaded), 'the loaded web frame');
    const first = host.web.find(loaded)!;
    log(`first loaded frame:\n${first.html}`);

    // Vacuity guard: the monitor really started with no rows (its loading
    // frame) and the 99 repositories are the capture's, every phase present.
    expect(host.web[0]!.html).toContain('data-ah-status="loading"');
    expect(REPOS).toHaveLength(99);
    expect(new Set(Object.values(INDEX.expected).map(e => e.phase)).size).toBeGreaterThanOrEqual(9);

    // 1. Every repository once, with promotion-status's phase, in its order.
    expect(first.span).toBe('row');
    const rows = rowsOf(first.html);
    expect(rows.map(r => r.repo).sort()).toEqual([...REPOS].sort());
    for (const r of rows) {
      expect(r.phase, r.repo).toBe(INDEX.expected[r.repo]!.phase);
    }
    const rank = (p: string) => ORDER.indexOf(p);
    for (let i = 1; i < rows.length; i++) {
      const [a, b] = [rows[i - 1]!, rows[i]!];
      expect(
        rank(a.phase) < rank(b.phase) || (rank(a.phase) === rank(b.phase) && a.repo < b.repo),
        `${a.repo} (${a.phase}) before ${b.repo} (${b.phase})`,
      ).toBe(true);
    }
    // Each pull request promotion-status names is linked, with its action.
    const withPr = rows.filter(r => INDEX.expected[r.repo]!.pr !== null);
    expect(withPr.length).toBeGreaterThan(0);
    for (const r of withPr) {
      const pr = INDEX.expected[r.repo]!.pr!;
      expect(r.markup, r.repo).toMatch(
        new RegExp(
          `<a href="https://github\\.com/metacraft-labs/${r.repo.replace(/[.]/g, '\\.')}/pull/${pr}"[^>]* data-ah-action="open-pr:${r.repo.replace(/[.]/g, '\\.')}"[^>]*>#${pr}</a>`,
        ),
      );
    }
    // The owning session is unknown until PMON-M3: "—", never "no session".
    for (const r of rows) {
      expect(r.markup, r.repo).toContain('title="Owning sessions are not read yet">—</span>');
      expect(r.markup, r.repo).not.toContain('no session');
    }
    // The last refresh is shown: the read's time (the recording's clock).
    expect(refreshedAt(first.html)).toBe(new Date(CLOCK_MS).toISOString());

    // 2. The next read is 10 min out.
    await until(
      () => host.web.some(f => nextRefresh(f.html) !== undefined),
      'a frame with the next read',
    );
    expect(nextRefresh(host.web.at(-1)!.html)).toBe(new Date(CLOCK_MS + 10 * 60_000).toISOString());

    // 3. An options update to 1 min reschedules it, without a restart.
    const before = host.web.length;
    host.send({
      method: 'plugin/options',
      tenant: TENANT,
      params: {
        plugin: 'promotion-monitor',
        tenant: TENANT,
        options: { repos: REPOS, 'refresh-interval': '1m' },
      },
    });
    const oneMinute = new Date(CLOCK_MS + 60_000).toISOString();
    await until(
      () => host.web.slice(before).some(f => nextRefresh(f.html) === oneMinute),
      'the frame for the rescheduled read',
    );
    const after = host.web.slice(before);
    log(`frames after the update: ${after.length}`);
    for (const f of after) {
      // The same worker: no new activation (whose first frame is the loading
      // state) and no new read (the refresh time stays the first read's).
      expect(f.html).not.toContain('data-ah-status="loading"');
      expect(refreshedAt(f.html)).toBe(new Date(CLOCK_MS).toISOString());
      expect(rowsOf(f.html)).toHaveLength(99);
    }
    // The TUI frame follows the same state (its minSize box: no box was reported).
    expect(host.tui.length).toBeGreaterThan(0);
  });
});
