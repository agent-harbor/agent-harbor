/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * profile): one bar per executor, sorted by CPU demand, its height the
 * demand over the ideal utilization, so a healthy fleet draws a full
 * rectangle, under-used machines leave it incomplete, and overloaded ones
 * rise above it.
 *
 * - `util` is the busy share of the executor's cores over the sample
 *   (per-mode CPU time: 1 − (idle + iowait + steal) / total).
 * - `pressure` is the part of demand the cores could not serve: Linux PSI
 *   `cpu some` (the share of the sample in which runnable tasks waited for a
 *   CPU), else, where PSI does not exist (macOS, Windows), the 1-minute load
 *   per core beyond 1, capped at 1. Steal time (a VM's cores taken by its
 *   host) counts as pressure too: the larger of the two.
 * - `demand = util + pressure`; the bar's height is `demand / target`.
 * - An executor is **overloaded** when PSI `cpu some` is over 0.25 (the
 *   host-room `full` rule of Fleet-Capacity.md § Signal 1), or without PSI
 *   when its 1-minute load exceeds 1.5 × its cores, or when steal exceeds
 *   0.10.
 *
 * Pure.
 */

/** One executor's latest CPU sample (Fleet-Summary.md § Data sources, G4). */
export interface ExecutorCpu {
  executor: string;
  cores: number;
  /** Busy share of the cores over the sample, 0..1. */
  cpu_util: number;
  /** The 1-minute load average; `null` where the OS has none. */
  load1: number | null;
  /** PSI `cpu some` avg60 (0..1) of the sessions' cgroup, else the host; `null` off Linux. */
  psi_cpu_some: number | null;
  /** Steal share of CPU time (0..1); `null` on bare metal or when unknown. */
  steal: number | null;
  /** False with no heartbeat within the liveness window. */
  online: boolean;
}

/** The ideal utilization the bars are measured against (`fleet.pulse.cpu-target`). */
export const CPU_TARGET = 0.75;
/** PSI `cpu some` over this is overloaded (Fleet-Capacity.md Signal 1's `full`). */
export const OVERLOAD_PSI = 0.25;
/** Without PSI: a 1-minute load over this many times the cores is overloaded. */
export const OVERLOAD_LOAD_PER_CORE = 1.5;
/** Steal over this share is overloaded (the host takes the cores). */
export const OVERLOAD_STEAL = 0.1;
/** Under this share of the target an executor is under-used. */
export const UNDERUSED_SHARE = 0.5;
/** The tallest bar drawn, in ideal heights; taller ones are capped. */
export const MAX_HEIGHT = 1.6;

export interface CpuDemand {
  util: number;
  pressure: number;
  /** Where the pressure came from. */
  source: 'psi' | 'load' | 'steal' | 'none';
  demand: number;
  /** Demand over the target: 1 is the ideal height. */
  height: number;
  overloaded: boolean;
  underused: boolean;
}

const clamp01 = (v: number) => Math.min(1, Math.max(0, v));

export function cpuDemand(e: ExecutorCpu, target = CPU_TARGET): CpuDemand {
  const util = clamp01(e.cpu_util);
  let pressure = 0;
  let source: CpuDemand['source'] = 'none';
  if (e.psi_cpu_some !== null) {
    pressure = clamp01(e.psi_cpu_some);
    source = 'psi';
  } else if (e.load1 !== null && e.cores > 0) {
    pressure = clamp01(e.load1 / e.cores - 1);
    source = 'load';
  }
  if (e.steal !== null && e.steal > pressure) {
    pressure = clamp01(e.steal);
    source = 'steal';
  }
  const demand = util + pressure;
  const overloaded =
    (e.psi_cpu_some !== null
      ? e.psi_cpu_some > OVERLOAD_PSI
      : e.load1 !== null && e.cores > 0 && e.load1 > OVERLOAD_LOAD_PER_CORE * e.cores) ||
    (e.steal !== null && e.steal > OVERLOAD_STEAL);
  return {
    util,
    pressure,
    source,
    demand,
    height: demand / target,
    overloaded,
    underused: util < UNDERUSED_SHARE * target,
  };
}

export interface ProfileBar {
  /** Left edge and width in px. */
  x: number;
  w: number;
  /** Mean height of its executors (1 = ideal). */
  height: number;
  /** The executors it stands for, most loaded first. */
  executors: string[];
  /** Any of them overloaded. */
  overloaded: boolean;
}

export interface FleetCpuSummary {
  online: number;
  offline: number;
  /** Core-weighted mean utilization of the online executors. */
  meanUtil: number;
  overloaded: number;
  underused: number;
}

