/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * profile): demand, the overload rule, sorting and pixel aggregation.
 */

import { describe, expect, it } from 'vitest';

import {
  CPU_TARGET,
  cpuDemand,
  fleetCpuSummary,
  profileBars,
  profileLayout,
  type ExecutorCpu,
} from '../lib/fleet-summary/cpu-profile';

const ex = (executor: string, cpu_util: number, extra: Partial<ExecutorCpu> = {}): ExecutorCpu => ({
  executor,
  cores: 16,
  cpu_util,
  load1: null,
  psi_cpu_some: 0,
  steal: null,
  online: true,
  ...extra,
});

describe('CPU demand', () => {
  it('is the ideal height at the target utilization', () => {
    expect(cpuDemand(ex('a', CPU_TARGET)).height).toBeCloseTo(1);
  });

  it('adds PSI pressure past saturation and calls it overloaded over 0.25', () => {
    const d = cpuDemand(ex('a', 1, { psi_cpu_some: 0.4 }));
    expect(d).toMatchObject({ pressure: 0.4, source: 'psi', overloaded: true });
    expect(d.height).toBeCloseTo(1.4 / CPU_TARGET);
    expect(cpuDemand(ex('b', 0.9, { psi_cpu_some: 0.1 })).overloaded).toBe(false);
  });

  it('falls back to load per core where there is no PSI', () => {
    const mac = ex('mac', 0.97, { psi_cpu_some: null, load1: 17.5, cores: 10 });
    expect(cpuDemand(mac)).toMatchObject({ source: 'load', overloaded: true });
    expect(cpuDemand(mac).pressure).toBeCloseTo(0.75);
    expect(cpuDemand({ ...mac, load1: 12 }).overloaded).toBe(false);
  });

  it('counts steal as pressure and overload', () => {
    expect(cpuDemand(ex('vm', 0.9, { steal: 0.18 }))).toMatchObject({
      source: 'steal',
      overloaded: true,
    });
  });

  it('marks a machine under half the target under-used', () => {
    expect(cpuDemand(ex('a', 0.3)).underused).toBe(true);
    expect(cpuDemand(ex('a', 0.4)).underused).toBe(false);
  });
});

describe('the profile bars', () => {
  it('sorts the online machines by demand, widest bars for few machines', () => {
    const bars = profileBars(
      [ex('low', 0.2), ex('high', 0.9), ex('mid', 0.6), ex('off', 0.5, { online: false })],
      60,
    );
    expect(bars.map(b => b.executors[0])).toEqual(['high', 'mid', 'low']);
    expect(bars.map(b => [b.x, b.w])).toEqual([
      [0, 19],
      [20, 19],
      [40, 19],
    ]);
  });

  it('gives each machine a pixel column when they fit', () => {
    const bars = profileBars(
      Array.from({ length: 50 }, (_, i) => ex(`m${i}`, i / 50)),
      60,
    );
    expect(bars).toHaveLength(50);
    expect(bars.every(b => b.w >= 1)).toBe(true);
  });

  it('averages several machines a pixel, and keeps an overload visible', () => {
    const fleet = Array.from({ length: 500 }, (_, i) =>
      ex(`m${String(i).padStart(3, '0')}`, 0.5, i === 0 ? { cpu_util: 1, psi_cpu_some: 0.5 } : {}),
    );
    const bars = profileBars(fleet, 100);
    expect(bars).toHaveLength(100);
    expect(bars[0]!.executors).toHaveLength(5);
    expect(bars[0]!.overloaded).toBe(true);
    const mean = (1.5 / CPU_TARGET + 4 * (0.5 / CPU_TARGET)) / 5;
    expect(bars[0]!.height).toBeCloseTo(mean);
    expect(bars[1]!.overloaded).toBe(false);
  });

  it('summarises the fleet core-weighted', () => {
    const s = fleetCpuSummary([
      ex('a', 1, { cores: 30 }),
      ex('b', 0, { cores: 10 }),
      ex('c', 0.5, { online: false }),
    ]);
    expect(s).toMatchObject({ online: 2, offline: 1, underused: 1 });
    expect(s.meanUtil).toBeCloseTo(0.75);
  });
});

describe('offline machines in the profile', () => {
  it('give few machines each an empty slot at the right', () => {
    const l = profileLayout(
      [
        ex('a', 0.7),
        ex('off1', 0, { online: false }),
        ex('b', 0.2),
        ex('off2', 0, { online: false }),
      ],
      80,
    );
    expect(l.bars.map(b => [b.executors[0], b.x, b.w])).toEqual([
      ['a', 0, 19],
      ['b', 20, 19],
    ]);
    expect(l.offline).toEqual({ x: 40, w: 40, count: 2, slot: 20 });
  });

  it('take a share of the width proportional to their number', () => {
    const fleet = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i % 10 !== 0 }));
    const l = profileLayout(fleet, 100);
    expect(l.offline).toEqual({ x: 90, w: 10, count: 50, slot: null });
    expect(l.bars).toHaveLength(90);
    expect(l.bars.every(b => b.x < 90)).toBe(true);
  });

  it('keep at least a pixel each side when one side is tiny', () => {
    const one = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i !== 0 }));
    expect(profileLayout(one, 100).offline?.w).toBe(1);
    const allButOne = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i === 0 }));
    const l = profileLayout(allButOne, 100);
    expect(l.offline?.w).toBe(99);
    expect(l.bars).toHaveLength(1);
  });

  it('fill the whole box when every machine is offline, and leave none when none is', () => {
    const off = [ex('a', 0, { online: false }), ex('b', 0, { online: false })];
    expect(profileLayout(off, 60)).toEqual({
      bars: [],
      offline: { x: 0, w: 60, count: 2, slot: 30 },
    });
    expect(profileLayout([ex('a', 0.5)], 60).offline).toBeNull();
  });
});
