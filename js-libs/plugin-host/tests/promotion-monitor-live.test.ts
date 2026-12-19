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
 *    frame carries `span: "row"`; the Session column shows "—" (this test's
 *    core answers the monitor's `sessions/query` that it has no session
 *    source, so owners are unknown);
 * 2. the plugin schedules its next read 10 min out (the header's
 *    `next <time datetime>`, which the poller's armed delay sets);
 * 3. a `plugin/options` line setting `refresh-interval = "1m"` reschedules it
 *    1 min out, in the same worker: no new `activate` (no loading frame), no
 *    new read (the refresh time unchanged);
 * 4. (PMON-M3; its own test, "promotion-monitor inbox lines from the live
 *    host", in a host started at a 1 h refresh interval) the host writes an `inbox/upsert` line for the
 *    `promotion-monitor:promotion-needs` contribution per repository that
 *    needs someone: one per repository promotion-status put in
 *    anomaly-several-open, step5-owed or pr-closed-unmerged, and one per
 *    pr-red repository whose quiet time passed (the capture has no head commit
 *    date, so the branch age decides at the default 6 h; none for the 35
 *    stale-stabilising rows, whose owners are unknown); `pr-red-quiet = "1m"`
 *    raises every pr-red repository's item and `pr-red-quiet = "365d"`
 *    retracts exactly those, with an `inbox/retract` line each, no new read;
 * 5. (PMON-M3, "promotion-monitor owning sessions from the live host") the
 *    monitor reads its tenant's running sessions through the `sessions.read`
 *    capability: the host writes a `sessions/query` line tagged with the
 *    tenant, which the test answers as the core would (`sessions/result`);
 *    the owning session's row links it and says it awaits input, one
 *    `awaiting-input` item is raised for it, and every stale-stabilising
 *    repository no running session owns raises its `stale-stabilising` item
 *    (all of promotion-status's stale-stabilising repositories but the owned
 *    one); a refused read keeps the rows and those items, and a later read in
 *    which the session no longer awaits input retracts its item;
 * 6. (PMON-M6, "promotion monitor live refresh on branch change") the
 *    monitor reads the Git-visible facts through `repositories.read`: the
 *    test answers its `repositories/query` and `repositories/compare` lines
 *    from the recorded `repositories.read` and its `service/invoke` lines from
 *    the recorded `core:github`; the forge is asked only for pull requests,
 *    and a `repositories/changed` notice for one repository's `agents` branch
 *    re-reads that repository alone.
 *
 * Every other test's core answers the `repositories.read` lines `unavailable`,
 * as a server that runs no repository state fetcher does, so the monitor
 * reads everything from the forge there, as before PMON-M6.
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
import { loadCapture, recordedCoreGithub } from '../src/core-services.js';
import {
  type RepositoriesRecording,
  recordedRepositories,
  referencePluginsDir,
} from './helpers.js';

// A child process with real worker threads on a loaded host.
vi.setConfig({ testTimeout: 120_000 });

const TENANT = 'tenant-live';
const PANEL = 'promotion-monitor:promotions';
const INBOX = 'promotion-monitor:promotion-needs';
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
type InboxLine =
  | { op: 'upsert'; tenant?: string; item: Record<string, unknown> }
  | { op: 'retract'; tenant?: string; itemId: string };

/** A `sessions/query` line the host wrote, as the core reads it. */
type SessionsQueryLine = { tenant?: string; scope?: string; params: Record<string, unknown> };

/**
 * How the test's core answers a `sessions/query`: the `sessions/result`
 * params' answer part (`{ sessions }` or `{ error }`).
 */
type CoreAnswer = (query: SessionsQueryLine) => Record<string, unknown>;

/** A core with no session source, as a server that keeps none answers. */
const NO_SESSION_SOURCE: CoreAnswer = () => ({
  error: { code: 'unavailable', message: 'this server has no session source for plugins' },
});

/** A `service/invoke` line the host wrote (protocol 1.6), as the core reads it. */
type ServiceInvokeLine = { tenant?: string; scope?: string; params: Record<string, unknown> };

/** A `repositories/*` line the host wrote (protocol 1.7 and 1.8), as the core reads it. */
type RepositoriesLine = {
  method: string;
  tenant?: string;
  scope?: string;
  params: Record<string, unknown>;
};

/** The answer method of each `repositories.read` request. */
const REPOSITORIES_RESULT: Record<string, string> = {
  'repositories/query': 'repositories/result',
  'repositories/compare': 'repositories/compare-result',
  'repositories/register': 'repositories/register-result',
};

/** A core with no repository state fetcher, as a server that runs none answers. */
const NO_FETCHER = async (): Promise<Record<string, unknown>> => ({
  error: { code: 'unavailable', message: 'no repository state fetcher runs on this server' },
});

/**
 * The real `serve.ts` over the reference plugins, the monitor enabled for
 * {@link TENANT}. By default the host's environment selects the recorded
 * `core:github` and the capture clock (`live/`); `core.env` replaces those
 * variables, and `core.service` answers each `service/invoke` line in the
 * core's place (its `service/result` params' answer part).
 */
function serveMonitor(
  options: Record<string, unknown>,
  core: CoreAnswer = NO_SESSION_SOURCE,
  coreServices: {
    env?: Record<string, string>;
    service?: (line: ServiceInvokeLine) => Promise<Record<string, unknown>>;
    /** Answers each `repositories.read` line (its result's answer part); default {@link NO_FETCHER}. */
    repositories?: (line: RepositoriesLine) => Promise<Record<string, unknown>>;
  } = {},
): {
  child: ChildProcessWithoutNullStreams;
  web: WebFrame[];
  tui: string[];
  inbox: InboxLine[];
  queries: SessionsQueryLine[];
  services: ServiceInvokeLine[];
  repositories: RepositoriesLine[];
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
      ...(coreServices.env ?? { AH_PLUGIN_HTTP_FIXTURES: RECORDING_DIR }),
    },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  cleanups.push(() => child.kill('SIGTERM'));
  child.stderr.on('data', (d: Buffer) => log(`stderr: ${d.toString().trimEnd()}`));
  const web: WebFrame[] = [];
  const tui: string[] = [];
  const inbox: InboxLine[] = [];
  const queries: SessionsQueryLine[] = [];
  const services: ServiceInvokeLine[] = [];
  const repositories: RepositoriesLine[] = [];
  const answerRepositories = coreServices.repositories ?? NO_FETCHER;
  const send = (msg: unknown) => {
    log(`stdin: ${JSON.stringify(msg)}`);
    child.stdin.write(`${JSON.stringify(msg)}\n`);
  };
  const ready = new Promise<void>((resolve, reject) => {
    child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line.slice(0, 400)}`);
      const msg = JSON.parse(line) as {
        method: string;
        tenant?: string;
        scope?: string;
        params: Record<string, unknown>;
      };
      if (msg.method === 'sessions/query') {
        // The core's side of `sessions.read` (protocol 1.3): one answer per
        // query, echoing its request id and plugin, tagged with its tenant.
        queries.push(msg);
        send({
          method: 'sessions/result',
          tenant: msg.tenant,
          params: {
            requestId: msg.params['requestId'],
            plugin: msg.params['plugin'],
            ...core(msg),
          },
        });
      } else if (msg.method === 'service/invoke' && coreServices.service) {
        // The core's side of a core provider call (protocol 1.6): one answer
        // per call, echoing its request id and plugin, tagged with its tenant.
        services.push(msg);
        void coreServices.service(msg).then(answer =>
          send({
            method: 'service/result',
            tenant: msg.tenant,
            params: { requestId: msg.params['requestId'], plugin: msg.params['plugin'], ...answer },
          }),
        );
      } else if (REPOSITORIES_RESULT[msg.method] !== undefined) {
        // The core's side of `repositories.read` (protocol 1.7 and 1.8): one
        // answer per request, echoing its request id and plugin, tagged with
        // its tenant.
        repositories.push(msg);
        void answerRepositories(msg).then(answer =>
          send({
            method: REPOSITORIES_RESULT[msg.method],
            tenant: msg.tenant,
            params: { requestId: msg.params['requestId'], plugin: msg.params['plugin'], ...answer },
          }),
        );
      } else if (msg.params?.['contributionId'] === PANEL && msg.method === 'panel/web/frame') {
        web.push({ html: String(msg.params['html']), span: msg.params['span'] });
      } else if (msg.params?.['contributionId'] === PANEL && msg.method === 'panel/tui/frame') {
        tui.push(String(msg.params['ansi']));
      } else if (msg.params?.['contributionId'] === INBOX && msg.method === 'inbox/upsert') {
        inbox.push({
          op: 'upsert',
          tenant: msg.tenant,
          item: msg.params['item'] as Record<string, unknown>,
        });
      } else if (msg.params?.['contributionId'] === INBOX && msg.method === 'inbox/retract') {
        inbox.push({ op: 'retract', tenant: msg.tenant, itemId: String(msg.params['itemId']) });
      } else if (msg.method === 'ready') {
        resolve();
      }
    });
  });
  return { child, web, tui, inbox, queries, services, repositories, ready, send };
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
    // The owning session is unknown (no sessions read yet): "—", never "no session".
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

describe('promotion-monitor inbox lines from the live host', () => {
  it('upserts an item per repository that needs someone and retracts it when pr-red-quiet clears it', async () => {
    const host = serveMonitor({ repos: REPOS, 'refresh-interval': '1h' });
    await host.ready;
    await until(() => host.web.some(loaded), 'the loaded web frame');

    // 4. Inbox items (PMON-M3), expected from promotion-status's phases.
    const inPhase = (...phases: string[]) =>
      REPOS.filter(r => phases.includes(INDEX.expected[r]!.phase)).map(
        r => `${INDEX.expected[r]!.phase}:${r}`,
      );
    const sessionFree = inPhase('anomaly-several-open', 'step5-owed', 'pr-closed-unmerged');
    const redIds = inPhase('pr-red');
    // Vacuity guard: the capture has items of both kinds to raise and to retract.
    expect(sessionFree.length).toBeGreaterThanOrEqual(6);
    expect(redIds.length).toBeGreaterThanOrEqual(10);
    const upserted = (lines: InboxLine[]) =>
      lines.flatMap(l => (l.op === 'upsert' ? [String(l.item['id'])] : []));
    // The read's items are sent right after its frame, in one burst; then
    // nothing more arrives (no further read at a 1 h interval).
    await until(
      () => sessionFree.every(id => upserted(host.inbox).includes(id)),
      'the session-free items',
      30_000,
    );
    await new Promise(r => setTimeout(r, 1000));
    log(`inbox lines after the first read: ${JSON.stringify(host.inbox)}`);
    const firstIds = upserted(host.inbox);
    expect(host.inbox.every(l => l.op === 'upsert' && l.tenant === TENANT)).toBe(true);
    expect(new Set(firstIds).size).toBe(firstIds.length);
    // Every session-free condition's item, and no item but those and pr-red's
    // (stale-stabilising waits for sessions to be known).
    expect(firstIds.filter(id => !id.startsWith('pr-red:')).sort()).toEqual(
      [...sessionFree].sort(),
    );
    expect(redIds).toEqual(expect.arrayContaining(firstIds.filter(id => id.startsWith('pr-red:'))));
    expect(firstIds.some(id => id.startsWith('pr-red:'))).toBe(true);
    for (const l of host.inbox) {
      const item = (l as { item: Record<string, unknown> }).item;
      const [condition, repo] = String(item['id']).split(':') as [string, string];
      expect(item, String(item['id'])).toMatchObject({
        kind: `promotion.${condition}`,
        state: 'pending',
      });
      const href = String((item['actions'] as { href: string }[])[0]!.href);
      const pr = INDEX.expected[repo]!.pr;
      expect(href, String(item['id'])).toMatch(
        pr === null
          ? new RegExp(`^https://github\\.com/metacraft-labs/${repo}/`)
          : new RegExp(`^https://github\\.com/metacraft-labs/${repo}/pull/${pr}$`),
      );
    }

    // A 1-minute quiet time raises every red pull request's item, at once.
    // The refresh interval stays 1 h so no timed read can stand in for the
    // option applying live.
    const sendQuiet = (quiet: string) =>
      host.send({
        method: 'plugin/options',
        tenant: TENANT,
        params: {
          plugin: 'promotion-monitor',
          tenant: TENANT,
          options: { repos: REPOS, 'refresh-interval': '1h', 'pr-red-quiet': quiet },
        },
      });
    const framesBeforeQuiet = host.web.length;
    const raised = host.inbox.length;
    sendQuiet('1m');
    const missingRed = redIds.filter(id => !firstIds.includes(id));
    await until(
      () => upserted(host.inbox.slice(raised)).length >= missingRed.length,
      'the pr-red items under a 1-minute quiet time',
      30_000,
    );
    if (missingRed.length > 0) {
      expect(upserted(host.inbox.slice(raised)).sort()).toEqual([...missingRed].sort());
    }
    const allIds = new Set(upserted(host.inbox));
    expect([...allIds].sort()).toEqual([...sessionFree, ...redIds].sort());

    // A one-year quiet time: every red pull request's item is retracted, the
    // session-free ones stay.
    const beforeRetract = host.inbox.length;
    sendQuiet('365d');
    await until(
      () => host.inbox.length - beforeRetract >= redIds.length,
      'the pr-red retractions under a one-year quiet time',
      30_000,
    );
    const retracts = host.inbox.slice(beforeRetract);
    log(`inbox lines after pr-red-quiet = 365d: ${JSON.stringify(retracts)}`);
    expect(retracts.every(l => l.op === 'retract' && l.tenant === TENANT)).toBe(true);
    expect(retracts.map(l => (l as { itemId: string }).itemId).sort()).toEqual([...redIds].sort());
    // Neither change read GitHub again: every frame since keeps the first read's time.
    for (const f of host.web.slice(framesBeforeQuiet)) {
      expect(refreshedAt(f.html)).toBe(new Date(CLOCK_MS).toISOString());
    }
  });
});

