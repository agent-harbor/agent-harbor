/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { ActivityBuffer, sampleSeries } from '../lib/fleet-summary/activity-buffer';

const frame = (activeAgents: number, online = true) => ({
  activeAgents,
  tokensPerSec: activeAgents * 100,
  targetTokensPerSec: 1000,
  scope: 'fleet' as const,
  executors: [{ deviceName: 'build-01', activeAgents, tokensPerSec: 0, online }],
});

describe('the activity buffer', () => {
  it('keeps the last frame of each bucket and drops what is older than the window', () => {
    const b = new ActivityBuffer(10_000, 60_000);
    b.push(frame(1), 1_000);
    b.push(frame(2), 9_000);
    b.push(frame(3), 12_000);
    expect(b.samples().map(s => s.activeAgents)).toEqual([2, 3]);
    b.push(frame(4), 75_000);
    expect(b.samples().map(s => s.t)).toEqual([70_000]);
    expect(b.firstFrameAt).toBe(1_000);
  });

  it('lets recorded frames win over merged server history', () => {
    const b = new ActivityBuffer(10_000, 60_000);
    b.push(frame(5), 20_000);
    b.merge(
      [
        { t: 0, activeAgents: 1, tokensPerSec: 0, targetTokensPerSec: 0 },
        { t: 20_000, activeAgents: 9, tokensPerSec: 0, targetTokensPerSec: 0 },
      ],
      20_000,
    );
    expect(b.samples().map(s => s.activeAgents)).toEqual([1, 5]);
  });

  it('keeps each machine, offline as a gap', () => {
    const b = new ActivityBuffer(10_000, 60_000);
    b.push(frame(2), 0);
    b.push(frame(0, false), 10_000);
    expect(b.perDevice()).toEqual([
      {
        device: 'build-01',
        points: [
          { t: 0, v: 2 },
          { t: 10_000, v: null },
        ],
      },
    ]);
  });

  it('never bridges time nobody observed', () => {
    const series = sampleSeries(
      [
        { t: 0, activeAgents: 1, tokensPerSec: 0, targetTokensPerSec: 0 },
        { t: 15_000, activeAgents: 1, tokensPerSec: 0, targetTokensPerSec: 0 },
        { t: 120_000, activeAgents: 2, tokensPerSec: 0, targetTokensPerSec: 0 },
      ],
      'activeAgents',
      15_000,
    );
    expect(series.map(p => p.v)).toEqual([1, 1, null, 2]);
  });
});
