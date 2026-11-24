/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * profile): a line through every executor's CPU demand over the ideal
 * utilization, the executors along x (the most loaded in the centre), the
 * ideal a horizontal reference line, so a healthy fleet draws a straight line
 * on the ideal, under-used machines dip below it, and overloaded ones rise
 * above it as colour-coded excess.
 *
 * - `util` is the busy share of the executor's cores over the sample
 *   (per-mode CPU time: 1 − (idle + iowait + steal) / total).
 * - `pressure` is the part of demand the cores could not serve: Linux PSI
 *   `cpu some` (the share of the sample in which runnable tasks waited for a
 *   CPU), else, where PSI does not exist (macOS, Windows), the 1-minute load
 *   per core beyond 1, capped at 1. Steal time (a VM's cores taken by its
 *   host) counts as pressure too: the larger of the two.
 * - `demand = util + pressure`; the bar's length is `demand / target`.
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
/**
 * The plot's top, in ideal lengths: the ideal sits at two thirds of the
 * height, as the tok/s target does; higher points are capped.
 */
export const MAX_LENGTH = 1.5;

export interface CpuDemand {
  util: number;
  pressure: number;
  /** Where the pressure came from. */
  source: 'psi' | 'load' | 'steal' | 'none';
  demand: number;
  /** Demand over the target: 1 is the ideal. */
  length: number;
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
    length: demand / target,
    overloaded,
    underused: util < UNDERUSED_SHARE * target,
  };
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

/** One point of the line: an executor, or a group of them in one pixel column. */
export interface ProfilePoint {
  /** The point's x in px (the centre of its slot or column). */
  x: number;
  /** Mean demand over the target of its executors (1 = the ideal). */
  length: number;
  /** The executors it stands for. */
  executors: string[];
  /** Any of them overloaded. */
  overloaded: boolean;
}

export interface ProfileLine {
  /** The online share: the line runs from `x0` to `x1`, flat beyond the first and last points. */
  x0: number;
  x1: number;
  points: ProfilePoint[];
  /** The offline share: spans at the ends, drawn as a dotted baseline (a gap in the line). */
  offline: Array<{ x0: number; x1: number; count: number }>;
}

/** How the executors are laid along x: a hump (most loaded in the centre) or descending. */
export type ProfileOrder = 'hump' | 'descending';

/**
 * The most loaded in the centre, the less loaded alternating outward to both
 * sides: from a descending list, each next item goes to the right, then the
 * left, of what is placed so far.
 */
export function humpOrder<T>(descending: readonly T[]): T[] {
  const out: T[] = [];
  descending.forEach((item, i) => {
    if (i % 2 === 0) out.push(item);
    else out.unshift(item);
  });
  return out;
}

/**
 * The profile as a line in a box `width` px wide (Fleet-Summary.md § Fleet
 * CPU profile → Drawing). The online executors, sorted by demand, are laid
 * along x in `order` (the hump by default); the offline ones take both ends,
 * half on each side (the odd one on the right), where the line breaks.
 *
 * - With at most one executor a pixel, every executor, online or offline,
 *   gets an equal slot (`width / n`), a point at the centre of each online
 *   one.
 * - Otherwise the offline share is `round(width × offline / all)` px, at
 *   least 1 px when any is offline and leaving at least 1 px when any is
 *   online; the online share's pixel column `j` stands for the executors
 *   `floor(j·n/w) .. floor((j+1)·n/w) − 1` of the order, at their mean,
 *   overloaded when any of them is.
 */
export function profileLine(
  executors: readonly ExecutorCpu[],
  width: number,
  target = CPU_TARGET,
  order: ProfileOrder = 'hump',
): ProfileLine {
  const w = Math.max(1, width);
  const sorted = executors
    .filter(e => e.online)
    .map(e => ({ name: e.executor, d: cpuDemand(e, target) }))
    .sort((a, b) => b.d.length - a.d.length || a.name.localeCompare(b.name));
  const online = order === 'hump' ? humpOrder(sorted) : sorted;
  const nOff = executors.length - online.length;
  const total = executors.length;
  if (total === 0) return { x0: 0, x1: w, points: [], offline: [] };
  const offLeft = Math.floor(nOff / 2);
  const offRight = nOff - offLeft;
  let leftW: number;
  let rightW: number;
  if (total <= w) {
    const slot = w / total;
    leftW = offLeft * slot;
    rightW = offRight * slot;
  } else {
    let off = nOff > 0 ? Math.max(1, Math.round((w * nOff) / total)) : 0;
    if (online.length > 0) off = Math.min(off, Math.floor(w) - 1);
    leftW = Math.floor((off * offLeft) / Math.max(1, nOff));
    rightW = off - leftW;
  }
  const x0 = leftW;
  const x1 = w - rightW;
  const offline: ProfileLine['offline'] = [];
  if (offLeft > 0 && leftW > 0) offline.push({ x0: 0, x1: leftW, count: offLeft });
  if (offRight > 0 && rightW > 0) offline.push({ x0: x1, x1: w, count: offRight });
  const n = online.length;
  const span = x1 - x0;
  const points: ProfilePoint[] = [];
  if (n > 0) {
    if (total <= w) {
      const slot = span / n;
      online.forEach((m, i) =>
        points.push({
          x: x0 + (i + 0.5) * slot,
          length: m.d.length,
          executors: [m.name],
          overloaded: m.d.overloaded,
        }),
      );
    } else {
      const cols = Math.max(1, Math.floor(span));
      for (let j = 0; j < cols; j++) {
        const group = online.slice(Math.floor((j * n) / cols), Math.floor(((j + 1) * n) / cols));
        if (group.length === 0) continue;
        points.push({
          x: x0 + j + 0.5,
          length: group.reduce((s, m) => s + m.d.length, 0) / group.length,
          executors: group.map(m => m.name),
          overloaded: group.some(m => m.d.overloaded),
        });
      }
    }
  }
  return { x0, x1, points, offline };
}