describe('promotion-monitor owning sessions from the live host', () => {
  it('reads the tenant sessions through sessions.read, raises the owner items and keeps them over a refused read', async () => {
    const stale = REPOS.filter(r => INDEX.expected[r]!.phase === 'stale-stabilising').sort();
    // Vacuity guard: the capture has stale branches to own and to leave unowned.
    expect(stale.length).toBeGreaterThanOrEqual(10);
    const [owned, unowned] = [stale[0]!, stale[1]!];
    const id = '25afcec4-3b1e-4d6a-9c2f-7e0d1a2b3c4d';
    const sessionAt = (awaitingInput: boolean) => ({
      id,
      description: 'promote-owned@promotions',
      status: 'running',
      awaitingInput,
      // Two hours before the capture's clock (the recording's "now").
      updatedAt: new Date(CLOCK_MS - 2 * 3_600_000).toISOString().replace(/\.\d{3}Z$/, 'Z'),
      host: 'high-mem-server',
    });
    let answer: CoreAnswer = () => ({ sessions: [sessionAt(true)] });
    const campaigns = {
      'promote-owned@promotions': [`metacraft-labs/${owned}`],
      'promote-gone@promotions': [`metacraft-labs/${unowned}`],
    };
    const host = serveMonitor({ repos: REPOS, 'refresh-interval': '1h', campaigns }, q =>
      answer(q),
    );
    await host.ready;
    await until(() => host.web.some(loaded), 'the loaded web frame');

    // The query: the shared schema's sessions/query, for the monitor and its
    // tenant, for running sessions.
    expect(host.queries).toHaveLength(1);
    expect(host.queries[0]).toMatchObject({
      scope: 'tenant',
      tenant: TENANT,
      params: { plugin: 'promotion-monitor', status: 'running' },
    });
    expect(String(host.queries[0]!.params['requestId'])).not.toBe('');

    // The rows: the owned repository names its session (full id) awaiting
    // input; the unowned one names its campaign window, not on the hub; no
    // row shows owners as unknown.
    const frame = host.web.filter(loaded).at(-1)!.html;
    log(`loaded frame with sessions:\n${frame}`);
    const rows = rowsOf(frame);
    expect(rows).toHaveLength(99);
    const markup = (repo: string) => rows.find(r => r.repo === repo)!.markup;
    expect(markup(owned)).toContain(`href="/tasks/${id}"`);
    expect(markup(owned)).toContain('awaiting input');
    expect(markup(unowned)).toContain('(not on hub)');
    expect(frame).not.toContain('Owning sessions are not read yet');

    // The items: one awaiting-input item, opening the session, and a
    // stale-stabilising item for every stale repository but the owned one.
    const ownerItems = () =>
      host.inbox.flatMap(l => {
        const itemId = l.op === 'upsert' ? String(l.item['id']) : l.itemId;
        return itemId.startsWith('awaiting-input:') || itemId.startsWith('stale-stabilising:')
          ? [{ op: l.op, id: itemId, item: l.op === 'upsert' ? l.item : undefined }]
          : [];
      });
    const staleIds = stale.filter(r => r !== owned).map(r => `stale-stabilising:${r}`);
    await until(
      () => ownerItems().length >= staleIds.length + 1,
      'the owner-dependent items',
      30_000,
    );
    await new Promise(r => setTimeout(r, 500));
    const first = ownerItems();
    log(`owner items after the first read: ${JSON.stringify(first)}`);
    expect(first.every(i => i.op === 'upsert')).toBe(true);
    expect(first.map(i => i.id).sort()).toEqual([`awaiting-input:${id}`, ...staleIds].sort());
    const awaiting = first.find(i => i.id === `awaiting-input:${id}`)!.item!;
    expect(awaiting).toMatchObject({
      kind: 'promotion.awaiting-input',
      urgency: 'critical',
      actions: [{ kind: 'open', href: `/tasks/${id}` }],
    });
    expect(String(awaiting['title'])).toContain(
      'promote-owned@promotions on high-mem-server awaits input',
    );

    // A refused read (a campaign change reads at once): the rows stay, owners
    // show as unknown, and no owner item is retracted or re-sent.
    answer = () => ({ error: { code: 'failed', message: 'reading the sessions failed' } });
    const linesBefore = host.inbox.length;
    const framesBefore = host.web.length;
    const withExtra = { ...campaigns, 'promote-extra@promotions': [`metacraft-labs/${stale[2]!}`] };
    host.send({
      method: 'plugin/options',
      tenant: TENANT,
      params: {
        plugin: 'promotion-monitor',
        tenant: TENANT,
        options: { repos: REPOS, 'refresh-interval': '1h', campaigns: withExtra },
      },
    });
    await until(
      () => host.web.slice(framesBefore).some(f => f.html.includes('Reading sessions failed')),
      'the frame of the refused sessions read',
    );
    expect(host.queries).toHaveLength(2);
    const refusedFrame = host.web
      .slice(framesBefore)
      .find(f => f.html.includes('Reading sessions failed'))!;
    expect(rowsOf(refusedFrame.html)).toHaveLength(99);
    expect(
      rowsOf(refusedFrame.html).every(r => r.markup.includes('Owning sessions are not read yet')),
    ).toBe(true);
    await new Promise(r => setTimeout(r, 500));
    expect(
      host.inbox
        .slice(linesBefore)
        .filter(l =>
          (l.op === 'upsert' ? String(l.item['id']) : l.itemId).match(
            /^(awaiting-input|stale-stabilising):/,
          ),
        ),
    ).toEqual([]);

    // Read again, the session no longer awaiting input: its item is retracted
    // (the stale items stay: still unowned).
    answer = () => ({ sessions: [sessionAt(false)] });
    host.send({
      method: 'plugin/options',
      tenant: TENANT,
      params: {
        plugin: 'promotion-monitor',
        tenant: TENANT,
        options: { repos: REPOS, 'refresh-interval': '1h', campaigns },
      },
    });
    await until(
      () =>
        host.inbox
          .slice(linesBefore)
          .some(l => l.op === 'retract' && l.itemId === `awaiting-input:${id}`),
      'the awaiting-input retraction',
    );
    await new Promise(r => setTimeout(r, 500));
    const after = host.inbox.slice(linesBefore);
    log(`inbox lines after the sessions came back: ${JSON.stringify(after)}`);
    expect(
      after.filter(l => l.op === 'retract').map(l => (l as { itemId: string }).itemId),
    ).toEqual([`awaiting-input:${id}`]);
    expect(host.queries).toHaveLength(3);
  });
});

