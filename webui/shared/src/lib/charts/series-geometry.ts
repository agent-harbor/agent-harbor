/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The geometry of the WebUI's small SVG time-series charts (the fleet pulse
 * strip's sparklines and the fleet dialog's plots,
 * specs/Fleet-Balance/Fleet-Summary.md § Charts): scaling a series into a
 * box, drawing it as line segments that break at gaps (a `null` sample is a
 * gap, never a zero), the nearest sample to a pointer, and round axis ticks.
 *
 * Pure functions, no DOM.
 */

/** One sample of a series: a time (ms since the epoch) and a value, `null` for a gap. */
export interface SeriesPoint {
  t: number;
  v: number | null;
}

/** The value range a chart draws: from `min` (usually 0) to `max`. */
export interface ValueDomain {
  min: number;
  max: number;
}

/** The largest finite value of the series, or 0. */
export function seriesMax(points: readonly SeriesPoint[]): number {
  let top = 0;
  for (const p of points) if (p.v !== null && Number.isFinite(p.v) && p.v > top) top = p.v;
  return top;
}

/**
 * The domain a chart draws its series on: from 0 to the larger of the
 * series' maximum and `floor` (a target line, a capacity), lifted by 10 % so a
 * line at the top is not clipped. An all-zero series keeps a domain of 1, so
 * it draws as a flat line at the bottom rather than as nothing.
 */
export function valueDomain(points: readonly SeriesPoint[], floor = 0): ValueDomain {
  const top = Math.max(seriesMax(points), floor);
  return { min: 0, max: top > 0 ? top * 1.1 : 1 };
}

type Box = { width: number; height: number };
type Span = { from: number; to: number };

/** The stretches of consecutive non-gap samples, in box coordinates. */
function stretches(
  points: readonly SeriesPoint[],
  box: Box,
  span: Span,
  domain: ValueDomain,
): Array<Array<[number, number]>> {
  const duration = span.to - span.from;
  const range = domain.max - domain.min || 1;
  const x = (t: number) =>
    duration > 0 ? ((t - span.from) / duration) * box.width : box.width / 2;
  const y = (v: number) =>
    box.height -
    ((Math.min(Math.max(v, domain.min), domain.max) - domain.min) / range) * box.height;
  const runs: Array<Array<[number, number]>> = [];
  let run: Array<[number, number]> = [];
  for (const p of points) {
    if (p.v === null || !Number.isFinite(p.v)) {
      if (run.length > 0) runs.push(run);
      run = [];
      continue;
    }
    run.push([x(p.t), y(p.v)]);
  }
  if (run.length > 0) runs.push(run);
  return runs;
}

/**
 * A smooth stretch through `run` by monotone cubic interpolation
 * (Fritsch–Carlson): it passes through every sample and never overshoots
 * between two of them, so a rate never appears to dip below 0 or above a
 * peak it did not reach. Its first `M` is left to the caller.
 */
function monotoneSegments(run: ReadonlyArray<[number, number]>): string {
  const n = run.length;
  const d: number[] = [];
  for (let i = 0; i < n - 1; i++) {
    const dx = run[i + 1]![0] - run[i]![0];
    d.push(dx === 0 ? 0 : (run[i + 1]![1] - run[i]![1]) / dx);
  }
  const m: number[] = [d[0]!];
  for (let i = 1; i < n - 1; i++) m.push(d[i - 1]! * d[i]! <= 0 ? 0 : (d[i - 1]! + d[i]!) / 2);
  m.push(d[n - 2]!);
  for (let i = 0; i < n - 1; i++) {
    if (d[i] === 0) {
      m[i] = 0;
      m[i + 1] = 0;
      continue;
    }
    const a = m[i]! / d[i]!;
    const b = m[i + 1]! / d[i]!;
    const h = a * a + b * b;
    if (h > 9) {
      const t = 3 / Math.sqrt(h);
      m[i] = t * a * d[i]!;
      m[i + 1] = t * b * d[i]!;
    }
  }
  let out = '';
  for (let i = 0; i < n - 1; i++) {
    const [x0, y0] = run[i]!;
    const [x1, y1] = run[i + 1]!;
    const h = (x1 - x0) / 3;
    out += `C${fmt(x0 + h)},${fmt(y0 + m[i]! * h)} ${fmt(x1 - h)},${fmt(y1 - m[i + 1]! * h)} ${fmt(x1)},${fmt(y1)}`;
  }
  return out;
}

/** A stretch of box points as a path: a monotone curve with three or more, else straight. */
export function smoothRunPath(run: ReadonlyArray<[number, number]>): string {
  if (run.length === 0) return '';
  const start = `M${fmt(run[0]![0])},${fmt(run[0]![1])}`;
  if (run.length === 1) return `${start}h0.01`;
  if (run.length === 2) return `${start}L${fmt(run[1]![0])},${fmt(run[1]![1])}`;
  return start + monotoneSegments(run);
}

/**
 * Where to draw a horizontal or vertical rule of `strokeWidth` CSS px whose
 * intended centre is `pos` (CSS px from the drawing's origin) so it covers
 * whole device pixels: at a device-pixel ratio of 1 a 1 px rule sits on a
 * half pixel (10.5), at 2 on any half CSS pixel. Without it, a 1 px rule
 * between two device rows is drawn as two half-strength rows (a grey blur).
 */