export function fleetCpuSummary(
  executors: readonly ExecutorCpu[],
  target = CPU_TARGET,
): FleetCpuSummary {
  const online = executors.filter(e => e.online);
  let cores = 0;
  let busy = 0;
  let overloaded = 0;
  let underused = 0;
  for (const e of online) {
    const d = cpuDemand(e, target);
    cores += e.cores;
    busy += d.util * e.cores;
    if (d.overloaded) overloaded++;
    else if (d.underused) underused++;
  }
  return {
    online: online.length,
    offline: executors.length - online.length,
    meanUtil: cores > 0 ? busy / cores : 0,
    overloaded,
    underused,
  };
}

/** The offline machines' share of the profile: empty slots at the right. */
export interface OfflineSlot {
  x: number;
  w: number;
  count: number;
  /** The width of one machine's slot when each machine has its own (few machines), else `null`. */
  slot: number | null;
}

export interface ProfileLayout {
  bars: ProfileBar[];
  offline: OfflineSlot | null;
}

type Row = { e: ExecutorCpu; d: CpuDemand };

function sortedOnline(executors: readonly ExecutorCpu[], target: number): Row[] {
  return executors
    .filter(e => e.online)
    .map(e => ({ e, d: cpuDemand(e, target) }))
    .sort((a, b) => b.d.height - a.d.height || a.e.executor.localeCompare(b.e.executor));
}

/** The online rows' bars in `w` px (see {@link profileLayout}). */
function onlineBars(rows: readonly Row[], w: number, slot?: number): ProfileBar[] {
  const n = rows.length;
  if (n === 0 || w <= 0) return [];
  if (slot !== undefined || n <= w / 3) {
    const s = slot ?? Math.floor(w / n);
    const gap = s >= 3 ? 1 : 0;
    return rows.map((r, i) => ({
      x: i * s,
      w: s - gap,
      height: r.d.height,
      executors: [r.e.executor],
      overloaded: r.d.overloaded,
    }));
  }
  if (n <= w) {
    const step = w / n;
    return rows.map((r, i) => ({
      x: Math.floor(i * step),
      w: Math.max(1, Math.floor((i + 1) * step) - Math.floor(i * step)),
      height: r.d.height,
      executors: [r.e.executor],
      overloaded: r.d.overloaded,
    }));
  }
  const bars: ProfileBar[] = [];
  for (let j = 0; j < w; j++) {
    const group = rows.slice(Math.floor((j * n) / w), Math.floor(((j + 1) * n) / w));
    if (group.length === 0) continue;
    bars.push({
      x: j,
      w: 1,
      height: group.reduce((sum, r) => sum + r.d.height, 0) / group.length,
      executors: group.map(r => r.e.executor),
      overloaded: group.some(r => r.d.overloaded),
    });
  }
  return bars;
}

/**
 * The profile in a box `width` px wide (Fleet-Summary.md § Fleet CPU
 * profile → Drawing). The online executors are sorted by demand, most loaded
 * first, ties by name. The offline ones take the right end, their share of
 * the width proportional to their number (the operator, 2026-11-24), drawn as
 * empty slots so offline reads differently from idle at 0 %.
 *
 * - With at most `width / 3` executors in all, every executor, online or
 *   offline, gets an equal whole-pixel slot (a 1 px gap inside it).
 * - Otherwise the offline share is `round(width × offline / all)` px, at
 *   least 1 px when any is offline and leaving at least 1 px when any is
 *   online. The online executors fill the rest: a 1 px column each when they
 *   fit, else each pixel column `j` of `w` stands for the executors
 *   `floor(j·n/w) .. floor((j+1)·n/w) − 1` and its height is their arithmetic
 *   mean (each machine weighs the same), overloaded when any of them is.
 */
export function profileLayout(
  executors: readonly ExecutorCpu[],
  width: number,
  target = CPU_TARGET,
): ProfileLayout {
  const rows = sortedOnline(executors, target);
  const total = executors.length;
  const nOff = total - rows.length;
  const w = Math.max(1, Math.floor(width));
  if (total === 0) return { bars: [], offline: null };
  if (total <= w / 3) {
    const slot = Math.floor(w / total);
    return {
      bars: onlineBars(rows, rows.length * slot, slot),
      offline: nOff > 0 ? { x: rows.length * slot, w: nOff * slot, count: nOff, slot } : null,
    };
  }
  let wOff = nOff > 0 ? Math.max(1, Math.round((w * nOff) / total)) : 0;
  if (rows.length > 0) wOff = Math.min(wOff, w - 1);
  const wOn = w - wOff;
  return {
    bars: onlineBars(rows, wOn),
    offline: nOff > 0 ? { x: wOn, w: wOff, count: nOff, slot: null } : null,
  };
}

/** The online executors' bars alone, in the whole width (no offline share). */
export function profileBars(
  executors: readonly ExecutorCpu[],
  width: number,
  target = CPU_TARGET,
): ProfileBar[] {
  return profileLayout(
    executors.filter(e => e.online),
    width,
    target,
  ).bars;
}