describe('promotion-monitor reads GitHub through the core provider (protocol 1.6)', () => {
  it('asks the core for every forge call, tagged with its tenant, and shows promotion-status phases', async () => {
    // The core's side: the server's `core:github` stands here as the recorded
    // provider over the capture (the server's own is held to the same golden,
    // crates/ah-rest-server/tests/plugin_core_forge.rs). The host selects no
    // recorded provider: only the capture clock is in its recordings directory.
    const clockDir = mkdtempSync(join(tmpdir(), 'ah-pmon-clock-'));
    cleanups.push(() => rmSync(clockDir, { recursive: true, force: true }));
    writeFileSync(
      join(clockDir, 'promotion-monitor.json'),
      readFileSync(join(RECORDING_DIR, 'promotion-monitor.json')),
    );
    const provider = recordedCoreGithub(
      loadCapture(join(FIXTURES, 'captured-2026-11-04/index.json')),
    );
    const repos = REPOS.slice(0, 16);
    const host = serveMonitor({ repos, 'refresh-interval': '1h' }, NO_SESSION_SOURCE, {
      env: {
        AH_PLUGIN_HTTP_FIXTURES: clockDir,
        AH_PLUGIN_HOST_CORE_PROVIDERS: JSON.stringify([
          { id: 'core:github', interface: 'forge.provider@1.1', forge: 'github' },
        ]),
      },
      service: async line => {
        const p = line.params;
        const answer = await provider({
          pluginId: String(p['plugin']),
          tenant: String(line.tenant),
          provider: String(p['provider']),
          interface: String(p['interface']),
          method: String(p['method']),
          args: p['args'],
        });
        return answer.ok ? { value: answer.value } : { error: answer.error, code: answer.code };
      },
    });
    await host.ready;
    await until(() => host.web.some(loaded), 'the loaded web frame');
    const rows = rowsOf(host.web.find(loaded)!.html);
    log(`rows: ${JSON.stringify(rows.map(r => [r.repo, r.phase]))}`);
    expect(rows.map(r => r.repo).sort()).toEqual([...repos].sort());
    for (const r of rows) expect(r.phase, r.repo).toBe(INDEX.expected[r.repo]!.phase);
    // Vacuity guard: the slice holds an unknown repository and several phases.
    expect(rows.map(r => r.phase)).toContain('unknown');
    expect(new Set(rows.map(r => r.phase)).size).toBeGreaterThanOrEqual(4);

    // Every forge call went to the core: the capabilities, then four per
    // repository, each tagged with the tenant and naming plugin and provider.
    expect(host.services).toHaveLength(1 + repos.length * 4);
    expect(host.services[0]!.params['method']).toBe('capabilities');
    for (const line of host.services) {
      expect(line).toMatchObject({ scope: 'tenant', tenant: TENANT });
      expect(line.params).toMatchObject({
        interface: 'forge.provider@1.1',
        plugin: 'promotion-monitor',
        provider: 'core:github',
      });
      expect(String(line.params['requestId'])).toMatch(/^promotion-monitor:tenant-live:\d+$/);
    }
  });

  it('a core that does not answer (one of protocol 1.5 or older) leaves the panel saying why', async () => {
    const clockDir = mkdtempSync(join(tmpdir(), 'ah-pmon-clock-'));
    cleanups.push(() => rmSync(clockDir, { recursive: true, force: true }));
    const host = serveMonitor(
      { repos: REPOS.slice(0, 2), 'refresh-interval': '1h' },
      NO_SESSION_SOURCE,
      {
        env: {
          AH_PLUGIN_HTTP_FIXTURES: clockDir,
          AH_PLUGIN_HOST_CORE_PROVIDERS: JSON.stringify([
            { id: 'core:github', interface: 'forge.provider@1.1', forge: 'github' },
          ]),
          AH_PLUGIN_HOST_SERVICE_TIMEOUT_MS: '300',
        },
        // A core of protocol 1.5 or older drops the method: no answer at all.
      },
    );
    await host.ready;
    await until(() => host.web.some(f => f.html.includes('data-ah-status')), 'a frame');
    await until(
      () => host.web.some(f => /Reading GitHub failed|data-ah-status="ready"/.test(f.html)),
      'the read outcome',
    );
    const last = host.web.at(-1)!.html;
    log(last);
    // The capabilities call timed out: no provider with the 1.1 reads.
    expect(last).toContain('Reading GitHub failed');
    expect(last).toContain('forge.provider@1.1');
  });

  it('drops a service/result tagged with another tenant or plugin, so no answer crosses consumers', async () => {
    // Before each true answer the core side sends two forged ones for the same
    // request id: one tagged with another tenant, one naming another plugin,
    // both refusing the call `unauthorized`. The host must apply neither: the
    // panel reads every repository as the capture has it.
    const clockDir = mkdtempSync(join(tmpdir(), 'ah-pmon-clock-'));
    cleanups.push(() => rmSync(clockDir, { recursive: true, force: true }));
    writeFileSync(
      join(clockDir, 'promotion-monitor.json'),
      readFileSync(join(RECORDING_DIR, 'promotion-monitor.json')),
    );
    const provider = recordedCoreGithub(
      loadCapture(join(FIXTURES, 'captured-2026-11-04/index.json')),
    );
    const repos = REPOS.slice(0, 4);
    let forged = 0;
    const host = serveMonitor({ repos, 'refresh-interval': '1h' }, NO_SESSION_SOURCE, {
      env: {
        AH_PLUGIN_HTTP_FIXTURES: clockDir,
        AH_PLUGIN_HOST_CORE_PROVIDERS: JSON.stringify([
          { id: 'core:github', interface: 'forge.provider@1.1', forge: 'github' },
        ]),
      },
      service: async line => {
        const p = line.params;
        const refusal = { error: 'GitHub refused the server token', code: 'unauthorized' };
        host.send({
          method: 'service/result',
          tenant: 'another-tenant',
          params: { requestId: p['requestId'], plugin: p['plugin'], ...refusal },
        });
        host.send({
          method: 'service/result',
          tenant: line.tenant,
          params: { requestId: p['requestId'], plugin: 'another-plugin', ...refusal },
        });
        forged += 2;
        const answer = await provider({
          pluginId: String(p['plugin']),
          tenant: String(line.tenant),
          provider: String(p['provider']),
          interface: String(p['interface']),
          method: String(p['method']),
          args: p['args'],
        });
        return answer.ok ? { value: answer.value } : { error: answer.error, code: answer.code };
      },
    });
    await host.ready;
    await until(
      () => host.web.some(f => loaded(f) || f.html.includes('Reading GitHub failed')),
      'the read outcome',
    );
    const frame = host.web.find(f => loaded(f) || f.html.includes('Reading GitHub failed'))!;
    log(frame.html);
    expect(frame.html).not.toContain('Reading GitHub failed');
    const rows = rowsOf(frame.html);
    expect(rows.map(r => r.repo).sort()).toEqual([...repos].sort());
    for (const r of rows) expect(r.phase, r.repo).toBe(INDEX.expected[r.repo]!.phase);
    // Not vacuous: every call was preceded by the two forged answers.
    expect(forged).toBe(2 * (1 + repos.length * 4));
  });
});

