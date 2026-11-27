/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet dialog's indicators over a longer window
 * (specs/Fleet-Balance/Fleet-Summary.md § The dialog → Indicators): the
 * strip's three series, read over 1 h or 24 h and averaged into buckets so
 * a day draws as 288 points, not 5,760.
 *
 * Pure.
 */

import type { SeriesPoint } from '../charts/series-geometry.js';
import type { CpuStat } from './cpu-series.js';
import type { ActivitySample } from './model.js';

/** The windows the indicators offer. */
export type IndicatorRange = '1h' | '24h';
export const INDICATOR_RANGE_MS: Record<IndicatorRange, number> = {
  '1h': 3_600_000,
  '24h': 86_400_000,
};
/** The bucket of each window: the strip's own 15 s over an hour, 5 min over a day. */
export const INDICATOR_BUCKET_MS: Record<IndicatorRange, number> = {
  '1h': 15_000,
  '24h': 300_000,
};

const mean = (values: number[]) =>
  values.length ? values.reduce((a, b) => a + b, 0) / values.length : null;

/** Activity samples averaged per bucket of `stepMs` (each bucket at its start). */
export function bucketActivity(
  samples: readonly ActivitySample[],
  stepMs: number,
): ActivitySample[] {
  const buckets = new Map<number, ActivitySample[]>();
  for (const s of samples) {
    const k = Math.floor(s.t / stepMs) * stepMs;
    (buckets.get(k) ?? buckets.set(k, []).get(k)!).push(s);
  }
  return [...buckets.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([t, group]) => {
      const waiting = group.flatMap(g => (g.waiting === undefined ? [] : [g.waiting]));
      return {
        t,
        activeAgents: mean(group.map(g => g.activeAgents))!,
        tokensPerSec: mean(group.map(g => g.tokensPerSec))!,
        targetTokensPerSec: group[group.length - 1]!.targetTokensPerSec,
        ...(waiting.length ? { waiting: mean(waiting)! } : {}),
      };
    });
}

/**
 * CPU samples per bucket of `stepMs`: the mean of the averages, the lowest
 * of the lows and the highest of the highs (a spike stays visible), the
 * last counts.
 */
export function bucketCpu(stats: readonly CpuStat[], stepMs: number): CpuStat[] {
  const buckets = new Map<number, CpuStat[]>();
  for (const s of stats) {
    const k = Math.floor(s.t / stepMs) * stepMs;
    (buckets.get(k) ?? buckets.set(k, []).get(k)!).push(s);
  }
  return [...buckets.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([t, group]) => {
      const last = group[group.length - 1]!;
      const means = group.flatMap(g => (g.mean === null ? [] : [g.mean]));
      const mins = group.flatMap(g => (g.min === null ? [] : [g.min]));
      const maxes = group.flatMap(g => (g.max === null ? [] : [g.max]));
      return {
        t,
        online: last.online,
        total: last.total,
        mean: mean(means),
        min: mins.length ? Math.min(...mins) : null,
        max: maxes.length ? Math.max(...maxes) : null,
        overloaded: Math.max(...group.map(g => g.overloaded)),
      };
    });
}

/**
 * A count series for step lines (Fleet-Summary.md § Charts: step lines for
 * counts): the mean of each bucket of `stepMs`, rounded to a whole count, so
 * a session moving between working and waiting within a bucket does not draw
 * two crossing steps per sample. Gaps (`null`) stay gaps.
 */
export function stepSeries(points: readonly SeriesPoint[], stepMs: number): SeriesPoint[] {
  const out: SeriesPoint[] = [];
  let key: number | null = null;
  let sum = 0;
  let n = 0;
  const flush = () => {
    if (key !== null && n > 0) out.push({ t: key, v: Math.round(sum / n) });
    sum = 0;
    n = 0;
  };
  for (const p of points) {
    if (p.v === null) {
      flush();
      key = null;
      out.push({ t: p.t, v: null });
      continue;
    }
    const k = Math.floor(p.t / stepMs) * stepMs;
    if (k !== key) {
      flush();
      key = k;
    }
    sum += p.v;
    n++;
  }
  const lastT = points[points.length - 1]?.t;
  flush();
  // The last step holds to the latest sample, so the line reaches "now".
  const last = out[out.length - 1];
  if (last && last.v !== null && lastT !== undefined && lastT > last.t)
    out.push({ t: lastT, v: last.v });
  return out;
}

/** The server's history, then the page's own samples after its last one. */
export function joinHistory<T extends { t: number }>(
  history: readonly T[],
  live: readonly T[],
): T[] {
  const end = history[history.length - 1]?.t ?? -Infinity;
  return [...history, ...live.filter(s => s.t > end)];
}
