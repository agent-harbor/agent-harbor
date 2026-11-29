/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU over time (Fleet-Summary.md § Fleet CPU over time): a
 * sample's three loads and counts, merging the server's history with the
 * reads, and gaps.
 */

import { describe, expect, it } from 'vitest';

import { CPU_TARGET, type ExecutorCpu } from '../lib/fleet-summary/cpu-profile';
import { addCpuStats, cpuStat, cpuStatSeries, fmtLoad } from '../lib/fleet-summary/cpu-series';

const ex = (executor: string, util: number, extra: Partial<ExecutorCpu> = {}): ExecutorCpu => ({
  executor,
  cores: 16,
  cpu_util: util,
  load1: null,
  psi_cpu_some: 0,
  steal: null,
  online: true,
  ...extra,
});

describe('a CPU sample', () => {
  it('averages the online machines, each weighing the same, and counts the overloaded', () => {
    const s = cpuStat(
      [
        ex('a', 0.9, { psi_cpu_some: 0.4 }),
        ex('b', 0.5, { cores: 64 }),
        ex('c', 0.1),
        ex('off', 0.8, { online: false }),
      ],
      1000,
    );
    expect(s).toMatchObject({ t: 1000, online: 3, total: 4, overloaded: 1 });
    // Demand: util plus the pressure the cores could not serve.
    expect(s.max).toBeCloseTo(1.3);
    expect(s.min).toBeCloseTo(0.1);
    expect(s.mean).toBeCloseTo((1.3 + 0.5 + 0.1) / 3);
    expect(fmtLoad(s.max!)).toBe('130%');
  });

  it('has no loads with no machine online', () => {
    expect(cpuStat([ex('a', 0.5, { online: false })], 0)).toMatchObject({
      online: 0,
      total: 1,
      mean: null,
      min: null,
      max: null,
    });
    expect(CPU_TARGET).toBe(0.75);
  });
});

describe('the series', () => {
  const at = (t: number, mean: number) => ({
    t,
    online: 1,
    total: 1,
    mean,
    min: mean,
    max: mean,
    overloaded: 0,
  });

  it('merges the history and the reads: one sample per time, the window pruned', () => {
    const merged = addCpuStats(
      [at(0, 0.1), at(60_000, 0.2)],
      [at(60_000, 0.3), at(4_000_000, 0.4)],
      3_940_000,
    );
    expect(merged.map(s => [s.t, s.mean])).toEqual([
      [60_000, 0.3],
      [4_000_000, 0.4],
    ]);
  });

  it('breaks the lines over a stretch without samples', () => {
    const points = cpuStatSeries([at(0, 0.1), at(60_000, 0.2), at(600_000, 0.3)], 'mean', 180_000);
    expect(points.map(p => p.v)).toEqual([0.1, 0.2, null, 0.3]);
  });
});
