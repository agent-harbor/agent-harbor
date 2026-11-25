/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CpuLoadChart -- the fleet's CPU load over time
 * (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU over time), a
 * word-sized time series like the strip's other two: the average load of the
 * online executors as the 1.5 px line, the highest as a thin light line and
 * the lowest as a thin dashed one (the operator accepted the tile,
 * 2026-11-25; the dash tells the two thin lines apart), each a
 * monotone curve, against the ideal as a thin solid reference line at two thirds of the
 * height (the tok/s target's style). Whatever rises above the ideal is drawn
 * in a vertical gradient from the warning colour at the ideal to the error
 * colour at the top, so overload reads by position and colour together.
 * Loads past the scale's top (1.5 ideals unless the caller passes the
 * window's highest) are capped at the top, or, with `clipAbove`, leave the
 * plot, a row of short upright ticks along the top edge where they do (in
 * the highest line's colour, never the lowest line's dots). Gaps (no sample,
 * or no executor online) break the lines; with no sample at all the plot
 * stays empty, without the ideal. A dot marks the latest average. With
 * `statusColours={false}` (the dialog) every line keeps its own colour and
 * dash above the ideal too, matching its legend.
 *
 * It stretches to its box (`preserveAspectRatio="none"`, non-scaling
 * strokes), so the caller sizes it with classes. An `img` named by `label`.
 */

import {
  For,
  Show,
  createMemo,
  createSignal,
  createUniqueId,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';

import { CPU_TARGET, MAX_LENGTH } from '../../lib/fleet-summary/cpu-profile.js';
import { cpuStatSeries, type CpuStat } from '../../lib/fleet-summary/cpu-series.js';
import {
  crispPosition,
  smoothRunPath,
  type SeriesPoint,
} from '../../lib/charts/series-geometry.js';

const W = 100;
const H = 24;
const INSET = 1.5;

export interface CpuLoadChartProps {
  stats: readonly CpuStat[];
  span: { from: number; to: number };
  /** The ideal load (`fleet.pulse.cpu-target`); the scale's top is 1.5 of it. */
  target?: number;
  /** A longer stretch without a sample is a gap (ms). */
  maxGapMs: number;
  /**
   * The scale's top load; default 1.5 ideals, loads above it capped (the
   * strip's tile). The dialog passes the window's highest load, rounded up,
   * so an overloaded fleet is drawn, not flattened.
   */
  top?: number;
  /**
   * Draw what rises above the ideal from the warning to the error colour
   * (the strip's tile, accepted by the operator). The dialog passes `false`:
   * each line keeps its own colour and dash, the ones its legend shows, and
   * the status is in the value text.
   */
  statusColours?: boolean;
  /**
   * Loads above `top` leave the plot instead of riding its top edge, and a
   * row of short upright ticks along the top shows where the highest load is off the scale
   * (the dialog's tile, scaled to the average and the ideal so they stay
   * readable when one machine is far above them).
   */
  clipAbove?: boolean;
  label: string;
  class?: string;
  testId?: string;
}

type XY = [number, number];

export function CpuLoadChart(props: CpuLoadChartProps): JSX.Element {
  const uid = createUniqueId();
  const target = () => props.target ?? CPU_TARGET;
  const top = () => props.top ?? target() * MAX_LENGTH;
  const inner = H - 2 * INSET;
  const x = (t: number) => {
    const s = props.span;
    return s.to > s.from ? ((t - s.from) / (s.to - s.from)) * W : W / 2;
  };
  const y = (v: number) =>
    INSET + inner - (Math.min(Math.max(v, 0), props.clipAbove ? Infinity : top()) / top()) * inner;
  // The box stretches, so a user unit is not a pixel: the ideal rule is
  // placed on whole device pixels from the rendered height.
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
  const refY = () => {
    const yv = y(target());
    const { height: px, top } = rendered();
    return px > 0 ? (crispPosition(top + (yv * px) / H) - top) * (H / px) : yv;
  };

  /** The stretches of a series, in box coordinates. */
  const runs = (points: readonly SeriesPoint[]): XY[][] => {
    const out: XY[][] = [];
    let run: XY[] = [];
    for (const p of points) {
      if (p.v === null) {
        if (run.length) out.push(run);
        run = [];
      } else run.push([x(p.t), y(p.v)]);
    }
    if (run.length) out.push(run);
    return out;
  };
  /** Each stretch a monotone curve (a load is a rate: no overshoot between samples). */
  const path = (rs: XY[][]) =>
    rs
      .map(r =>
        r.length === 1
          ? `M${(r[0]![0] - 1).toFixed(2)},${r[0]![1].toFixed(2)}h2`
          : smoothRunPath(r),
      )
      .join('');

  const series = createMemo(() => ({
    mean: cpuStatSeries(props.stats, 'mean', props.maxGapMs),
    min: cpuStatSeries(props.stats, 'min', props.maxGapMs),
    max: cpuStatSeries(props.stats, 'max', props.maxGapMs),
  }));
  const meanPath = createMemo(() => path(runs(series().mean)));
  const minPath = createMemo(() => path(runs(series().min)));
  const maxPath = createMemo(() => path(runs(series().max)));
  /** Where the highest load is above the scale (`clipAbove`): its stretches' x ranges. */
  const offScale = createMemo(() => {
    if (!props.clipAbove) return [];
    const out: Array<{ x0: number; x1: number }> = [];
    let start: number | null = null;
    let prev: number | null = null;
    for (const p of series().max) {
      const over = p.v !== null && p.v > top();
      if (over && start === null) start = x(p.t);
      if (!over && start !== null) {
        out.push({ x0: start, x1: prev ?? start });
        start = null;
      }
      prev = x(p.t);
    }
    if (start !== null) out.push({ x0: start, x1: prev ?? start });
    return out;
  });
  const last = createMemo(() => {
    const m = series().mean;
    for (let i = m.length - 1; i >= 0; i--) {
      const p = m[i]!;
      if (p.v !== null) return { x: x(p.t), y: y(p.v), over: p.v > target() };
    }
    return null;
  });

  const below = `cpu-below-${uid}`;
  const above = `cpu-above-${uid}`;
  const hot = `cpu-hot-${uid}`;
  /** The drawing, once in the brand colour below the ideal and once in the gradient above it. */
  const Layer = (layer: { over: boolean }) => {
    const stroke = layer.over ? `url(#${hot})` : 'currentColor';
    return (
      <g clip-path={`url(#${layer.over ? above : below})`}>
        <For each={[minPath(), maxPath()]}>
          {(d, i) => (
            <path
              d={d}
              fill="none"
              stroke={stroke}
              stroke-opacity={layer.over ? '0.8' : '0.55'}
              stroke-width="1"
              stroke-dasharray={i() === 0 ? '2 2' : undefined}
              stroke-linejoin="round"
              stroke-linecap="round"
              vector-effect="non-scaling-stroke"
            />
          )}
        </For>
        <path
          d={meanPath()}
          fill="none"
          stroke={stroke}
          stroke-width="1.5"
          stroke-linejoin="round"
          stroke-linecap="round"
          vector-effect="non-scaling-stroke"
          data-testid={layer.over ? undefined : props.testId ? `${props.testId}-mean` : undefined}
        />
      </g>
    );
  };

  /** The lines in their own colours, no status (the dialog's): the legend's swatches. */
  const Lines = () => (
    <g>
      <For each={[minPath(), maxPath()]}>
        {(d, i) => (
          <path
            d={d}
            fill="none"
            stroke="currentColor"
            stroke-opacity="0.55"
            stroke-width="1"
            stroke-dasharray={i() === 0 ? '2 2' : undefined}
            stroke-linejoin="round"
            stroke-linecap="round"
            vector-effect="non-scaling-stroke"
            data-line={i() === 0 ? 'lowest' : 'highest'}
          />
        )}
      </For>
      <path
        d={meanPath()}
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linejoin="round"
        stroke-linecap="round"
        vector-effect="non-scaling-stroke"
        data-line="average"
        data-testid={props.testId ? `${props.testId}-mean` : undefined}
      />
    </g>
  );

  return (
    <svg
      ref={svg}
      role="img"
      aria-label={props.label}
      viewBox={`0 0 ${W} ${H}`}
      preserveAspectRatio="none"
      class={props.class}
      data-testid={props.testId}
      data-points={props.stats.length}
      shape-rendering="geometricPrecision"
    >
      <title>{props.label}</title>
      <defs>
        <clipPath id={below} clipPathUnits="userSpaceOnUse">
          <rect x="-2" y={refY()} width={W + 4} height={H - refY() + 2} />
        </clipPath>
        <clipPath id={above} clipPathUnits="userSpaceOnUse">
          <rect x="-2" y="-2" width={W + 4} height={refY() + 2} />
        </clipPath>
        <linearGradient
          id={hot}
          gradientUnits="userSpaceOnUse"
          x1="0"
          x2="0"
          y1={refY()}
          y2={INSET}
        >
          <stop offset="0" stop-color="var(--status-warning)" />
          <stop offset="1" stop-color="var(--status-error)" />
        </linearGradient>
      </defs>
      {/* No sample at all: nothing to read against the ideal, so no rule either. */}
      <Show when={series().mean.some(p => p.v !== null)}>
        <line
          x1="0"
          x2={W}
          y1={refY()}
          y2={refY()}
          stroke="var(--text-secondary)"
          stroke-opacity="0.75"
          stroke-width="1"
          vector-effect="non-scaling-stroke"
          data-testid={props.testId ? `${props.testId}-ideal` : undefined}
        />
      </Show>
      <Show when={props.statusColours ?? true} fallback={<Lines />}>
        <Layer over={false} />
        <Layer over={true} />
      </Show>
      {/* Off the scale: short upright ticks (a 3 px tall, 1 px wide comb, every
          3 px) along the top edge, in the highest line's colour; unlike the
          lowest line's 2 px dashes, which lie flat. */}
      <For each={offScale()}>
        {r => (
          <line
            x1={r.x0}
            x2={Math.max(r.x1, r.x0 + 1)}
            y1={INSET * 0.75}
            y2={INSET * 0.75}
            stroke="currentColor"
            stroke-opacity="0.8"
            stroke-width="3"
            stroke-dasharray="1 2"
            stroke-linecap="butt"
            vector-effect="non-scaling-stroke"
            data-off-scale=""
          />
        )}
      </For>
      <Show when={last()}>
        {p => (
          <line
            x1={p().x}
            x2={p().x}
            y1={p().y}
            y2={p().y}
            stroke={
              p().over && (props.statusColours ?? true) ? 'var(--status-error)' : 'currentColor'
            }
            stroke-width="4"
            stroke-linecap="round"
            vector-effect="non-scaling-stroke"
          />
        )}
      </Show>
    </svg>
  );
}
