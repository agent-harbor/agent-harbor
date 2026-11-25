/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sparkline -- a word-sized time series (specs/Fleet-Balance/Fleet-Summary.md
 * § Charts): one 1.5 px line (or a step line for counts) in the current text
 * colour, an optional faint area under it, an optional thin reference line (solid for an ideal, dashed for a target), further series on the same scale
 * (a target), and a 3 px dot on the latest sample. Gaps (`null` samples) break
 * the line. It stretches to its box (`preserveAspectRatio="none"` with
 * non-scaling strokes), so the caller sizes it with classes.
 *
 * An `img` whose accessible name is `label`: a sparkline is never the only
 * carrier of its numbers (the strip prints the latest value beside it and the
 * dialog's plots have a table).
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  crispPosition,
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
  /**
   * A reference value (a target), drawn as a solid thin line at a fixed
   * scale: the domain reaches 1.5 × the reference, so the target sits at
   * two thirds of the height and a rate above or below it reads at a glance.
   */
  reference?: number | null;
  /**
   * Draw the reference dashed: a target (the burn's), as against an ideal
   * (the CPU's 75 %), which stays solid, so the two rules never look alike.
   */
  referenceDashed?: boolean;
  /**
   * Draw the reference at half its strength: small multiples, about 16 px
   * of plot, where a series a few percent off the rule would otherwise merge
   * with it into one grey line. The rule stays under the series.
   */
  referenceFaint?: boolean;
  /**
   * The scale's top at least this: small multiples pass one top so every
   * row is drawn on the same scale (a load of 172 % next to one of 64 %).
   */
  top?: number;
  /**
   * Further series drawn on the same scale (the waiting sessions beside the
   * working ones), each in its own colour class; dashed when `dashed`.
   */
  extra?: ReadonlyArray<{
    points: readonly SeriesPoint[];
    class: string;
    dashed?: boolean;
    testId?: string;
  }>;
  /** A step line (counts that hold until the next sample). */
  step?: boolean;
  /** A monotone cubic curve (a rate): through every sample, never overshooting. */
  smooth?: boolean;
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
  const allPoints = createMemo(() => [
    ...props.points,
    ...(props.extra ?? []).flatMap(e => e.points),
  ]);
  const rawDomain = () => {
    const ref = props.reference ?? 0;
    const base = valueDomain(
      allPoints(),
      Math.max(ref > 0 ? (ref * 1.5) / 1.1 : 0, (props.top ?? 0) / 1.1),
    );
    if (!props.fit) return base;
    const values = allPoints().flatMap(p => (p.v === null ? [] : [p.v]));
    if (values.length === 0) return base;
    const lo = Math.min(...values);
    const hi = Math.max(...values);
    const pad = Math.max(1, (hi - lo) * 0.15);
    return { min: Math.max(0, lo - pad), max: hi + pad };
  };
  // The scale with hysteresis (Fleet-Summary.md § Updates in real time): it
  // grows at once when the data outgrows it and shrinks only when the data
  // has fallen well inside it, so a live plot's scale does not flicker.
  type Domain = { min: number; max: number };
  const domain = createMemo((prev: Domain | undefined): Domain => {
    const next = rawDomain();
    if (!prev) return next;
    const span = prev.max - prev.min || 1;
    const max = next.max > prev.max || next.max < prev.min + span * 0.7 ? next.max : prev.max;
    const min = next.min < prev.min || next.min > prev.min + span * 0.3 ? next.min : prev.min;
    return min === prev.min && max === prev.max ? prev : { min, max };
  }, undefined);
  // Inset 1.5 units top and bottom so the stroke and the dot are not clipped.
  const box = { width: W, height: H - 3 };
  const curve = () => ({ step: !!props.step, smooth: !!props.smooth });
  const line = createMemo(() => seriesPath(props.points, box, span(), domain(), curve()));
  const fill = createMemo(() =>
    props.area ? seriesAreaPath(props.points, box, span(), domain(), curve()) : '',
  );
  // The box stretches (preserveAspectRatio="none"), so a user unit is not a
  // pixel: the reference rule is placed on whole device pixels from the
  // rendered height (Fleet-Summary.md § Charts → Rendering).
  let svg: SVGSVGElement | undefined;
  // Its rendered height and the fraction of a pixel its top sits at: a rule
  // is snapped where it lands on the screen, not within the drawing.
  const [rendered, setRendered] = createSignal({ height: 0, top: 0 });
  onMount(() => {
    if (!svg || typeof ResizeObserver === 'undefined') return;
    const measure = () => {
      const r = svg?.getBoundingClientRect();
      if (r) setRendered({ height: r.height, top: r.top - Math.floor(r.top) });
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(svg);
    onCleanup(() => observer.disconnect());
  });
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
    const y = box.height - ((ref - d.min) / (d.max - d.min || 1)) * box.height + 1.5;
    const { height: px, top } = rendered();
    return px > 0 ? (crispPosition(top + (y * px) / H) - top) * (H / px) : y;
  });
  return (
    <svg
      ref={svg}
      role="img"
      aria-label={props.label}
      viewBox={`0 0 ${W} ${H}`}
      preserveAspectRatio="none"
      class={props.class}
      data-testid={props.testId}
      data-points={props.points.length}
      data-max={domain().max.toFixed(2)}
    >
      <title>{props.label}</title>
      <Show when={refY() !== null}>
        <line
          x1="0"
          x2={W}
          y1={refY()!}
          y2={refY()!}
          stroke="var(--text-secondary)"
          stroke-opacity={props.referenceFaint ? '0.35' : '0.75'}
          stroke-width="1"
          stroke-dasharray={props.referenceDashed ? '3 2' : undefined}
          vector-effect="non-scaling-stroke"
          data-testid={props.testId ? `${props.testId}-reference` : undefined}
        />
      </Show>
      <g transform="translate(0 1.5)">
        <For each={props.extra ?? []}>
          {e => (
            <path
              d={seriesPath(e.points, box, span(), domain(), { step: !!props.step })}
              class={e.class}
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-dasharray={e.dashed ? '3 2' : undefined}
              stroke-linejoin="round"
              stroke-linecap="round"
              vector-effect="non-scaling-stroke"
              data-testid={e.testId}
            />
          )}
        </For>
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
