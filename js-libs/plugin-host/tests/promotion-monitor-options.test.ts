// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion monitor reads its settings from the plugin options the host
 * passes (PMON-M2; PF-AREQ2 in specs/Plugin-Framework.md § Plugin Options): its
 * manifest declares `repos`, `refresh-interval` (default 5m), `campaigns` and
 * `pr-red-quiet` (default 6h); `activate` polls at the configured interval, and an
 * `onOptionsChanged` call reschedules the next poll or refreshes a changed
 * repository list without restarting anything. The plugin runs here against a
 * hand-built context with injected timers and reader, so no network call and no
 * real wait is made.
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { parseOptionDecls, resolvePluginOptions } from '../src/plugin-options.js';
import { referencePluginsDir } from './helpers.js';
import { activate } from '../plugins/promotion-monitor/index.mjs';
import {
  MAX_REFRESH_MS,
  MIN_REFRESH_MS,
  Poller,
  durationMs,
  monitorSettings,
} from '../plugins/promotion-monitor/settings.mjs';

const MONITOR_DIR = join(referencePluginsDir(), 'promotion-monitor');
const MANIFEST = JSON.parse(readFileSync(join(MONITOR_DIR, 'ah-plugin.json'), 'utf8')) as Record<
  string,
  unknown
>;

/** Resolve options as the host does for the monitor's manifest. */
function resolved(configured: Record<string, unknown> | undefined): Record<string, unknown> {
  const { decls, errors } = parseOptionDecls('promotion-monitor', MANIFEST);
  expect(errors).toEqual([]);
  return resolvePluginOptions('promotion-monitor', decls, configured, 'tenant:t1').options;
}

/** Fake timers: the armed timers and the cleared ones, by id. */
function fakeTimers() {
  let next = 1;
  const armed = new Map<number, { fn: () => void; ms: number }>();
  return {
    armed,
    setTimer: (fn: () => void, ms: number) => {
      const id = next++;
      armed.set(id, { fn, ms });
      return id;
    },
    clearTimer: (id: unknown) => {
      armed.delete(id as number);
    },
    /** The delays of the timers armed now. */
    delays: () => [...armed.values()].map(t => t.ms),
    /** Fire the one armed timer, as its delay running out would. */
    fireOnly: () => {
      expect(armed.size).toBe(1);
      const [[id, timer]] = [...armed.entries()] as [[number, { fn: () => void }]];
      armed.delete(id);
      timer.fn();
    },
  };
}

/** A context that records frames and keeps the options handler. */
function fakeCtx(options: Record<string, unknown>) {
  const web: string[] = [];
  let optionsHandler: ((o: Record<string, unknown>) => void) | undefined;
  const ctx = {
    pluginId: 'promotion-monitor',
    options,
    registerPanel: (p: { id: string }) => `promotion-monitor:${p.id}`,
    pushWebFrame: (_id: string, html: string) => web.push(html),
    pushTuiFrame: () => {},
    onEvent: () => {},
    secret: (name: string) => (name === 'github_token' ? 'test-token' : undefined),
    onOptionsChanged: (h: (o: Record<string, unknown>) => void) => {
      optionsHandler = h;
    },
  };
  return {
    ctx,
    web,
    change: (next: Record<string, unknown>) => {
      ctx.options = next;
      optionsHandler!(next);
    },
  };
}

/** A reader that records the repository lists it was asked for. */
function fakeReader() {
  const calls: string[][] = [];
  return {
    calls,
    reader: {
      fetchRepos: async (repos: string[]) => {
        calls.push([...repos]);
        return new Map();
      },
    },
  };
}

const flush = () => new Promise(r => setTimeout(r, 0));

