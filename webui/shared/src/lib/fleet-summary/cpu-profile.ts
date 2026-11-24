/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * profile): one horizontal bar per executor, stacked with no gaps and sorted
 * by CPU demand, the longest at the top; its length the demand over the ideal
 * utilization, so a healthy fleet draws a full rectangle up to the dashed
 * ideal, under-used machines leave it short at the bottom, and overloaded
 * ones reach past it as a colour-coded tip.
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
/** The longest bar drawn, in ideal lengths; longer ones are capped. */
export const MAX_LENGTH = 1.6;

export interface CpuDemand {
  util: number;
  pressure: number;
  /** Where the pressure came from. */
  source: 'psi' | 'load' | 'steal' | 'none';
  demand: number;
  /** Demand over the target: 1 is the ideal length. */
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

/**
 * One row of the profile: a horizontal bar standing for one executor or, with
 * more executors than pixel rows, for a group of them.
 */
export interface ProfileRow {
  /** Top edge and height in px; rows touch, with no gaps. */
  y: number;
  h: number;
  /** Mean demand over the target of its executors (1 = the ideal); 0 for offline rows. */
  length: number;
  /** The executors it stands for, most loaded first. */
  executors: string[];
  /** Any of them overloaded. */
  overloaded: boolean;
  /** Offline executors: drawn empty (the cell's own background, no track). */
  offline: boolean;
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

type Member = { name: string; d: CpuDemand | null };

/** `n` members over the pixel rows `[top, top + rows)`: whole rows each, or groups a row. */
function spread(
  members: readonly Member[],
  top: number,
  rows: number,
  offline: boolean,
): ProfileRow[] {
  const n = members.length;
  if (n === 0 || rows <= 0) return [];
  const out: ProfileRow[] = [];
  if (n <= rows) {
    // Few: each member its own band; bands differ by at most a pixel.
    for (let i = 0; i < n; i++) {
      const y0 = Math.floor((i * rows) / n);
      const y1 = Math.floor(((i + 1) * rows) / n);
      const m = members[i]!;
      out.push({
        y: top + y0,
        h: y1 - y0,
        length: m.d ? m.d.length : 0,
        executors: [m.name],
        overloaded: m.d?.overloaded ?? false,
        offline,
      });
    }
    return out;
  }
  // Many: pixel row j stands for members floor(j·n/rows) .. floor((j+1)·n/rows) − 1,
  // its length their arithmetic mean (each machine weighs the same).
  for (let j = 0; j < rows; j++) {
    const group = members.slice(Math.floor((j * n) / rows), Math.floor(((j + 1) * n) / rows));
    if (group.length === 0) continue;
    out.push({
      y: top + j,
      h: 1,
      length: group.reduce((s, m) => s + (m.d ? m.d.length : 0), 0) / group.length,
      executors: group.map(m => m.name),
      overloaded: group.some(m => m.d?.overloaded === true),
      offline,
    });
  }
  return out;
}

/**
 * The profile's rows in a box `height` px tall (Fleet-Summary.md § Fleet CPU
 * profile → Drawing): the online executors sorted by demand, most loaded at
 * the top (ties by name), then the offline ones at the bottom.
 *
 * - With at most one executor a pixel row, every executor, online or
 *   offline, gets a whole-pixel band (`floor` boundaries, so bands differ by
 *   at most a pixel), with no gaps.
 * - Otherwise the offline share is `round(height × offline / all)` rows, at
 *   least 1 when any is offline and leaving at least 1 when any is online;
 *   the online executors fill the rows above, a pixel row standing for a
 *   group whose length is their mean, overloaded when any of them is, so
 *   averaging never hides an overload.
 */
export function profileRows(
  executors: readonly ExecutorCpu[],
  height: number,
  target = CPU_TARGET,
): ProfileRow[] {
  const rowsPx = Math.max(1, Math.floor(height));
  const online: Member[] = executors
    .filter(e => e.online)
    .map(e => ({ name: e.executor, d: cpuDemand(e, target) }))
    .sort((a, b) => b.d!.length - a.d!.length || a.name.localeCompare(b.name));
  const offline: Member[] = executors
    .filter(e => !e.online)
    .map(e => ({ name: e.executor, d: null }));
  const total = online.length + offline.length;
  if (total === 0) return [];
  if (total <= rowsPx) {
    // One band each across the whole box: online first, then offline.
    const all = spread([...online, ...offline], 0, rowsPx, false);
    return all.map((r, i) => ({ ...r, offline: i >= online.length }));
  }
  let off = offline.length > 0 ? Math.max(1, Math.round((rowsPx * offline.length) / total)) : 0;
  if (online.length > 0) off = Math.min(off, rowsPx - 1);
  const on = rowsPx - off;
  return [...spread(online, 0, on, false), ...spread(offline, on, off, true)];
}
