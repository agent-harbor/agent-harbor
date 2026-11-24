/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sparkline -- a word-sized time series (specs/Fleet-Balance/Fleet-Summary.md
 * § Charts): one 1.5 px line (or a step line for counts) in the current text
 * colour, an optional faint area under it, an optional dashed reference line
 * (a target), and a 3 px dot on the latest sample. Gaps (`null` samples) break
 * the line. It stretches to its box (`preserveAspectRatio="none"` with
 * non-scaling strokes), so the caller sizes it with classes.
 *
 * An `img` whose accessible name is `label`: a sparkline is never the only
 * carrier of its numbers (the strip prints the latest value beside it and the
 * dialog's plots have a table).
 */

import { Show, createMemo, type JSX } from 'solid-js';

import {
  seriesAreaPath,
  seriesPath,
  valueDomain,
  type SeriesPoint,
} from '../../lib/charts/series-geometry.js';

/** The drawing box; the SVG scales it to whatever size its classes give it. */
const W = 100;
const H = 24;

export interface SparklineProps {
  points: readonly SeriesPoint[];
  /** The time span drawn; the first to the last sample when absent. */
  span?: { from: number; to: number };
  /** A reference value drawn as a dashed line (a target), also lifting the domain. */
  reference?: number | null;
  /** A step line (counts that hold until the next sample). */
  step?: boolean;
  /** A faint fill under the line. */
  area?: boolean;
  /**
   * Scale to the series' own range instead of from 0, so a count that moves
   * between 12 and 16 is not a flat line in a word-sized box. Not with a
   * `reference` (a target is read against 0).
   */
  fit?: boolean;
  /** The accessible name: what it shows and its latest value. */
  label: string;
  /** Classes of the SVG (size and the `text-*` colour of the line). */
  class?: string;
  testId?: string;
}

export function Sparkline(props: SparklineProps): JSX.Element {
  const span = createMemo(() => {
    if (props.span) return props.span;
    const first = props.points[0]?.t ?? 0;
    const last = props.points[props.points.length - 1]?.t ?? first;
    return { from: first, to: last };
  });
  const domain = createMemo(() => {
    const base = valueDomain(props.points, props.reference ?? 0);
    if (!props.fit) return base;
    const values = props.points.flatMap(p => (p.v === null ? [] : [p.v]));
    if (values.length === 0) return base;
    const lo = Math.min(...values);
    const hi = Math.max(...values);
    const pad = Math.max(1, (hi - lo) * 0.15);
    return { min: Math.max(0, lo - pad), max: hi + pad };
  });
  // Inset 1.5 units top and bottom so the stroke and the dot are not clipped.
  const box = { width: W, height: H - 3 };
  const line = createMemo(() =>
    seriesPath(props.points, box, span(), domain(), { step: !!props.step }),
  );
  const fill = createMemo(() =>
    props.area ? seriesAreaPath(props.points, box, span(), domain(), { step: !!props.step }) : '',
  );
  const last = createMemo(() => {
    for (let i = props.points.length - 1; i >= 0; i--) {
      const p = props.points[i]!;
      if (p.v !== null) {
        const d = domain();
        const s = span();
        const x = s.to > s.from ? ((p.t - s.from) / (s.to - s.from)) * W : W / 2;
        const y = box.height - ((p.v - d.min) / (d.max - d.min || 1)) * box.height;
        return { x, y: y + 1.5 };
      }
    }
    return null;
  });
  const refY = createMemo(() => {
    const ref = props.reference;
    if (ref == null || !(ref > 0)) return null;
    const d = domain();
    return box.height - ((ref - d.min) / (d.max - d.min || 1)) * box.height + 1.5;
  });
  return (
    <svg
      role="img"
      aria-label={props.label}
      viewBox={`0 0 ${W} ${H}`}
      preserveAspectRatio="none"
      class={props.class}
      data-testid={props.testId}
      data-points={props.points.length}
    >
      <title>{props.label}</title>
      <Show when={refY() !== null}>
        <line
          x1="0"
          x2={W}
          y1={refY()!}
          y2={refY()!}
          stroke="var(--text-muted)"
          stroke-width="1"
          stroke-dasharray="2 2"
          vector-effect="non-scaling-stroke"
          data-testid={props.testId ? `${props.testId}-reference` : undefined}
        />
      </Show>
      <g transform="translate(0 1.5)">
        <Show when={fill()}>
          <path d={fill()} fill="currentColor" opacity="0.14" stroke="none" />
        </Show>
        <path
          d={line()}
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linejoin="round"
          stroke-linecap="round"
          vector-effect="non-scaling-stroke"
        />
      </g>
      {/* The latest sample: a dot that stays round however the box stretches
          (an SVG circle would stretch with it), drawn as a zero-length line
          with a round cap. */}
      <Show when={last()}>
        {p => (
          <line
            x1={p().x}
            x2={p().x}
            y1={p().y}
            y2={p().y}
            stroke="currentColor"
            stroke-width="4"
            stroke-linecap="round"
            vector-effect="non-scaling-stroke"
          />
        )}
      </Show>
    </svg>
  );
}