describe('promotion monitor live refresh on branch change', () => {
  it('reads Git facts through repositories.read, the forge only for pull requests, and re-reads only the repository a notice names', async () => {
    const clockDir = mkdtempSync(join(tmpdir(), 'ah-pmon-clock-'));
    cleanups.push(() => rmSync(clockDir, { recursive: true, force: true }));
    writeFileSync(
      join(clockDir, 'promotion-monitor.json'),
      readFileSync(join(RECORDING_DIR, 'promotion-monitor.json')),
    );
    const provider = recordedCoreGithub(
      loadCapture(join(FIXTURES, 'captured-2026-11-04/index.json')),
    );
    const recording = JSON.parse(
      readFileSync(join(FIXTURES, 'repositories-read-2026-11-04.json'), 'utf8'),
    ) as RepositoriesRecording;
    // The core's repository state fetcher stands here as the recording; the
    // test edits one repository's model to make a change visible.
    const model = structuredClone(recording.repos);
    const fetcher = recordedRepositories(model);
    // Every repository the fetcher has fetched (agent-harbor, not in
    // metacraft-labs, is not in the model), named by URL so the monitor
    // registers the fetcher's interest in each.
    const names = REPOS.slice(0, 16).filter(r => r !== 'agent-harbor');
    const urls = names.map(r => `https://github.com/metacraft-labs/${r}`);
    const rowName = (r: string) => `metacraft-labs/${r}`;
    const host = serveMonitor({ repos: urls, 'refresh-interval': '1h' }, NO_SESSION_SOURCE, {
      env: {
        AH_PLUGIN_HTTP_FIXTURES: clockDir,
        AH_PLUGIN_HOST_CORE_PROVIDERS: JSON.stringify([
          { id: 'core:github', interface: 'forge.provider@1.1', forge: 'github' },
        ]),
      },
      service: async line => {
        const p = line.params;
        const answer = await provider({
          pluginId: String(p['plugin']),
          tenant: String(line.tenant),
          provider: String(p['provider']),
          interface: String(p['interface']),
          method: String(p['method']),
          args: p['args'],
        });
        return answer.ok ? { value: answer.value } : { error: answer.error, code: answer.code };
      },
      repositories: async line => {
        const p = line.params;
        try {
          if (line.method === 'repositories/register') {
            return await fetcher.registerInterest(String(p['url']));
          }
          if (line.method === 'repositories/query') {
            return {
              ...(await fetcher.query(String(p['url']), {
                branchPrefix: p['branchPrefix'] as string,
              })),
            };
          }
          return {
            ...(await fetcher.compare(String(p['url']), String(p['base']), {
              branchPrefix: p['branchPrefix'] as string,
            })),
          };
        } catch (err) {
          return {
            error: { code: (err as { code?: string }).code ?? 'failed', message: String(err) },
          };
        }
      },
    });
    await host.ready;
    await until(() => host.web.some(loaded), 'the loaded web frame');
    const first = host.web.find(loaded)!;
    const rows = rowsOf(first.html);
    log(`rows: ${JSON.stringify(rows.map(r => [r.repo, r.phase]))}`);
    expect(rows.map(r => r.repo).sort()).toEqual(names.map(rowName).sort());
    for (const r of rows) {
      expect(r.phase, r.repo).toBe(INDEX.expected[r.repo.replace('metacraft-labs/', '')]!.phase);
    }
    // Vacuity guard: several phases, pull request ones among them.
    expect(new Set(rows.map(r => r.phase)).size).toBeGreaterThanOrEqual(4);
    expect(rows.some(r => r.phase.startsWith('pr-'))).toBe(true);

    // Each repository's Git facts came from the fetcher (a query and a
    // comparison per repository, tagged with the tenant), interest was
    // registered for each URL, and the forge was asked only for pull requests.
    const lines = (method: string, from = 0) =>
      host.repositories.slice(from).filter(l => l.method === method);
    await until(() => lines('repositories/register').length === urls.length, 'the registrations');
    expect(
      lines('repositories/register')
        .map(l => l.params['url'])
        .sort(),
    ).toEqual([...urls].sort());
    expect(
      lines('repositories/query')
        .map(l => l.params['url'])
        .sort(),
    ).toEqual([...urls].sort());
    expect(
      lines('repositories/compare')
        .map(l => l.params['url'])
        .sort(),
    ).toEqual([...urls].sort());
    for (const l of host.repositories) {
      expect(l).toMatchObject({ scope: 'tenant', tenant: TENANT });
      expect(l.params['plugin']).toBe('promotion-monitor');
    }
    expect(lines('repositories/compare')[0]!.params).toMatchObject({
      base: 'dev',
      branchPrefix: 'agents',
    });
    const forgeMethods = (from = 0) =>
      host.services.slice(from).map(l => String(l.params['method']));
    expect(new Set(forgeMethods())).toEqual(new Set(['capabilities', 'listPullRequestHeads']));
    expect(forgeMethods().filter(m => m === 'listPullRequestHeads')).toHaveLength(names.length);

    // The change: one to-promote repository's agents branch moves, and dev
    // now has it all (as after a promotion landed and Step 5 merged back).
    const target = names.find(r => INDEX.expected[r]!.phase === 'to-promote')!;
    expect(target, 'a to-promote repository in the slice').toBeDefined();
    const canonical = `github.com/metacraft-labs/${target}`.toLowerCase();
    const agents = model[canonical]!.compare.remotes[0]!.heads.find(h => h.head === 'agents')!;
    expect(agents.ahead).toBeGreaterThan(0);
    agents.ahead = 0;
    agents.behind = 0;

    // A notice of another branch, and one of a repository not watched, read
    // nothing.
    const [linesBefore, servicesBefore, framesBefore] = [
      host.repositories.length,
      host.services.length,
      host.web.length,
    ];
    const other = names.find(r => r !== target)!;
    host.send({
      method: 'repositories/changed',
      tenant: TENANT,
      params: {
        plugin: 'promotion-monitor',
        canonical: `github.com/metacraft-labs/${other}`.toLowerCase(),
        generation: 7,
        branches: [{ name: 'feature/unrelated', old: 'a'.repeat(40), new: 'b'.repeat(40) }],
      },
    });
    host.send({
      method: 'repositories/changed',
      tenant: TENANT,
      params: {
        plugin: 'promotion-monitor',
        canonical: 'github.com/metacraft-labs/not-watched',
        generation: 1,
        branches: [{ name: 'agents', old: 'a'.repeat(40), new: 'b'.repeat(40) }],
      },
    });
    await new Promise(r => setTimeout(r, 1000));
    expect(host.repositories.length).toBe(linesBefore);
    expect(host.services.length).toBe(servicesBefore);
    expect(host.web.length).toBe(framesBefore);

    // The notice for the target's agents branch re-reads that repository only.
    host.send({
      method: 'repositories/changed',
      tenant: TENANT,
      params: {
        plugin: 'promotion-monitor',
        canonical,
        generation: 8,
        branches: [{ name: 'agents', old: 'a'.repeat(40), new: 'c'.repeat(40) }],
      },
    });
    const reread = (f: WebFrame) =>
      rowsOf(f.html).find(r => r.repo === rowName(target))?.phase === 'in-sync';
    await until(() => host.web.slice(framesBefore).some(reread), 'the re-read frame');
    await new Promise(r => setTimeout(r, 1000));
    const targetUrl = `https://github.com/metacraft-labs/${target}`;
    log(`after the notice: ${JSON.stringify(host.repositories.slice(linesBefore))}`);
    expect(lines('repositories/query', linesBefore).map(l => l.params['url'])).toEqual([targetUrl]);
    expect(lines('repositories/compare', linesBefore).map(l => l.params['url'])).toEqual([
      targetUrl,
    ]);
    expect(host.repositories.length - linesBefore).toBe(2);
    // The forge: that repository's pull requests only (after the provider's
    // capabilities), no branch read.
    const after = host.services.slice(servicesBefore);
    expect(forgeMethods(servicesBefore).sort()).toEqual(['capabilities', 'listPullRequestHeads']);
    expect(
      (after.find(l => l.params['method'] === 'listPullRequestHeads')!.params['args'] as any).repo,
    ).toMatchObject({ owner: 'metacraft-labs', name: target });
    // Every other row is as it was, and the refresh time is the full read's.
    const last = host.web.at(-1)!.html;
    for (const r of rowsOf(last)) {
      if (r.repo === rowName(target)) continue;
      expect(r.phase, r.repo).toBe(INDEX.expected[r.repo.replace('metacraft-labs/', '')]!.phase);
    }
    expect(rowsOf(last)).toHaveLength(names.length);
    expect(refreshedAt(last)).toBe(refreshedAt(first.html));
  });
});
