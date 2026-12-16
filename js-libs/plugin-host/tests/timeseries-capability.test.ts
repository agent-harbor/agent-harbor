// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M1 "timeseries capability append, query, isolation and retention"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Plugin-Framework.md PF-AREQ6, § Time series).
 *
 * Real worker threads in a real `LiveServiceHost` over `fixtures/plugins-store`,
 * a real store on a temporary directory: nothing is mocked. The store's
 * retention and its persistence across a new instance (a host restart) are
 * checked on the store itself, with an injected clock.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import {
  appendFileSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { grantsFromManifest } from '../src/capabilities.js';
import { PluginHost } from '../src/host.js';
import { requestedCapabilities } from '../src/marketplace.js';
import {
  TimeseriesStore,
  retentionFromEnv,
  validateAppend,
  validateQuery,
} from '../src/timeseries-store.js';
import { NOGRANT, OTHER, PROBE, SHARED, storeHost } from './store-probe-helpers.js';
import { referencePluginsDir } from './helpers.js';

vi.setConfig({ testTimeout: 60_000 });

let logPath = '';
let failed = false;
const cleanups: (() => void | Promise<void>)[] = [];

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-timeseries-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  writeFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(async () => {
  for (const c of cleanups.splice(0).reverse()) await c();
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

function tempRoot(): string {
  const dir = mkdtempSync(join(tmpdir(), 'ah-ts-'));
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

const T0 = Date.parse('2026-12-15T00:00:00Z');
const point = (ts: number, value: number, labels: Record<string, string> = {}) => ({
  ts,
  value,
  labels,
});

describe('the timeseries grant', () => {
  it('only "timeseries": true grants it, and install prompts for storage.dir on its own', () => {
    expect(grantsFromManifest({ timeseries: true }).timeseries).toBe(true);
    expect(grantsFromManifest({ timeseries: ['append'] }).timeseries).toBe(false);
    expect(grantsFromManifest({ data: ['read'] }).timeseries).toBe(false);
    expect(grantsFromManifest({ storage: ['dir'] }).storageDir).toBe(true);
    expect(grantsFromManifest({ storage: true }).storageDir).toBe(false);
    expect(grantsFromManifest({ timeseries: true }).storageDir).toBe(false);
    expect(
      requestedCapabilities({ timeseries: true, storage: ['dir'], repositories: ['read'] }),
    ).toEqual(['timeseries', 'repositories.read', 'storage.dir']);
  });
});

describe('validation', () => {
  it('accepts well-formed points and refuses the first malformed one, naming it', () => {
    const ok = validateAppend('cfm.disk.steady', [
      { ts: T0, value: 1, labels: { repo: 'a' } },
      { ts: '2026-12-15T01:00:00Z', value: 2.5, unit: 'bytes' },
    ]);
    expect(ok).toEqual({
      ok: true,
      value: [
        { ts: T0, value: 1, labels: { repo: 'a' } },
        { ts: T0 + 3_600_000, value: 2.5, unit: 'bytes', labels: {} },
      ],
    });
    const cases: [unknown, unknown, RegExp][] = [
      ['bad name!', [], /series/],
      ['s', 'x', /array/],
      ['s', [{ ts: 'yesterday', value: 1 }], /point 0: ts/],
      ['s', [{ ts: T0, value: Infinity }], /finite/],
      ['s', [{ ts: T0, value: 1, labels: { 'bad key': 'v' } }], /label key/],
      ['s', [{ ts: T0, value: 1, labels: { k: 3 } }], /not a string/],
      ['s', [{ ts: T0, value: 1, labels: { k: 'x'.repeat(257) } }], /256/],
      ['s', [{ ts: T0, value: 1, unit: 'u'.repeat(33) }], /unit/],
      ['s', Array.from({ length: 1001 }, () => ({ ts: T0, value: 1 })), /1000/],
    ];
    for (const [series, points, why] of cases) {
      const r = validateAppend(series, points);
      expect(r.ok, JSON.stringify(points).slice(0, 80)).toBe(false);
      if (!r.ok) expect(r.error).toMatch(why);
    }
    expect(validateQuery('s', { latestBy: [] }).ok).toBe(false);
    expect(validateQuery('s', { perGroup: 101 }).ok).toBe(false);
    expect(validateQuery('s', { limit: 0 }).ok).toBe(false);
    expect(validateQuery('s', { from: '2026-12-15T00:00:00Z', latestBy: ['repo'] })).toEqual({
      ok: true,
      value: { from: T0, latestBy: ['repo'] },
    });
  });
});

describe('TimeseriesStore', () => {
  it('answers range, labels, latestBy/perGroup and limit, collapsing duplicates', async () => {
    const store = new TimeseriesStore(tempRoot(), { now: () => T0 + 10_000 });
    await store.append('t', 'p', 's', [
      point(T0 + 1, 10, { repo: 'a' }),
      point(T0 + 2, 20, { repo: 'b' }),
      point(T0 + 3, 11, { repo: 'a' }),
      point(T0 + 3, 11, { repo: 'a' }), // a duplicate: collapsed
      point(T0 + 4, 12, { repo: 'a', kind: 'x' }),
    ]);
    const values = async (q: Parameters<TimeseriesStore['query']>[3]) =>
      (await store.query('t', 'p', 's', q)).points.map(p => p.value);
    expect(await values({})).toEqual([10, 20, 11, 12]);
    expect(await values({ from: T0 + 2, to: T0 + 3 })).toEqual([20, 11]);
    expect(await values({ labels: { repo: 'a' } })).toEqual([10, 11, 12]);
    expect(await values({ labels: { repo: 'a', kind: 'x' } })).toEqual([12]);
    expect(await values({ latestBy: ['repo'] })).toEqual([20, 12]);
    expect(await values({ latestBy: ['repo'], perGroup: 2 })).toEqual([20, 11, 12]);
    // A missing label groups as the empty value.
    expect(await values({ latestBy: ['kind'] })).toEqual([11, 12]);
    expect(await store.query('t', 'p', 's', { limit: 2 })).toEqual({
      points: [point(T0 + 3, 11, { repo: 'a' }), point(T0 + 4, 12, { repo: 'a', kind: 'x' })],
      truncated: true,
    });
    // An unknown series is empty, not an error.
    expect(await store.query('t', 'p', 'nothing', {})).toEqual({ points: [], truncated: false });
  });

  it('keeps points across a new instance over the same root (a host restart)', async () => {
    const root = tempRoot();
    await new TimeseriesStore(root).append('t', 'p', 's', [point(T0, 7, { repo: 'a' })]);
    const again = await new TimeseriesStore(root).query('t', 'p', 's', {});
    expect(again.points).toEqual([point(T0, 7, { repo: 'a' })]);
  });

  it('keys by tenant and plugin: neither another tenant nor another plugin sees the points', async () => {
    const root = tempRoot();
    const store = new TimeseriesStore(root);
    await store.append('tenant-a', 'p', 's', [point(T0, 1)]);
    expect((await store.query('tenant-a', 'p', 's', {})).points).toHaveLength(1);
    expect((await store.query('tenant-b', 'p', 's', {})).points).toEqual([]);
    expect((await store.query('tenant-a', 'q', 's', {})).points).toEqual([]);
    // Hostile ids stay inside their own directories.
    expect(store.fileOf('..', '..', '..')).toBe(
      join(root, 'tenants', '%2E%2E', 'plugins', '%2E%2E', 'timeseries', '%2E%2E.jsonl'),
    );
  });

  it('retains the newest maxPoints and drops points older than maxAge, compacting atomically', async () => {
    const root = tempRoot();
    let now = T0;
    const store = new TimeseriesStore(root, { maxPoints: 4, maxAgeMs: 1000, now: () => now });
    for (let i = 0; i < 5; i++) await store.append('t', 'p', 's', [point(T0 + i, i)]);
    // 5 lines <= 4 x 1.25: not compacted yet, and the query still caps nothing.
    const file = store.fileOf('t', 'p', 's');
    expect(readFileSync(file, 'utf8').trim().split('\n')).toHaveLength(5);
    await store.append('t', 'p', 's', [point(T0 + 5, 5)]);
    // 6 > 5: compacted to the newest 4.
    expect(readFileSync(file, 'utf8').trim().split('\n')).toHaveLength(4);
    expect((await store.query('t', 'p', 's', {})).points.map(p => p.value)).toEqual([2, 3, 4, 5]);
    // Age: points older than now - maxAge are not answered.
    now = T0 + 1003;
    expect((await store.query('t', 'p', 's', {})).points.map(p => p.value)).toEqual([3, 4, 5]);
    // A torn last line (a crash mid-write) is skipped, not an error.
    appendFileSync(file, '{"ts":');
    expect((await store.query('t', 'p', 's', {})).points.map(p => p.value)).toEqual([3, 4, 5]);
  });

  it('serialises concurrent appends to one series', async () => {
    const store = new TimeseriesStore(tempRoot());
    await Promise.all(
      Array.from({ length: 50 }, (_, i) => store.append('t', 'p', 's', [point(T0 + i, i)])),
    );
    const values = (await store.query('t', 'p', 's', {})).points.map(p => p.value);
    expect(values).toEqual(Array.from({ length: 50 }, (_, i) => i));
  });

  it('takes retention from the environment, which may only lower it', () => {
    expect(retentionFromEnv({})).toEqual({ maxPoints: 50_000, maxAgeMs: 400 * 86_400_000 });
    expect(
      retentionFromEnv({
        AH_PLUGIN_HOST_TIMESERIES_MAX_POINTS: '100',
        AH_PLUGIN_HOST_TIMESERIES_MAX_AGE_DAYS: '9000',
      }),
    ).toEqual({ maxPoints: 100, maxAgeMs: 400 * 86_400_000 });
    expect(retentionFromEnv({ AH_PLUGIN_HOST_TIMESERIES_MAX_POINTS: 'lots' }).maxPoints).toBe(
      50_000,
    );
  });
});

describe('ctx.timeseries in live workers', () => {
  it('a granted worker appends and reads back its own series; other tenants and plugins read none', async () => {
    const { host, start, call } = storeHost(tempRoot(), { log });
    cleanups.push(() => host.shutdown());
    await start(PROBE, 'store-probe', 'org-a');
    await start(PROBE, 'store-probe', 'org-b');
    await start(OTHER, 'store-other', 'org-a');

    const appended = await call('store-probe', 'org-a', {
      op: 'append',
      series: 'cfm.memory.testPeak',
      points: [
        { ts: '2026-12-15T10:00:00Z', value: 1000, unit: 'bytes', labels: { repo: 'svc' } },
        { ts: '2026-12-15T11:00:00Z', value: 1500, unit: 'bytes', labels: { repo: 'svc' } },
        { ts: '2026-12-15T09:00:00Z', value: 300, unit: 'bytes', labels: { repo: 'lib' } },
      ],
    });
    expect(appended).toMatchObject({ tenant: 'org-a', result: { appended: 3 } });

    // The vacuity guard: the owner reads exactly what it wrote.
    const latest = await call('store-probe', 'org-a', {
      op: 'query',
      series: 'cfm.memory.testPeak',
      query: { latestBy: ['repo'] },
    });
    expect(latest.result).toEqual({
      points: [
        {
          ts: Date.parse('2026-12-15T09:00:00Z'),
          value: 300,
          unit: 'bytes',
          labels: { repo: 'lib' },
        },
        {
          ts: Date.parse('2026-12-15T11:00:00Z'),
          value: 1500,
          unit: 'bytes',
          labels: { repo: 'svc' },
        },
      ],
      truncated: false,
    });
    // The negative controls: the same plugin for another tenant, and another
    // plugin for the same tenant, see an empty series of the same name.
    const empty = { points: [], truncated: false };
    for (const [plugin, tenant] of [
      ['store-probe', 'org-b'],
      ['store-other', 'org-a'],
    ] as const) {
      const r = await call(plugin, tenant, { op: 'query', series: 'cfm.memory.testPeak' });
      expect(r.result, `${plugin}@${tenant}`).toEqual(empty);
    }
  });

  it('refuses an undeclared plugin, the shared tier, a malformed call and a host with no state root', async () => {
    const { host, start, call } = storeHost(tempRoot(), { log });
    cleanups.push(() => host.shutdown());
    await start(NOGRANT, 'store-nogrant', 'org-a');
    await start(SHARED, 'store-shared');
    await start(PROBE, 'store-probe', 'org-a');
    const req = { op: 'append', series: 's', points: [{ ts: T0, value: 1 }] };
    const nogrant = await call('store-nogrant', 'org-a', req);
    expect(nogrant.error).toBe('not-granted');
    expect(nogrant.message).toContain('"timeseries": true');
    expect((await call('store-shared', undefined, req)).error).toBe('shared-tier');
    const bad = await call('store-probe', 'org-a', {
      op: 'append',
      series: 's',
      points: [
        { ts: T0, value: 1 },
        { ts: T0, value: 'NaN' },
      ],
    });
    expect(bad).toMatchObject({ error: 'invalid' });
    expect(bad.message).toMatch(/point 1/);
    // Nothing of the refused append was stored.
    expect((await call('store-probe', 'org-a', { op: 'query', series: 's' })).result).toEqual({
      points: [],
      truncated: false,
    });
    expect(
      (await call('store-probe', 'org-a', { op: 'query', series: 's', query: { limit: -1 } }))
        .error,
    ).toBe('invalid');

    const bare = storeHost(null, { log });
    cleanups.push(() => bare.host.shutdown());
    await bare.start(PROBE, 'store-probe', 'org-a');
    expect((await bare.call('store-probe', 'org-a', req)).error).toBe('unavailable');
  });
});

describe('hosts that keep no state', () => {
  it('the batch host answers unavailable at once, so a plugin that needs a store still activates', async () => {
    // The reference set includes the cloud-fit monitor, which asks for its
    // storage directory and its series during activation.
    const host = new PluginHost({
      config: { experimental: { plugins: true } },
      pluginsDir: referencePluginsDir(),
    });
    await host.load();
    const frames = host
      .webFrameMessages()
      .map(m => m.params as Record<string, unknown>)
      .filter(p => p['contributionId'] === 'cloud-fit-monitor:cloud-fit');
    log(`cloud-fit frames: ${frames.length}`);
    expect(frames.length).toBeGreaterThan(0);
    expect(String(frames.at(-1)!['html'])).toContain(
      'the batch plugin host keeps no state directory',
    );
  });
});
