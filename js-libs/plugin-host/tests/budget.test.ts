// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X1 — per-frame size and per-contribution frame-rate budgets. A plugin that
 * breaches its budget is killed and restarted with backoff (reusing X0's
 * supervision), the breaching frame is never delivered, and another plugin's
 * session is unaffected.
 */

import { describe, it, expect, afterEach } from 'vitest';
import { rmSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { PluginHost } from '../src/host.js';
import {
  LiveSession,
  BudgetTracker,
  defaultLiveWorkerFactory,
  type DeliveredFrame,
  type BreachInfo,
} from '../src/live-host.js';
import { helloPanelPluginsDir, fixturePluginsDir } from './helpers.js';

const CLOCK = {
  nowMs: Date.parse('2026-07-17T10:00:00Z'),
  nowIso: '2026-07-17T10:00:00Z',
  seed: 0,
};
const ENABLED = { experimental: { plugins: true } };

function discoverOne(dir: string) {
  const found = new PluginHost({ config: ENABLED, pluginsDir: dir }).discover();
  expect(found).toHaveLength(1);
  return found[0]!;
}

describe('BudgetTracker (pure)', () => {
  it('flags a per-frame size breach and a per-contribution rate breach', () => {
    // Size budget.
    const size = new BudgetTracker(
      { maxFrameBytes: 100, maxFramesPerWindow: 1000, windowMs: 1000 },
      () => 0,
    );
    expect(size.check(50)).toEqual({ breach: false });
    expect(size.check(101)).toEqual({ breach: true, reason: 'frame-size' });

    // Rate budget: a fixed clock advancing 10ms/frame, 3 frames per 1s window.
    let t = 0;
    const rate = new BudgetTracker(
      { maxFrameBytes: 1_000_000, maxFramesPerWindow: 3, windowMs: 1000 },
      () => (t += 10),
    );
    expect(rate.check(1)).toEqual({ breach: false }); // t=10
    expect(rate.check(1)).toEqual({ breach: false }); // t=20
    expect(rate.check(1)).toEqual({ breach: false }); // t=30
    expect(rate.check(1)).toEqual({ breach: true, reason: 'frame-rate' }); // t=40, 4 in window
  });

  it('slides the rate window so old frames stop counting', () => {
    let t = 0;
    const rate = new BudgetTracker(
      { maxFrameBytes: 1_000_000, maxFramesPerWindow: 2, windowMs: 100 },
      () => t,
    );
    t = 0;
    expect(rate.check(1).breach).toBe(false);
    t = 50;
    expect(rate.check(1).breach).toBe(false);
    // 200ms later the first two are outside the window; not a breach.
    t = 250;
    expect(rate.check(1).breach).toBe(false);
  });
});

describe('frame budget breach restarts the worker', () => {
  let counterFile: string;

  afterEach(() => {
    delete process.env.GREEDY_COUNTER_FILE;
    delete process.env.GREEDY_BREACH_TIMES;
    if (counterFile && existsSync(counterFile)) rmSync(counterFile);
  });

  it('test_frame_budget_breach_restarts_worker', async () => {
    counterFile = join(tmpdir(), `ah-greedy-${process.pid}-${Date.now()}.txt`);
    process.env.GREEDY_COUNTER_FILE = counterFile;
    process.env.GREEDY_BREACH_TIMES = '2';

    const greedyFrames: DeliveredFrame[] = [];
    const breaches: BreachInfo[] = [];
    const greedy = new LiveSession({
      discovered: discoverOne(fixturePluginsDir('plugins-budget')),
      clock: CLOCK,
      workerFactory: defaultLiveWorkerFactory(),
      // Small per-frame size budget: the 5000-byte greedy frame breaches it.
      budget: { maxFrameBytes: 1024, maxFramesPerWindow: 1000, windowMs: 1000 },
      backoffBaseMs: 1,
      sleep: () => Promise.resolve(), // deterministic: no real delay
      onFrame: f => greedyFrames.push(f),
      onBreach: b => breaches.push(b),
    });

    // A well-behaved plugin running concurrently must be unaffected.
    const goodFrames: DeliveredFrame[] = [];
    const good = new LiveSession({
      discovered: discoverOne(helloPanelPluginsDir()),
      clock: CLOCK,
      workerFactory: defaultLiveWorkerFactory(),
      budget: { maxFrameBytes: 256 * 1024, maxFramesPerWindow: 1000, windowMs: 1000 },
      onFrame: f => goodFrames.push(f),
    });

    await Promise.all([greedy.start(), good.start()]);

    // The greedy worker was killed + restarted twice (backoff), then recovered.
    expect(greedy.restarts).toBe(2);
    expect(greedy.gaveUp).toBe(false);
    expect(greedy.alive).toBe(true);
    // Two size-budget breaches were reported.
    expect(breaches).toHaveLength(2);
    expect(breaches.every(b => b.reason === 'frame-size')).toBe(true);
    // The oversized (breaching) frames were NEVER delivered downstream — only the
    // recovered small frame reached the container.
    expect(greedyFrames).toHaveLength(1);
    expect(greedyFrames[0]!.html).toContain('ok 2');
    expect(greedyFrames.every(f => f.bytes <= 1024)).toBe(true);

    // The well-behaved plugin was completely unaffected by the neighbor's breach.
    expect(good.restarts).toBe(0);
    expect(good.alive).toBe(true);
    expect(good.gaveUp).toBe(false);
    expect(goodFrames.some(f => f.surface === 'web')).toBe(true);
    expect(goodFrames.some(f => f.surface === 'tui')).toBe(true);

    greedy.stop();
    good.stop();
  });
});
