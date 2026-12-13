/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The evidence `away-capacity-unused` (specs/Fleet-Balance/Away-Hours.md §
 * The evidence): over the span, in the operator's away hours, the compute
 * and inference the fleet could have used but did not. The hub computes it;
 * the presentations and the stand-ins use this to render and simulate it.
 *
 * Per balance sample in an away hour: `U_C = min(S, P − W)`, the sample's
 * measured spare compute (`spare_compute`, Σ `spare_sessions` of
 * Balance-Model.md § Compute supply: the executors' measured CPU, not
 * session slots; the operator, 2026-11-26: "we measure CPU usage on
 * executors, not session slots"), `U_I = max(0, I − W)` (quota no working
 * session burned: `W` counts working sessions only), `U = min(U_C, U_I)`,
 * each times the sample's step, summed in session-hours. While the workspace's acquisition of inference is open
 * (Inference-Remedies.md § Acquisition open or capped), nothing is reserved
 * and `I_away = I` (Away-Hours.md, amended 2026-11-25): a balance sample's
 * `I` is exact. While capped, the hub's `I_away` reserves the quota the
 * operator's own hours will need; `I` stands in for it here.
 *
 * **Capped at the observed peak** (the operator, 2026-11-25: "Cap + per
 * night"): `C` and `I_away` count at most the most sessions the fleet
 * actually ran at once over the span (`peak_sessions`, the highest
 * `running` of any sample), and the spare at most what that peak leaves
 * beside the sessions working, so a supply the fleet has never used is not
 * reported as unused. The remedy's line gives the figure **per night** (an away
 * window): "about 60 session-hours a night".
 *
 * Pure.
 */

import { format, t } from '../../l10n';
import type { AwayWaste, BalanceSample, InferenceAcquisition, OperatorAttention } from './model.js';
import { fmtCount } from './operator-numbers.js';

/** `fleet.balance.away.min-unused`: session-hours per 7 days, scaled to the span. */
export const AWAY_MIN_UNUSED_PER_WEEK = 10;
/** `fleet.balance.away.raise-share`: the unused share that raises the evidence. */
export const AWAY_RAISE_SHARE = 0.5;
/** `fleet.balance.operator.min-observed-hours`: present hours that make presence known. */
export const AWAY_MIN_PRESENT_HOURS = 10;
/** `fleet.balance.away.min-away-hours`: away hours per 7 days, scaled to the span. */
export const AWAY_MIN_AWAY_HOURS_PER_WEEK = 14;

/** The step starts (ms) of the hours with no active second in any surface: the operator away. */
export function awayHours(att: OperatorAttention): Set<number> {
  const out = new Set<number>();
  for (const s of att.steps)
    if (s.surfaces.reduce((n, x) => n + x.active_seconds, 0) === 0) out.add(s.t);
  return out;
}

type Triple = { compute: number; inference: number; combined: number };

/** The evidence's quantities over the span (Away-Hours.md § Over the span). */
export interface AwayEvidence {
  away_hours: number;
  present_hours: number;
  /** The most sessions the fleet ran at once over the span: the cap on `C` and `I_away`. */
  peak_sessions: number;
  /** The away windows (runs of away hours) in the span: the nights the line divides by. */
  away_nights: number;
  capacity: Triple;
  unused: Triple;
  share: Triple;
  /** Whether more inference can be bought; while capped, with the reason. */
  inference_acquisition: InferenceAcquisition;
  /**
   * The session-hours the operator's present hours would lack over the
   * coming week if the away work used `unused.inference` (Away-Hours.md,
   * amended 2026-11-25); `null` without a weekly quota to compare with.
   * Above zero while acquisition is open, the request to the manager asks it
   * to weigh recommending another subscription.
   */
  inference_shortfall: number | null;
}

/** What `awayCapacityUnused` needs beyond the samples. */
export interface AwayOptions {
  /** Defaults to open (a server before 2026-11-25 does not report it). */
  acquisition?: InferenceAcquisition | undefined;
  /**
   * The quota the weekly windows allow, in session-hours per 7 days; the
   * shortfall is the present hours' work plus the away work beyond it.
   */
  weeklyQuota?: number;
}

