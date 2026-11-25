/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CpuLoadChart -- the fleet's CPU load over time
 * (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU over time), a
 * word-sized time series like the strip's other two: the average load of the
 * online executors as the 1.5 px line, the highest and the lowest either as
 * two thin light lines (`lines`) or as a faint band between them (`band`),
 * against the ideal as a thin solid reference line at two thirds of the
 * height (the tok/s target's style). Whatever rises above the ideal is drawn
 * in a vertical gradient from the warning colour at the ideal to the error
 * colour at the top, so overload reads by position and colour together.
 * Loads past 1.5 ideals are capped at the top. Gaps (no sample, or no
 * executor online) break the lines. A dot marks the latest average.
 *
 * It stretches to its box (`preserveAspectRatio="none"`, non-scaling
 * strokes), so the caller sizes it with classes. An `img` named by `label`.
 */

import { For, Show, createMemo, createUniqueId, type JSX } from 'solid-js';

import { CPU_TARGET, MAX_LENGTH } from '../../lib/fleet-summary/cpu-profile.js';
import { cpuStatSeries, type CpuStat } from '../../lib/fleet-summary/cpu-series.js';
import type { SeriesPoint } from '../../lib/charts/series-geometry.js';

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
  /** The highest and lowest loads as two thin lines, or as a band between them. */
  spread?: 'lines' | 'band';
  label: string;
  class?: string;
  testId?: string;
}

type XY = [number, number];

export function CpuLoadChart(props: CpuLoadChartProps): JSX.Element {
  const uid = createUniqueId();
  const target = () => props.target ?? CPU_TARGET;
  const top = () => target() * MAX_LENGTH;
  const inner = H - 2 * INSET;
  const x = (t: number) => {
    const s = props.span;
    return s.to > s.from ? ((t - s.from) / (s.to - s.from)) * W : W / 2;
  };
  const y = (v: number) => INSET + inner - (Math.min(Math.max(v, 0), top()) / top()) * inner;
  const refY = () => y(target());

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
  const path = (rs: XY[][]) =>
    rs
      .map(r =>
        r.length === 1
          ? `M${(r[0]![0] - 1).toFixed(2)},${r[0]![1].toFixed(2)}h2`
          : r.map(([px, py], i) => `${i ? 'L' : 'M'}${px.toFixed(2)},${py.toFixed(2)}`).join(''),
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
  /** The band: each stretch's highest loads forward and its lowest back. */
  const bandPath = createMemo(() => {
    const hi = runs(series().max);
    const lo = runs(series().min);
    return hi
      .map((r, i) => {
        const back = (lo[i] ?? []).slice().reverse();
        if (r.length < 2 || back.length < 2) return '';
        const fwd = r.map(([px, py], k) => `${k ? 'L' : 'M'}${px.toFixed(2)},${py.toFixed(2)}`);
        const rev = back.map(([px, py]) => `L${px.toFixed(2)},${py.toFixed(2)}`);
        return `${fwd.join('')}${rev.join('')}Z`;
      })
      .join('');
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
  const spread = () => props.spread ?? 'lines';
  /** The drawing, once in the brand colour below the ideal and once in the gradient above it. */
  const Layer = (layer: { over: boolean }) => {
    const stroke = layer.over ? `url(#${hot})` : 'currentColor';
    return (
      <g clip-path={`url(#${layer.over ? above : below})`}>
        <Show
          when={spread() === 'band'}
          fallback={
            <For each={[minPath(), maxPath()]}>
              {d => (
                <path
                  d={d}
                  fill="none"
                  stroke={stroke}
                  stroke-opacity={layer.over ? '0.8' : '0.45'}
                  stroke-width="1"
                  stroke-linejoin="round"
                  stroke-linecap="round"
                  vector-effect="non-scaling-stroke"
                />
              )}
            </For>
          }
        >
          <path
            d={bandPath()}
            fill={layer.over ? `url(#${hot})` : 'currentColor'}
            fill-opacity={layer.over ? '0.55' : '0.2'}
            stroke="none"
          />
        </Show>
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

  return (
    <svg
      role="img"
      aria-label={props.label}
      viewBox={`0 0 ${W} ${H}`}
      preserveAspectRatio="none"
      class={props.class}
      data-testid={props.testId}
      data-spread={spread()}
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
      <Layer over={false} />
      <Layer over={true} />
      <Show when={last()}>
        {p => (
          <line
            x1={p().x}
            x2={p().x}
            y1={p().y}
            y2={p().y}
            stroke={p().over ? 'var(--status-error)' : 'currentColor'}
            stroke-width="4"
            stroke-linecap="round"
            vector-effect="non-scaling-stroke"
          />
        )}
      </Show>
    </svg>
  );
}
