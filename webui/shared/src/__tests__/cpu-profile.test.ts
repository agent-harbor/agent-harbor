/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * profile): demand, the overload rule, and the line: the hump order, few and
 * many executors, and the offline ends.
 */

import { describe, expect, it } from 'vitest';

import {
  CPU_TARGET,
  cpuDemand,
  fleetCpuSummary,
  humpOrder,
  profileLine,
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
  it('is the ideal length at the target utilization', () => {
    expect(cpuDemand(ex('a', CPU_TARGET)).length).toBeCloseTo(1);
  });

  it('adds PSI pressure past saturation and calls it overloaded over 0.25', () => {
    const d = cpuDemand(ex('a', 1, { psi_cpu_some: 0.4 }));
    expect(d).toMatchObject({ pressure: 0.4, source: 'psi', overloaded: true });
    expect(d.length).toBeCloseTo(1.4 / CPU_TARGET);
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

describe('the profile line', () => {
  it('lays the executors as a hump: the most loaded in the centre, the less loaded to both sides', () => {
    expect(humpOrder([5, 4, 3, 2, 1])).toEqual([4, 2, 1, 3, 5].map(i => 6 - i));
    const l = profileLine([ex('low', 0.2), ex('high', 0.9), ex('mid', 0.6)], 60);
    expect(l.points.map(p => p.executors[0])).toEqual(['mid', 'high', 'low']);
    expect(l.points.map(p => p.x)).toEqual([10, 30, 50]);
    expect(l.points[1]!.length).toBeCloseTo(0.9 / CPU_TARGET);
  });

  it('sorts descending left to right when asked', () => {
    const l = profileLine(
      [ex('low', 0.2), ex('high', 0.9), ex('mid', 0.6)],
      60,
      CPU_TARGET,
      'descending',
    );
    expect(l.points.map(p => p.executors[0])).toEqual(['high', 'mid', 'low']);
  });

  it('draws one executor as one point across the whole box: a flat line', () => {
    const l = profileLine([ex('only', 0.9)], 60);
    expect(l).toMatchObject({ x0: 0, x1: 60, offline: [] });
    expect(l.points).toHaveLength(1);
  });

  it('puts offline machines at both ends, where the line breaks', () => {
    const l = profileLine(
      [
        ex('a', 0.7),
        ex('off1', 0, { online: false }),
        ex('b', 0.2),
        ex('off2', 0, { online: false }),
        ex('off3', 0, { online: false }),
      ],
      50,
    );
    // Five slots of 10 px: one offline on the left, two on the right.
    expect(l.offline).toEqual([
      { x0: 0, x1: 10, count: 1 },
      { x0: 30, x1: 50, count: 2 },
    ]);
    expect([l.x0, l.x1]).toEqual([10, 30]);
    expect(l.points.map(p => p.x)).toEqual([15, 25]);
  });

  it('averages several machines a pixel column, keeping an overload visible', () => {
    const fleet = Array.from({ length: 500 }, (_, i) =>
      ex(`m${String(i).padStart(3, '0')}`, 0.5, i === 0 ? { cpu_util: 1, psi_cpu_some: 0.5 } : {}),
    );
    const l = profileLine(fleet, 100, CPU_TARGET, 'descending');
    expect(l.points).toHaveLength(100);
    expect(l.points[0]!.executors).toHaveLength(5);
    expect(l.points[0]!.overloaded).toBe(true);
    expect(l.points[0]!.length).toBeCloseTo((1.5 / CPU_TARGET + 4 * (0.5 / CPU_TARGET)) / 5);
    expect(l.points[1]!.overloaded).toBe(false);
  });

  it('gives the offline share pixels in proportion, at least one each side of the line', () => {
    const fleet = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i % 10 !== 0 }));
    const l = profileLine(fleet, 100);
    const offPx = l.offline.reduce((s, o) => s + (o.x1 - o.x0), 0);
    expect(offPx).toBe(10);
    expect(l.x1 - l.x0).toBe(90);
    const one = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i !== 0 }));
    expect(profileLine(one, 100).offline.reduce((s, o) => s + (o.x1 - o.x0), 0)).toBe(1);
  });

  it('is all offline ends when every machine is offline, and has none when none is', () => {
    const off = [ex('a', 0, { online: false }), ex('b', 0, { online: false })];
    const l = profileLine(off, 60);
    expect(l.points).toEqual([]);
    expect(l.offline.reduce((s, o) => s + o.count, 0)).toBe(2);
    expect(profileLine([ex('a', 0.5)], 60).offline).toEqual([]);
  });
});
