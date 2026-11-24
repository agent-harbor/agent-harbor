/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * profile): demand, the overload rule, and the horizontal rows: sorting, row
 * allocation for few and many executors, and the offline share.
 */

import { describe, expect, it } from 'vitest';

import {
  CPU_TARGET,
  cpuDemand,
  fleetCpuSummary,
  profileRows,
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

describe('the profile rows', () => {
  it('stack few machines most loaded first, each a whole-pixel band, no gaps', () => {
    const rows = profileRows([ex('low', 0.2), ex('high', 0.9), ex('mid', 0.6)], 11);
    expect(rows.map(r => r.executors[0])).toEqual(['high', 'mid', 'low']);
    expect(rows.map(r => [r.y, r.h])).toEqual([
      [0, 3],
      [3, 4],
      [7, 4],
    ]);
    expect(rows[0]!.length).toBeCloseTo(0.9 / CPU_TARGET);
  });

  it('put offline machines at the bottom, empty', () => {
    const rows = profileRows([ex('a', 0.7), ex('off', 0, { online: false }), ex('b', 0.2)], 9);
    expect(rows.map(r => [r.executors[0], r.offline, r.y, r.h])).toEqual([
      ['a', false, 0, 3],
      ['b', false, 3, 3],
      ['off', true, 6, 3],
    ]);
    expect(rows[2]!.length).toBe(0);
  });

  it('average several machines a pixel row, keeping an overload visible', () => {
    const fleet = Array.from({ length: 110 }, (_, i) =>
      ex(`m${String(i).padStart(3, '0')}`, 0.5, i === 0 ? { cpu_util: 1, psi_cpu_some: 0.5 } : {}),
    );
    const rows = profileRows(fleet, 11);
    expect(rows).toHaveLength(11);
    expect(rows.every(r => r.h === 1)).toBe(true);
    expect(rows[0]!.executors).toHaveLength(10);
    expect(rows[0]!.overloaded).toBe(true);
    expect(rows[0]!.length).toBeCloseTo((1.5 / CPU_TARGET + 9 * (0.5 / CPU_TARGET)) / 10);
    expect(rows[1]!.overloaded).toBe(false);
  });

  it('give the offline share rows in proportion, at least one each side', () => {
    const fleet = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i % 10 !== 0 }));
    const rows = profileRows(fleet, 10);
    expect(rows.filter(r => r.offline).map(r => r.y)).toEqual([9]);
    expect(rows.filter(r => !r.offline)).toHaveLength(9);
    const one = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i !== 0 }));
    expect(profileRows(one, 10).filter(r => r.offline)).toHaveLength(1);
    const allButOne = Array.from({ length: 500 }, (_, i) => ex(`m${i}`, 0.6, { online: i === 0 }));
    const rows2 = profileRows(allButOne, 10);
    expect(rows2.filter(r => !r.offline)).toHaveLength(1);
    expect(rows2.filter(r => r.offline)).toHaveLength(9);
  });

  it('fill the box with empty rows when every machine is offline, and leave none when none is', () => {
    const off = [ex('a', 0, { online: false }), ex('b', 0, { online: false })];
    expect(profileRows(off, 10).map(r => [r.offline, r.y, r.h])).toEqual([
      [true, 0, 5],
      [true, 5, 5],
    ]);
    expect(profileRows([ex('a', 0.5)], 10).some(r => r.offline)).toBe(false);
  });
});