export function awayCapacityUnused(
  samples: readonly BalanceSample[],
  away: ReadonlySet<number>,
  stepSeconds: number,
  presentHours: number,
  options: AwayOptions = {},
): AwayEvidence {
  const hour = 3_600_000;
  const h = stepSeconds / 3600;
  const capacity: Triple = { compute: 0, inference: 0, combined: 0 };
  const unused: Triple = { compute: 0, inference: 0, combined: 0 };
  let awayH = 0;
  let spanH = 0;
  // The work of the present hours, in session-hours of quota burned.
  let presentWork = 0;
  // The fleet's observed peak concurrency caps what counts as capacity.
  const peak = samples.reduce((m, s) => Math.max(m, s.running), 0);
  // Each run of away hours is a night (an away window).
  const nights = new Set<number>();
  let lastAway: number | null = null;
  for (const s of samples) {
    const k = Math.floor(s.t / hour) * hour;
    if (!away.has(k)) continue;
    if (lastAway === null || k - lastAway > hour) nights.add(k);
    lastAway = k;
  }
  for (const s of samples) {
    spanH += h;
    if (!away.has(Math.floor(s.t / hour) * hour)) {
      presentWork += Math.max(0, s.running - s.waiting_on_operator) * h;
      continue;
    }
    awayH += h;
    const w = Math.max(0, s.running - s.waiting_on_operator);
    const c = Math.min(s.compute, peak);
    const i = Math.min(s.inference, peak);
    const uc = Math.min(Math.max(0, s.spare_compute), Math.max(0, peak - w));
    const ui = Math.max(0, i - w);
    capacity.compute += c * h;
    capacity.inference += i * h;
    capacity.combined += Math.min(c, i) * h;
    unused.compute += uc * h;
    unused.inference += ui * h;
    unused.combined += Math.min(uc, ui) * h;
  }
  const share = (k: keyof Triple) => (capacity[k] > 0 ? unused[k] / capacity[k] : 0);
  const quota =
    options.weeklyQuota !== undefined && spanH > 0 ? (options.weeklyQuota * spanH) / 168 : null;
  return {
    inference_acquisition: options.acquisition ?? { acquisition: 'open', reason: null },
    inference_shortfall:
      quota === null ? null : Math.max(0, presentWork + unused.inference - quota),
    away_hours: awayH,
    present_hours: presentHours,
    peak_sessions: peak,
    away_nights: nights.size,
    capacity,
    unused,
    share: {
      compute: share('compute'),
      inference: share('inference'),
      combined: share('combined'),
    },
  };
}

/** Whether a resource's unused share raises the evidence: enough unused, and mostly unused. */
function raises(e: AwayEvidence, r: 'compute' | 'inference', weeks: number): boolean {
  return e.unused[r] >= AWAY_MIN_UNUSED_PER_WEEK * weeks && e.share[r] >= AWAY_RAISE_SHARE;
}

/** Whether the evidence holds (Away-Hours.md § Raised and cleared): presence known, and compute or inference mostly unused. */
export function awayEvidenceHolds(e: AwayEvidence, spanMs: number): boolean {
  const weeks = spanMs / (7 * 86_400_000);
  if (e.present_hours < AWAY_MIN_PRESENT_HOURS) return false;
  if (e.away_hours < AWAY_MIN_AWAY_HOURS_PER_WEEK * weeks) return false;
  return raises(e, 'compute', weeks) || raises(e, 'inference', weeks);
}

/**
 * What the away hours waste (Away-Hours.md § Going to waste): while the
 * evidence holds, each resource whose unused share raised it, per night; `null`
 * while it does not hold. The operator, 2026-11-26: "what truly was wasted
 * was the CPU capacity for example. The things that triggered the
 * suggestion of the remedy in the first place."
 */
export function awayWaste(e: AwayEvidence, spanMs: number): AwayWaste | null {
  if (!awayEvidenceHolds(e, spanMs)) return null;
  const weeks = spanMs / (7 * 86_400_000);
  const nights = Math.max(1, e.away_nights);
  const perNight = (r: 'compute' | 'inference') =>
    raises(e, r, weeks) ? e.unused[r] / nights : null;
  return {
    away_nights: e.away_nights,
    compute: perNight('compute'),
    inference: perNight('inference'),
  };
}

/** A per-night figure rounded for "about": whole under 10, else to the nearest 5. */
function aboutRounded(n: number): number {
  return n < 10 ? Math.max(1, Math.round(n)) : Math.round(n / 5) * 5;
}

/**
 * A per-night figure, "about"-rounded: whole under 10, else to the nearest 5.
 * English, as the hub writes it in the remedy's summary ({@link awaySummary});
 * a WebUI label uses {@link sessionHoursPerNightLabel}.
 */
export function aboutSessionHours(n: number): string {
  return `about ${fmtCount(aboutRounded(n))}`;
}

/** "about 60 session-hours a night" in the current locale: a per-night figure as the WebUI shows it. */
export function sessionHoursPerNightLabel(n: number): string {
  const hours = fmtCount(aboutRounded(n));
  return format(
    t({
      comment: 'hours: a rounded number of session-hours (12, 1.2k)',
    })`about ${hours} session-hours a night`,
  );
}

/**
 * The remedy's summary line (Away-Hours.md § The remedy): "<outcome> by
 * <action>", with the work it could add in parentheses, like the other
 * remedies' "(about 6 more sessions)", so it keeps one line: the combined
 * figure per night ("(about 60 session-hours a night)"): the span's figure
 * over its away windows (the operator, 2026-11-25: "Cap + per night"). When
 * the combined figure is under the minimum, no figure: what each resource
 * lost is the Going to waste list's (amended 2026-11-26).
 *
 * The hub writes this line; the WebUI's stand-ins simulate it here, so it
 * stays English like every other server-produced text.
 */
export function awaySummary(e: AwayEvidence, spanMs: number): string {
  const min = AWAY_MIN_UNUSED_PER_WEEK * (spanMs / (7 * 86_400_000));
  const nights = Math.max(1, e.away_nights);
  const action = "Use the hours you're away by asking the manager to plan for them";
  return e.unused.combined >= min
    ? `${action} (${aboutSessionHours(e.unused.combined / nights)} session-hours a night)`
    : action;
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
