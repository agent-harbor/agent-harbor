// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M3 "cloud-fit monitor in the live host"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Workspace-Cloud-Fit-Monitor.md § Data flow, CFM-AREQ1 to CFM-AREQ3).
 *
 * The real cloud-fit monitor in the real live plugin host (`src/serve.ts`, the
 * process `ah-rest-server` supervises, its worker threads, its NDJSON wire),
 * with a temporary state root (`AH_PLUGIN_HOST_STATE_DIR`), so the plugin's
 * storage directory and its series are real files. The test plays the core:
 * it answers the plugin's `repositories/*` lines as the repository state
 * fetcher would, and sends `contribution/event` and `plugin/options` lines.
 * The refresh interval is 1 h, so every refresh observed here comes from the
 * spool watch, an option change or an activation, never from the poll.
 *
 * Checked:
 * 1. a spool file written as the CLI writes it (`writeSpoolFile`) appears in
 *    the next web frame (which carries `span: "row"`) and TUI frame, and the
 *    file moves to `processed/`; a rejected line lands in `rejected/` with its
 *    reason and adds no row;
 * 2. the measured commit 60 commits behind `main` turns the row stale and
 *    raises the `needs-measurement` item; a listed repository with no
 *    measurement shows as `unmeasured`;
 * 3. an interaction (sort) is answered with a new frame from the worker;
 * 4. an options update naming a target tier raises an `over-target` item
 *    without a restart;
 * 5. after the host is restarted over the same state root, the rows come back
 *    from the series with nothing left in the spool.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import {
  appendFileSync,
  existsSync,
  mkdtempSync,
  readdirSync,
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
import { GIB } from '../plugins/cloud-fit-monitor/fit.mjs';
import { RECORD_SCHEMA } from '../plugins/cloud-fit-monitor/records.mjs';
import { CLOSURES_SCHEMA } from '../plugins/cloud-fit-monitor/overlap.mjs';
import { spoolDirFor, writeSpoolFile } from '../plugins/cloud-fit-monitor/spool.mjs';
import { referencePluginsDir } from './helpers.js';

vi.setConfig({ testTimeout: 120_000 });

const TENANT = 'tenant-cfm';
const PLUGIN = 'cloud-fit-monitor';
const PANEL = `${PLUGIN}:cloud-fit`;
const INBOX = `${PLUGIN}:cloud-fit-needs`;
const OLD = 'e'.repeat(40);
const NEW = 'f'.repeat(40);
const URL_DELTA = 'https://github.com/example/delta-docs';
const URL_OMEGA = 'https://github.com/example/omega-new';

let logPath = '';
let failed = false;
const cleanups: (() => void)[] = [];

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-cloud-fit-live-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  for (const c of cleanups.splice(0).reverse()) c();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

type Line = { method: string; tenant?: string; params: Record<string, unknown> };

/** How far behind `main` each commit is, as the fetcher answers. */
const BEHIND: Record<string, number> = { [OLD]: 60, [NEW]: 1 };

/** The real serve.ts with the monitor enabled for {@link TENANT} over `stateRoot`. */
function serveMonitor(stateRoot: string, options: Record<string, unknown>) {
  const repo = fileURLToPath(new URL('../../../', import.meta.url));
  const tsx = join(repo, 'node_modules/.bin/tsx');
  expect(existsSync(tsx), `the repository's tsx (${tsx}); run yarn install`).toBe(true);
  const dir = mkdtempSync(join(tmpdir(), 'ah-cfm-live-'));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  const enablement = join(dir, 'enablement.json');
  writeFileSync(
    enablement,
    JSON.stringify({
      tenants: { [TENANT]: [PLUGIN] },
      options: { [TENANT]: { [PLUGIN]: options } },
    }),
  );
  const child: ChildProcessWithoutNullStreams = spawn(
    tsx,
    [fileURLToPath(new URL('../src/serve.ts', import.meta.url))],
    {
      env: {
        ...process.env,
        AH_PLUGIN_HOST_PLUGINS_DIR: referencePluginsDir(),
        AH_PLUGIN_HOST_ENABLEMENT_FILE: enablement,
        AH_PLUGIN_HOST_STATE_DIR: stateRoot,
      },
      stdio: ['pipe', 'pipe', 'pipe'],
    },
  );
  let exited = false;
  child.on('exit', () => (exited = true));
  const stop = () => {
    if (!exited) child.kill('SIGTERM');
  };
  cleanups.push(stop);
  child.stderr.on('data', (d: Buffer) => log(`stderr: ${d.toString().trimEnd()}`));
  const web: { html: string; span?: unknown }[] = [];
  const tui: string[] = [];
  const inbox: { op: string; id: string; item?: Record<string, unknown> }[] = [];
  const repositories: Line[] = [];
  const send = (msg: unknown) => {
    log(`stdin: ${JSON.stringify(msg)}`);
    child.stdin.write(`${JSON.stringify(msg)}\n`);
  };
  const ready = new Promise<void>((resolve, reject) => {
    child.on('exit', code => reject(new Error(`serve.ts exited with ${code} before ready`)));
    createInterface({ input: child.stdout }).on('line', line => {
      log(`stdout: ${line.slice(0, 300)}`);
      const msg = JSON.parse(line) as Line;
      const p = msg.params ?? {};
      if (msg.method.startsWith('repositories/')) {
        // The fetcher's side of `repositories.read`.
        repositories.push(msg);
        const answer =
          msg.method === 'repositories/query'
            ? {
                canonical: String(p['url']),
                fetched: true,
                remotes: [
                  {
                    state: 'ok',
                    defaultBranch: 'main',
                    defaultTip: 'a'.repeat(40),
                    branches: { main: 'a'.repeat(40) },
                  },
                ],
              }
            : msg.method === 'repositories/compare'
              ? {
                  canonical: String(p['url']),
                  fetched: true,
                  remotes: [
                    {
                      baseTip: 'a'.repeat(40),
                      heads: ((p['heads'] as string[]) ?? []).map(h => ({
                        head: h,
                        known: h in BEHIND,
                        ...(h in BEHIND ? { ahead: 0, behind: BEHIND[h] } : {}),
                      })),
                    },
                  ],
                }
              : { canonical: String(p['url']) };
        const result = {
          'repositories/query': 'repositories/result',
          'repositories/compare': 'repositories/compare-result',
          'repositories/register': 'repositories/register-result',
        }[msg.method];
        send({
          method: result,
          tenant: msg.tenant,
          params: { requestId: p['requestId'], plugin: p['plugin'], ...answer },
        });
      } else if (p['contributionId'] === PANEL && msg.method === 'panel/web/frame') {
        web.push({ html: String(p['html']), span: p['span'] });
      } else if (p['contributionId'] === PANEL && msg.method === 'panel/tui/frame') {
        tui.push(String(p['ansi']));
      } else if (p['contributionId'] === INBOX && msg.method === 'inbox/upsert') {
        const item = p['item'] as Record<string, unknown>;
        inbox.push({ op: 'upsert', id: String(item['id']), item });
      } else if (p['contributionId'] === INBOX && msg.method === 'inbox/retract') {
        inbox.push({ op: 'retract', id: String(p['itemId']) });
      } else if (msg.method === 'ready') {
        resolve();
      }
    });
  });
  return { child, web, tui, inbox, repositories, ready, send, stop };
}

async function until(pred: () => boolean, what: string, ms = 60_000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!pred()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}; log: ${logPath}`);
    await new Promise(r => setTimeout(r, 25));
  }
}

const rowsOf = (html: string) =>
  [...html.matchAll(/<tr data-repo="([^"]*)" data-verdict="([^"]*)" data-fresh="([^"]*)">/g)].map(
    m => ({
      repo: m[1]!,
      verdict: m[2]!,
      fresh: m[3]!,
    }),
  );

const record = (
  commit: string,
  measuredAt: string,
  figures: Record<string, Record<string, number>>,
  extra = {},
) =>
  JSON.stringify({
    schema: RECORD_SCHEMA,
    repo: 'delta-docs',
    url: URL_DELTA,
    branch: 'main',
    commit,
    measuredAt,
    provenance: 'manual',
    figures,
    ...extra,
  });

describe('cloud-fit monitor in the live host', () => {
  it('ingests the spool into its series, judges freshness, answers events and options, and survives a restart', async () => {
    const root = mkdtempSync(join(tmpdir(), 'ah-cfm-root-'));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const options = { repos: [URL_DELTA, URL_OMEGA], 'refresh-interval': '1h' };
    const host = serveMonitor(root, options);
    await host.ready;
    // Activation read an empty spool: only the listed, unmeasured repositories.
    await until(() => host.web.some(f => rowsOf(f.html).length === 2), 'the first frame');
    expect(rowsOf(host.web.at(-1)!.html).map(r => [r.repo, r.fresh])).toEqual([
      ['delta-docs', 'unmeasured'],
      ['omega-new', 'unmeasured'],
    ]);
    expect(host.web.at(-1)!.span).toBe('row');
    // The TUI reports the band's box (PF-AREQ3); the next TUI frame fills it.
    const tuiBefore = host.tui.length;
    host.send({
      method: 'contribution/resize',
      tenant: TENANT,
      params: { contributionId: PANEL, surface: 'tui', box: { w: 118, h: 6 } },
    });
    await until(() => host.tui.length > tuiBefore, 'the TUI frame for the reported box');

    // 1. The CLI's writer drops a manual measurement and a passive update at a
    // later commit, plus a line that is rejected.
    const spool = spoolDirFor(root, TENANT);
    const text = [
      record(OLD, '2026-12-14T09:00:00Z', {
        bundle: { nixUnpacked: 2 * GIB, sourcesUnpacked: 50 * 2 ** 20 },
        disk: { clean: 300 * 2 ** 20, incremental: 256 * 2 ** 20 },
        memory: { buildPeak: 600 * 2 ** 20, testPeak: 900 * 2 ** 20 },
      }),
      record(
        NEW,
        '2026-12-15T09:00:00Z',
        { memory: { testPeak: 1100 * 2 ** 20 } },
        { provenance: 'passive-runquota' },
      ),
      JSON.stringify({
        schema: RECORD_SCHEMA,
        repo: 'bad repo name',
        commit: OLD,
        measuredAt: '2026-12-15T09:00:00Z',
        figures: { disk: { clean: 1 } },
      }),
    ].join('\n');
    const before = host.web.length;
    await writeSpoolFile(spool, `${text}\n`, 'test');
    await until(
      () =>
        host.web
          .slice(before)
          .some(f => rowsOf(f.html).some(r => r.repo === 'delta-docs' && r.fresh !== 'unmeasured')),
      'the frame with the spooled measurement (the watch, not the 1 h poll)',
    );
    const frame = host.web.at(-1)!.html;
    // 2. 60 commits behind main: stale. omega-new: still unmeasured.
    expect(rowsOf(frame)).toEqual([
      { repo: 'delta-docs', verdict: 'fits', fresh: 'stale' },
      { repo: 'omega-new', verdict: 'unmeasured', fresh: 'unmeasured' },
    ]);
    expect(frame).toContain('60 behind');
    expect(frame).toContain('ingested 2 records from 1 files, 1 rejected');
    // The file moved: one in rejected/ (it had a rejected line) with its reasons.
    const storage = join(spool, '..');
    expect(readdirSync(spool).filter(n => !n.startsWith('.'))).toEqual([]);
    const rejected = readdirSync(join(storage, 'rejected'));
    expect(rejected).toHaveLength(2);
    const reasons = JSON.parse(
      readFileSync(
        join(storage, 'rejected', rejected.find(n => n.endsWith('.reasons.json'))!),
        'utf8',
      ),
    );
    expect(reasons).toMatchObject({
      accepted: 2,
      rejected: [{ line: 3, reason: 'repo is missing or not allowed' }],
    });
    // The tip was read through repositories.read: the default branch's compare with both commits.
    const compare = host.repositories.find(
      l => l.method === 'repositories/compare' && l.params['url'] === URL_DELTA,
    );
    expect(compare?.params).toMatchObject({ base: 'main' });
    expect((compare?.params['heads'] as string[]).sort()).toEqual([OLD, NEW]);
    // The TUI frame, laid out for 118 x 6, names it too.
    const tuiFrame = host.tui.at(-1)!;
    expect(tuiFrame).toContain('delta-docs');
    // Title, counts, the selected tier's hardware, and the two repositories.
    expect(tuiFrame.split('\r\n')).toHaveLength(5);
    expect(tuiFrame.split('\r\n')[2]).toContain(' vCPU · ');
    // The inbox: a needs-measurement summary and the regression (900 -> 1100 MiB).
    // The newest upsert of an id is what the inbox holds (activation raised it
    // first with both repositories unmeasured).
    const latest = (id: string) => [...host.inbox].reverse().find(i => i.id === id);
    await until(
      () => String(latest('needs-measurement')?.item?.['title']).includes('1 stale'),
      'the needs-measurement item',
    );
    expect(latest('needs-measurement')!.item!['title']).toBe(
      '2 repositories need a cloud-fit measurement (1 stale, 1 unmeasured)',
    );
    expect(host.inbox.some(i => i.id === 'regressed:delta-docs')).toBe(true);

    // 3. A sort click from the browser is answered by the worker.
    const beforeSort = host.web.length;
    host.send({
      method: 'contribution/event',
      tenant: TENANT,
      params: {
        contributionId: PANEL,
        surface: 'web',
        event: { type: 'action', name: 'sort:repo' },
      },
    });
    await until(
      () =>
        host.web
          .slice(beforeSort)
          .some(f =>
            f.html.includes(
              'aria-sort="ascending"><button type="button" data-ah-action="sort:repo"',
            ),
          ),
      'the sorted frame',
    );

    // 3b. A develop-set closures document reaches the expanded row, and a
    // checkbox click is answered with the overlap (CFM-M8).
    const H = (c: string) => c.repeat(32);
    await writeSpoolFile(
      spool,
      `${JSON.stringify({
        schema: CLOSURES_SCHEMA,
        measuredAt: '2026-12-15T09:00:00Z',
        storePaths: [
          { path: `/nix/store/${H('6')}-glibc-2.40`, bytes: 100 * 2 ** 20 },
          { path: `/nix/store/${H('7')}-pandoc-3.1.0`, bytes: 300 * 2 ** 20 },
        ],
        repos: [
          { repo: 'delta-docs', sourceBytes: 2 ** 20, directDeps: ['omega-new'], pathIds: [0] },
          { repo: 'omega-new', sourceBytes: 2 ** 20, pathIds: [0, 1] },
        ],
      })}\n`,
      'closure',
    );
    const event = (name: string) =>
      host.send({
        method: 'contribution/event',
        tenant: TENANT,
        params: { contributionId: PANEL, surface: 'web', event: { type: 'action', name } },
      });
    const beforeExpand = host.web.length;
    event('expand:delta-docs');
    await until(
      () =>
        host.web
          .slice(beforeExpand)
          .some(f => f.html.includes('data-sibling="omega-new" data-checked="false"')),
      'the expanded row with its develop set',
    );
    const beforeCheck = host.web.length;
    event('devset:delta-docs|omega-new');
    await until(
      () =>
        host.web
          .slice(beforeCheck)
          .some(f => f.html.includes('data-sibling="omega-new" data-checked="true"')),
      'the develop set with omega-new checked',
    );
    // 100 MiB glibc shared; 300 MiB pandoc and 1 MiB sources added.
    expect(host.web.at(-1)!.html).toContain(`data-devset-total="${(100 + 1 + 300 + 1) * 2 ** 20}"`);

    // 4. A target tier the repository does not fit raises over-target, with no restart.
    const pidBefore = host.child.pid;
    host.send({
      method: 'plugin/options',
      tenant: TENANT,
      params: {
        plugin: PLUGIN,
        tenant: TENANT,
        options: {
          ...options,
          tiers: [{ id: 'tiny', name: 'Tiny VM', vcpu: 1, ramGiB: 1, diskGiB: 2 }],
          'target-tiers': ['tiny'],
        },
      },
    });
    await until(
      () => host.inbox.some(i => i.id === 'over-target:delta-docs'),
      'the over-target item',
    );
    expect(latest('over-target:delta-docs')!.item!['title']).toBe(
      // Steady need: 2 GiB nix + 50 MiB sources + 300 MiB clean + 256 MiB headroom.
      'delta-docs does not fit Tiny VM: disk 2.59 GiB of 2.00 GiB',
    );
    expect(host.child.pid).toBe(pidBefore);
    host.stop();
    await new Promise(r => host.child.once('exit', r));

    // 5. A new host over the same root: the rows come back from the series.
    const again = serveMonitor(root, options);
    await again.ready;
    await until(
      () =>
        again.web.some(f =>
          rowsOf(f.html).some(r => r.repo === 'delta-docs' && r.fresh === 'stale'),
        ),
      'the rows after a restart',
    );
    // The closures came back from the plugin's storage directory.
    again.send({
      method: 'contribution/event',
      tenant: TENANT,
      params: {
        contributionId: PANEL,
        surface: 'web',
        event: { type: 'action', name: 'expand:delta-docs' },
      },
    });
    await until(
      () => again.web.some(f => f.html.includes('data-sibling="omega-new" data-checked="false"')),
      'the develop set after a restart',
    );
    expect(readdirSync(spool).filter(n => !n.startsWith('.'))).toEqual([]);
  });

  it('a host without a usable state root shows why instead of failing', async () => {
    const root = mkdtempSync(join(tmpdir(), 'ah-cfm-root-'));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    // A relative state root is refused by the host: both capabilities are unavailable.
    const host = serveMonitor('relative/root', { 'refresh-interval': '1h' });
    await host.ready;
    await until(
      () => host.web.some(f => f.html.includes('data-ah-status="error"')),
      'the error frame',
    );
    expect(host.web.at(-1)!.html).toContain('Reading the measurements failed');
    expect(host.web.at(-1)!.html).toContain('no state directory');
  });
});
