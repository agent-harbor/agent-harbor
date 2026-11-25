/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet CPU over time (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU
 * over time): per sample, the average, highest and lowest CPU load across
 * the online executors, and how many are online, in all and overloaded. The
 * strip's cpu tile draws the three as a time series against the ideal (the
 * operator, 2026-11-25: "Let's make it a time-series like the other
 * indicators. We'll draw 3 lines: average CPU load across hosts, highest CPU
 * load across the online executors and lowest CPU load across the online
 * executors").
 *
 * An executor's **load** is its CPU demand (`cpuDemand`): the busy share of
 * its cores plus the demand they could not serve (PSI `cpu some`, else load
 * per core beyond 1, or steal), so an overloaded machine reads above 100 %.
 * The average is per machine (each machine weighs the same, as in the
 * profile): the question is how the machines fare, not how busy the cores
 * are in sum.
 *
 * Pure.
 */

import type { SeriesPoint } from '../charts/series-geometry.js';
import { CPU_TARGET, cpuDemand, type ExecutorCpu } from './cpu-profile.js';

/** One sample of the fleet's CPU: loads as shares of the cores (1 = all busy). */
export interface CpuStat {
  t: number;
  online: number;
  total: number;
  /** The mean load of the online executors; `null` with none online. */
  mean: number | null;
  min: number | null;
  max: number | null;
  /** Online executors overloaded at this sample. */
  overloaded: number;
}

/** The fleet's CPU at `t` from each executor's latest sample. */
export function cpuStat(
  executors: readonly ExecutorCpu[],
  t: number,
  target = CPU_TARGET,
): CpuStat {
  let sum = 0;
  let min = Infinity;
  let max = -Infinity;
  let online = 0;
  let overloaded = 0;
  for (const e of executors) {
    if (!e.online) continue;
    const d = cpuDemand(e, target);
    online++;
    sum += d.demand;
    if (d.demand < min) min = d.demand;
    if (d.demand > max) max = d.demand;
    if (d.overloaded) overloaded++;
  }
  return {
    t,
    online,
    total: executors.length,
    mean: online > 0 ? sum / online : null,
    min: online > 0 ? min : null,
    max: online > 0 ? max : null,
    overloaded,
  };
}

/**
 * Adds `next` to the samples of the window ending at `next`'s time: one
 * sample per time (a later read of the same time replaces it), in time
 * order, none older than `windowMs`.
 */
export function addCpuStats(
  stats: readonly CpuStat[],
  next: readonly CpuStat[],
  windowMs: number,
): CpuStat[] {
  const byTime = new Map<number, CpuStat>();
  for (const s of stats) byTime.set(s.t, s);
  for (const s of next) byTime.set(s.t, s);
  const all = [...byTime.values()].sort((a, b) => a.t - b.t);
  const end = all[all.length - 1]?.t ?? 0;
  return all.filter(s => s.t >= end - windowMs);
}

/**
 * One of the three loads as a series. A stretch with no sample for longer
 * than `maxGapMs` (the page was closed, the read failed) is a gap in the
 * line, never a bridged segment; so is a sample with no executor online.
 */
export function cpuStatSeries(
  stats: readonly CpuStat[],
  key: 'mean' | 'min' | 'max',
  maxGapMs: number,
): SeriesPoint[] {
  const out: SeriesPoint[] = [];
  let prev: number | null = null;
  for (const s of stats) {
    if (prev !== null && s.t - prev > maxGapMs) out.push({ t: prev + 1, v: null });
    out.push({ t: s.t, v: s[key] });
    prev = s.t;
  }
  return out;
}

/** "62%": a load as a whole percent of the cores. */
export function fmtLoad(load: number): string {
  return `${Math.round(load * 100)}%`;
}