describe('the promotion monitor takes its settings from options', () => {
  it('declares repos, refresh-interval (5m), campaigns and pr-red-quiet (6h)', () => {
    expect(resolved(undefined)).toEqual({ 'refresh-interval': '5m', 'pr-red-quiet': '6h' });
    const settings = monitorSettings(
      resolved({
        repos: ['metacraft-labs/a', 'b'],
        campaigns: { 'promote@promotions': ['metacraft-labs/a', 'metacraft-labs/c'] },
        'refresh-interval': '10m',
        'pr-red-quiet': '2h',
      }),
    );
    expect(settings).toEqual({
      repos: ['metacraft-labs/a', 'b', 'metacraft-labs/c'],
      refreshMs: 600_000,
      redQuietHours: 2,
      campaigns: { 'promote@promotions': ['metacraft-labs/a', 'metacraft-labs/c'] },
    });
    // A repository outside the pattern is refused by the schema: the option
    // falls back to absent, so nothing is watched.
    expect(resolved({ repos: ['not a repo'] })).not.toHaveProperty('repos');
    // The interval has a floor.
    expect(monitorSettings({ 'refresh-interval': '5s' }).refreshMs).toBe(MIN_REFRESH_MS);
    // And a ceiling: a timer delay past 2^31 - 1 ms fires at once, so `30d`
    // must not turn into a tight poll loop.
    expect(monitorSettings({ 'refresh-interval': '30d' }).refreshMs).toBe(MAX_REFRESH_MS);
    expect(MAX_REFRESH_MS).toBe(2 ** 31 - 1);
    expect(durationMs('2h')).toBe(7_200_000);
    expect(durationMs('1h30m')).toBeNull();
  });

  it('with no repositories it shows the unconfigured state and never polls', async () => {
    const timers = fakeTimers();
    const { reader, calls } = fakeReader();
    const { ctx, web } = fakeCtx(resolved(undefined));
    await activate(ctx, { reader, setTimer: timers.setTimer, clearTimer: timers.clearTimer });
    expect(web.at(-1)).toContain('No repositories configured.');
    expect(calls).toEqual([]);
    expect(timers.delays()).toEqual([]);
  });

  it('polls at refresh-interval and an options update reschedules it without a restart', async () => {
    const timers = fakeTimers();
    const { reader, calls } = fakeReader();
    const { ctx, change } = fakeCtx(
      resolved({ repos: ['metacraft-labs/a'], 'refresh-interval': '10m' }),
    );
    await activate(ctx, { reader, setTimer: timers.setTimer, clearTimer: timers.clearTimer });
    expect(calls).toEqual([['metacraft-labs/a']]);
    expect(timers.delays(), 'the next poll is 10 min out').toEqual([600_000]);

    // The interval changes: the pending poll is replaced, nothing is read now.
    change(resolved({ repos: ['metacraft-labs/a'], 'refresh-interval': '1m' }));
    expect(timers.delays()).toEqual([60_000]);
    expect(calls).toHaveLength(1);

    // The timer fires: one read, then the next poll at the new interval.
    timers.fireOnly();
    await flush();
    expect(calls).toHaveLength(2);
    expect(timers.delays()).toEqual([60_000]);

    // The repositories change: they are read at once.
    change(resolved({ repos: ['metacraft-labs/a', 'metacraft-labs/b'], 'refresh-interval': '1m' }));
    await flush();
    expect(calls.at(-1)).toEqual(['metacraft-labs/a', 'metacraft-labs/b']);
    expect(timers.delays()).toEqual([60_000]);

    // Every repository removed: polling stops.
    change(resolved({}));
    expect(timers.delays()).toEqual([]);
  });

  it('the poller runs one read at a time and keeps going after a failure', async () => {
    const timers = fakeTimers();
    let release: () => void = () => {};
    let runs = 0;
    const poller = new Poller({
      run: () =>
        new Promise<void>((resolve, reject) => {
          runs += 1;
          if (runs === 1) release = resolve;
          else reject(new Error('forge down'));
        }),
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });
    const first = poller.start(1000);
    poller.refreshNow(); // asked for while the first run is in flight
    expect(runs).toBe(1);
    release();
    await first;
    expect(runs, 'the queued refresh ran once the first ended').toBe(2);
    expect(timers.delays()).toEqual([1000]);
    poller.stop();
    expect(timers.delays()).toEqual([]);
  });
});

