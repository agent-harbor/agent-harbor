/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The away-hours evidence (the operator, 2026-11-25: "set up activities
 * while you are away"): in the hours the operator was not active, the
 * sessions the accounts and the machines could have sustained but did not
 * run. TODO(ux-away-policy): the remedy built on it, its threshold and its
 * names are defined on that branch; align with it when it lands.
 *
 * Pure.
 */

import type { BalanceSample, OperatorAttention } from './model.js';

/** Below this many unused session-hours a week, away hours are not worth a remedy. */
export const AWAY_MIN_SESSION_HOURS_PER_WEEK = 10;

/** The step starts (ms) of the hours with no active second in any surface: the operator away. */
export function awayHours(att: OperatorAttention): Set<number> {
  const out = new Set<number>();
  for (const s of att.steps)
    if (s.surfaces.reduce((n, x) => n + x.active_seconds, 0) === 0) out.add(s.t);
  return out;
}

export interface AwayWaste {
  /** Session-hours the accounts and the machines together could have run, unused, while away. */
  sessionHours: number;
  /** The same per capacity: what each alone left unused. */
  inference: number;
  compute: number;
  /** Hours the operator was away over the samples. */
  hours: number;
}

/**
 * The capacity unused while the operator was away: for each balance sample
 * in an away hour, `min(inference, compute) − running` sessions (what the
 * other capacities allowed beyond what ran), times the sample's step.
 */
export function awayWaste(
  samples: readonly BalanceSample[],
  away: ReadonlySet<number>,
  stepSeconds: number,
): AwayWaste {
  const hour = 3_600_000;
  const out: AwayWaste = { sessionHours: 0, inference: 0, compute: 0, hours: 0 };
  const h = stepSeconds / 3600;
  for (const s of samples) {
    if (!away.has(Math.floor(s.t / hour) * hour)) continue;
    out.hours += h;
    out.sessionHours += Math.max(0, Math.min(s.inference, s.compute) - s.running) * h;
    out.inference += Math.max(0, s.inference - s.running) * h;
    out.compute += Math.max(0, s.compute - s.running) * h;
  }
  return out;
}

/**
 * The operator's typical away window: the hours of the day (UTC) away on
 * most days, as the longest run around the clock; `null` with no such hour
 * or when away all day.
 */
export function typicalAwayWindow(att: OperatorAttention): { from: number; to: number } | null {
  const away = awayHours(att);
  const days = new Map<number, { away: number; all: number }>();
  for (const s of att.steps) {
    const h = new Date(s.t).getUTCHours();
    const d = days.get(h) ?? { away: 0, all: 0 };
    d.all++;
    if (away.has(s.t)) d.away++;
    days.set(h, d);
  }
  const usually = Array.from({ length: 24 }, (_, h) => {
    const d = days.get(h);
    return !!d && d.away / d.all > 0.5;
  });
  if (usually.every(Boolean) || !usually.some(Boolean)) return null;
  let best = { from: 0, len: 0 };
  for (let start = 0; start < 24; start++) {
    if (!usually[start] || usually[(start + 23) % 24]) continue;
    let len = 0;
    while (len < 24 && usually[(start + len) % 24]) len++;
    if (len > best.len) best = { from: start, len };
  }
  return { from: best.from, to: (best.from + best.len) % 24 };
}

/** "22:00–07:00". */
export function fmtWindow(w: { from: number; to: number }): string {
  const hh = (h: number) => `${String(h).padStart(2, '0')}:00`;
  return `${hh(w.from)}–${hh(w.to)}`;
}