export function crispPosition(pos: number, strokeWidth = 1, dpr = devicePixelRatioNow()): number {
  const half = (strokeWidth * dpr) / 2;
  return (Math.round(pos * dpr - half) + half) / dpr;
}

/** The current device-pixel ratio, 1 where there is no window (tests, SSR). */
export function devicePixelRatioNow(): number {
  return typeof window !== 'undefined' && window.devicePixelRatio > 0 ? window.devicePixelRatio : 1;
}

/** One stretch as `M…L…` (or `M…H…V…` for a step line); one sample is a short tick. */
function runPath(
  run: Array<[number, number]>,
  width: number,
  step: boolean,
  smooth = false,
): string {
  if (run.length === 1) {
    const [px, py] = run[0]!;
    return `M${fmt(Math.max(0, px - 1.5))},${fmt(py)}L${fmt(Math.min(width, px + 1.5))},${fmt(py)}`;
  }
  let d = `M${fmt(run[0]![0])},${fmt(run[0]![1])}`;
  if (smooth && !step && run.length > 2) return d + monotoneSegments(run);
  for (let i = 1; i < run.length; i++) {
    const [px, py] = run[i]!;
    d += step ? `H${fmt(px)}V${fmt(py)}` : `L${fmt(px)},${fmt(py)}`;
  }
  return d;
}

/**
 * The SVG path (`d`) of a series in a `width` x `height` box over the time
 * span `[from, to]` and the value domain: one run per stretch of consecutive
 * samples, broken where a sample is `null`. `step` draws a step line (a count
 * that holds until the next sample), `smooth` a monotone cubic curve (a
 * rate), else straight segments. A stretch of one
 * sample is a short horizontal tick so it stays visible.
 */
export function seriesPath(
  points: readonly SeriesPoint[],
  box: Box,
  span: Span,
  domain: ValueDomain,
  opts: { step?: boolean; smooth?: boolean } = {},
): string {
  return stretches(points, box, span, domain)
    .map(run => runPath(run, box.width, opts.step ?? false, opts.smooth ?? false))
    .join('');
}

/**
 * The closed area under a series (a filled area chart), one sub-path per
 * stretch, down to the baseline. Empty when the series has no values.
 */
export function seriesAreaPath(
  points: readonly SeriesPoint[],
  box: Box,
  span: Span,
  domain: ValueDomain,
  opts: { step?: boolean; smooth?: boolean } = {},
): string {
  return stretches(points, box, span, domain)
    .filter(run => run.length > 1)
    .map(run => {
      const line = runPath(run, box.width, opts.step ?? false, opts.smooth ?? false);
      return `M${fmt(run[0]![0])},${fmt(box.height)}L${line.slice(1)}V${fmt(box.height)}Z`;
    })
    .join('');
}

/** The index of the sample nearest in time to `t`, or -1 for an empty series. */
export function nearestIndex(points: readonly SeriesPoint[], t: number): number {
  if (points.length === 0) return -1;
  let lo = 0;
  let hi = points.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (points[mid]!.t < t) lo = mid + 1;
    else hi = mid;
  }
  if (lo > 0 && Math.abs(points[lo - 1]!.t - t) <= Math.abs(points[lo]!.t - t)) return lo - 1;
  return lo;
}

/**
 * Up to `count` round tick values from 0 to `max` (1, 2 or 5 times a power of
 * ten apart, or the smallest of the caller's `steps` that keeps to `count`),
 * the axis labels of a plot.
 */
export function niceTicks(max: number, count = 3, steps?: readonly number[]): number[] {
  if (!(max > 0)) return [0];
  const raw = max / Math.max(1, count);
  const power = 10 ** Math.floor(Math.log10(raw));
  // The caller's steps (a duration's 15 m, 30 m, 1 h, 2 h) when given, else 1, 2, 5 × 10^n.
  const unit =
    (steps ?? [1, 2, 5, 10].map(m => m * power)).find(step => step >= raw) ??
    (steps ? steps[steps.length - 1]! * Math.ceil(raw / steps[steps.length - 1]!) : raw);
  const ticks: number[] = [];
  for (let v = 0; v <= max + unit * 1e-9; v += unit) ticks.push(Number(v.toPrecision(12)));
  return ticks;
}

/** Intervals (`[start, end)`, in ms) during which `pred` holds over consecutive samples. */
export function spansWhere(
  points: readonly SeriesPoint[],
  pred: (v: number) => boolean,
): Array<{ from: number; to: number }> {
  const spans: Array<{ from: number; to: number }> = [];
  let start: number | null = null;
  for (let i = 0; i < points.length; i++) {
    const p = points[i]!;
    const on = p.v !== null && pred(p.v);
    if (on && start === null) start = p.t;
    if (!on && start !== null) {
      spans.push({ from: start, to: p.t });
      start = null;
    }
  }
  if (start !== null) spans.push({ from: start, to: points[points.length - 1]!.t });
  return spans;
}

function fmt(n: number): string {
  return Number.isInteger(n) ? String(n) : n.toFixed(1);
}