describe('the live panel shows its last refresh and its next read', () => {
  const NOW = Date.parse('2026-11-20T08:30:00Z');
  const at = (ms: number) => new Date(ms).toISOString();
  const next = (html: string) =>
    /data-ah-next-refresh>next <time datetime="([^"]+)">/.exec(html)?.[1];
  const refreshed = (html: string) => /refreshed <time datetime="([^"]+)">/.exec(html)?.[1];

  it('shows the refresh time and the next read, and moves the next read when the interval changes', async () => {
    const timers = fakeTimers();
    const { reader } = fakeReader();
    const { ctx, web, change } = fakeCtx(
      resolved({ repos: ['metacraft-labs/a'], 'refresh-interval': '10m' }),
    );
    const frames = () => web.length;
    await activate(ctx, {
      reader,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
      now: () => NOW,
    });
    expect(web[0]).toContain('data-ah-status="loading"');
    expect(refreshed(web.at(-1)!)).toBe(at(NOW));
    expect(next(web.at(-1)!)).toBe(at(NOW + 600_000));
    // The run's own arming matches the frame: no extra frame for it.
    expect(frames()).toBe(2);

    change(resolved({ repos: ['metacraft-labs/a'], 'refresh-interval': '1m' }));
    expect(frames()).toBe(3);
    expect(next(web.at(-1)!)).toBe(at(NOW + 60_000));
    expect(refreshed(web.at(-1)!), 'no new read').toBe(at(NOW));
  });

  it('a failed refresh keeps the last rows and their refresh time', async () => {
    const timers = fakeTimers();
    let fail = false;
    let clock = NOW;
    const reader = {
      fetchRepos: async (repos: string[]) => {
        if (fail) throw new Error('HTTP 502');
        return new Map(repos.map(r => [r, { facts: null, errors: ['not found'] }]));
      },
    };
    const { ctx, web } = fakeCtx(
      resolved({ repos: ['metacraft-labs/a'], 'refresh-interval': '5m' }),
    );
    await activate(ctx, {
      reader,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
      now: () => clock,
    });
    expect(web.at(-1)).toContain('data-repo="metacraft-labs/a"');
    fail = true;
    clock = NOW + 300_000;
    timers.fireOnly();
    await flush();
    const last = web.at(-1)!;
    expect(last).toContain('data-ah-status="forge-error"');
    expect(last).toContain('Reading GitHub failed: HTTP 502. Showing the last refresh.');
    expect(last, 'the rows of the last refresh that worked').toContain(
      'data-repo="metacraft-labs/a"',
    );
    expect(refreshed(last), 'and its time').toBe(at(NOW));
    expect(next(last)).toBe(at(clock + 300_000));
    expect(timers.delays(), 'polling goes on').toEqual([300_000]);
  });

  it('shows the owning session as unknown until sessions are read', async () => {
    const timers = fakeTimers();
    const reader = {
      fetchRepos: async (repos: string[]) =>
        new Map(repos.map(r => [r, { facts: null, errors: ['not found'] }])),
    };
    const { ctx, web } = fakeCtx(resolved({ repos: ['metacraft-labs/a'] }));
    await activate(ctx, { reader, setTimer: timers.setTimer, clearTimer: timers.clearTimer });
    const row = /<tr data-repo="metacraft-labs\/a"[^>]*>(.*?)<\/tr>/s.exec(web.at(-1)!)?.[1];
    expect(row).toBeDefined();
    expect(row).toContain(
      '<span class="ahpm-muted" title="Owning sessions are not read yet">—</span>',
    );
    expect(row).not.toContain('no session');
  });
});
