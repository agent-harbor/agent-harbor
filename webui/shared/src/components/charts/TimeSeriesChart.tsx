/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TimeSeriesChart -- the fleet dialog's plot (specs/Fleet-Balance/
 * Fleet-Summary.md § Charts): one value axis (never two), one or two series
 * of the same unit, an optional dashed reference line (a target, a
 * threshold) drawn over the series, optional shaded spans (the hours a
 * resource bound), 3 round value ticks (in the caller's steps when given)
 * and the span's start, middle and end times. The floor reads "0" in every
 * unit (never "0s"). Zero sits 3 px above the baseline, a hairline at the
 * plot's foot, so a series at 0 reads as a line resting on the floor, not as
 * the floor; the baseline and every tick's gridline are the structural
 * hairline (`--border-default`), faint but visible in every theme.
 *
 * Marks: 2 px lines in the series' token colour (the first the brand, the
 * second the secondary text colour, dashed, so identity is never colour
 * alone); a legend whenever there are two series; text in text tokens.
 *
 * Hover and keyboard: a crosshair snaps to the nearest sample and one readout
 * lists every series at that time; the plot is focusable and the arrow keys
 * move the crosshair (Home/End to the ends, Escape hides it). The numbers are
 * also in a visually hidden table (at most 24 rows, evenly picked), so
 * nothing is reachable only by hovering.
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  crispPosition,
  nearestIndex,
  niceTicks,
  seriesAreaPath,
  seriesPath,
  valueDomain,
  type SeriesPoint,
} from '../../lib/charts/series-geometry.js';
import { format, t } from '../../l10n';

export interface ChartSeries {
  id: string;
  label: string;
  points: readonly SeriesPoint[];
  /** A step line: a count that holds until the next sample. */
  step?: boolean;
  /** A faint area under the line (the first series only reads well filled). */
  area?: boolean;
  /** A monotone cubic curve (a rate): through every sample, never overshooting. */
  smooth?: boolean;
  /** Dashed (the default for the second series). */
  dashed?: boolean;
  /** The series' colour class; else the first is the brand colour, the second secondary text. */
  class?: string;
}

export interface ChartBand {
  from: number;
  to: number;
}

export interface TimeSeriesChartProps {
  /** The plot's name (its accessible name and the table's caption). */
  title: string;
  series: readonly ChartSeries[];
  span: { from: number; to: number };
  /** Formats a value for the ticks, the readout and the table. */
  format: (value: number) => string;
  /** Formats a time for the axis, the readout and the table. */
  formatTime: (time: number) => string;
  /** A reference rule: dashed for a target, solid for an ideal. */
  reference?: { value: number; label: string; dashed?: boolean } | null;
  /** Shaded spans with what they mean (shown in the legend). */
  bands?: {
    label: string;
    spans: readonly ChartBand[];
    /** The bands' tint: the waiting tone (default), or the error tone for a failure ("no usable account"). */
    tone?: 'waiting' | 'error';
  } | null;
  /** The value axis's top at least this (a capacity, 100 %). */
  domainFloor?: number;
  /**
   * The ticks' candidate steps, in the values' unit (a duration's 15 m,
   * 30 m, 1 h, 2 h), so the axis reads in even steps; else 1, 2, 5 × 10^n.
   */
  tickSteps?: readonly number[];
  /** The plot area's height in px (default 112). */
  height?: number;
  testId?: string;
}

const PAD = { left: 40, right: 8, top: 6, bottom: 18 };
/**
 * Zero sits this far above the axis rule: a series that stays at 0 (no
 * ready work) is drawn as its own line, never as the axis.
 */
const ZERO_LIFT = 3;
const TABLE_ROWS = 24;
const SERIES_CLASS = ['text-brand-primary', 'text-secondary'] as const;

/** A sample with no value, in the readout and the hidden table. */
const noDataLabel = () => format(t`no data`);

export function TimeSeriesChart(props: TimeSeriesChartProps): JSX.Element {
  let host: HTMLDivElement | undefined;
  const [width, setWidth] = createSignal(560);
  const [cursor, setCursor] = createSignal<number | null>(null);
  // The fraction of a pixel the drawing starts at: rules are snapped where
  // they land on the screen (Fleet-Summary.md § Charts → Crisp rules).
  let svgEl: SVGSVGElement | undefined;
  const [origin, setOrigin] = createSignal({ x: 0, y: 0 });
  const measureOrigin = () => {
    const r = svgEl?.getBoundingClientRect();
    if (r) setOrigin({ x: r.left - Math.floor(r.left), y: r.top - Math.floor(r.top) });
  };
  const crispY = (y: number) => crispPosition(origin().y + y) - origin().y;
  const crispX = (x: number) => crispPosition(origin().x + x) - origin().x;
  onMount(() => {
    if (!host) return;
    if (host.clientWidth > 0) setWidth(host.clientWidth);
    measureOrigin();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      if (host && host.clientWidth > 0) setWidth(host.clientWidth);
      measureOrigin();
    });
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });

  const height = () => props.height ?? 112;
  const plot = () => ({
    width: Math.max(40, width() - PAD.left - PAD.right),
    height: Math.max(20, height() - PAD.top - PAD.bottom),
  });
  const allPoints = createMemo(() => props.series.flatMap(s => s.points));
  const domain = createMemo(() =>
    valueDomain(
      allPoints(),
      // A target sits at two thirds of the height, so above and below read at once.
      Math.max(((props.reference?.value ?? 0) * 1.5) / 1.1, props.domainFloor ?? 0),
    ),
  );
  const ticks = createMemo(() => niceTicks(domain().max * 0.95, 3, props.tickSteps));
  // The values' box: the plot less the zero lift at its foot.
  const valueBox = () => ({ width: plot().width, height: plot().height - ZERO_LIFT });
  const yOf = (v: number) =>
    PAD.top +
    valueBox().height -
    ((v - domain().min) / (domain().max - domain().min || 1)) * valueBox().height;
  /** A tick's rule: 0 on the axis itself, the plot's foot. */
  const tickY = (v: number) => (v === domain().min ? PAD.top + plot().height : yOf(v));
  const xOf = (time: number) => {
    const s = props.span;
    return (
      PAD.left +
      (s.to > s.from ? ((time - s.from) / (s.to - s.from)) * plot().width : plot().width / 2)
    );
  };
  // The crosshair follows the first series' sample times.
  const axis = () => props.series[0]?.points ?? [];

  const valueAt = (series: ChartSeries, time: number): number | null => {
    const i = nearestIndex(series.points, time);
    return i < 0 ? null : series.points[i]!.v;
  };

  const onPointer = (event: PointerEvent) => {
    const rect = (event.currentTarget as SVGElement).getBoundingClientRect();
    const px = event.clientX - rect.left - PAD.left;
    const s = props.span;
    const time =
      s.from + (Math.min(Math.max(px, 0), plot().width) / plot().width) * (s.to - s.from);
    const i = nearestIndex(axis(), time);
    setCursor(i < 0 ? null : i);
  };
  const onKey = (event: KeyboardEvent) => {
    const n = axis().length;
    if (n === 0) return;
    const at = cursor();
    let next: number | null = at;
    if (event.key === 'ArrowLeft') next = Math.max(0, (at ?? n) - 1);
    else if (event.key === 'ArrowRight') next = Math.min(n - 1, (at ?? -1) + 1);
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = n - 1;
    else if (event.key === 'Escape' && at !== null) next = null;
    else return;
    event.preventDefault();
    event.stopPropagation();
    setCursor(next);
  };

  const cursorT = () => {
    const i = cursor();
    return i === null ? null : (axis()[i]?.t ?? null);
  };
  const tableRows = createMemo(() => {
    const pts = axis();
    if (pts.length <= TABLE_ROWS) return pts.map(p => p.t);
    const stride = (pts.length - 1) / (TABLE_ROWS - 1);
    return Array.from({ length: TABLE_ROWS }, (_, k) => pts[Math.round(k * stride)]!.t);
  });

  return (
    <figure class="m-0" data-testid={props.testId}>
      <Show
        when={props.series.length > 1 || props.reference || (props.bands?.spans.length ?? 0) > 0}
      >
        <figcaption
          class="mb-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-secondary"
          data-testid={props.testId ? `${props.testId}-legend` : undefined}
        >
          <For each={props.series}>
            {(s, i) => (
              <span class="inline-flex items-center gap-1">
                <svg
                  class={`h-2 w-4 ${s.class ?? SERIES_CLASS[i()] ?? 'text-secondary'}`}
                  viewBox="0 0 16 8"
                  aria-hidden="true"
                >
                  <line
                    x1="0"
                    x2="16"
                    y1="4"
                    y2="4"
                    stroke="currentColor"
                    stroke-width="2"
                    stroke-dasharray={(s.dashed ?? i() === 1) ? '4 2' : undefined}
                  />
                </svg>
                {s.label}
              </span>
            )}
          </For>
          <Show when={props.reference}>
            {ref => (
              <span class="inline-flex items-center gap-1">
                <svg class="h-2 w-4" viewBox="0 0 16 8" aria-hidden="true">
                  <line
                    x1="0"
                    x2="16"
                    y1="4"
                    y2="4"
                    stroke="var(--text-secondary)"
                    stroke-width="1.5"
                    stroke-dasharray={ref().dashed ? '3 2' : undefined}
                  />
                </svg>
                {ref().label}
              </span>
            )}
          </Show>
          <Show when={(props.bands?.spans.length ?? 0) > 0}>
            <span class="inline-flex items-center gap-1">
              <span
                class={`inline-block h-2 w-3 rounded-sm ring-1 ${
                  props.bands?.tone === 'error'
                    ? 'bg-status-error-bg ring-status-error/40'
                    : 'bg-status-waiting-bg ring-status-waiting/40'
                }`}
                aria-hidden="true"
              />
              {props.bands!.label}
            </span>
          </Show>
        </figcaption>
      </Show>
      <div ref={host} class="relative w-full">
        <svg
          ref={svgEl}
          role="img"
          aria-label={props.title}
          tabindex="0"
          width={width()}
          height={height()}
          viewBox={`0 0 ${width()} ${height()}`}
          class="block rounded focus-ring"
          onPointerMove={onPointer}
          onPointerLeave={() => setCursor(null)}
          onKeyDown={onKey}
          onBlur={() => setCursor(null)}
        >
          {/* Bands under everything. */}
          <For each={props.bands?.spans ?? []}>
            {band => (
              <rect
                x={xOf(band.from)}
                y={PAD.top}
                width={Math.max(1, xOf(band.to) - xOf(band.from))}
                height={plot().height}
                class={
                  props.bands?.tone === 'error' ? 'fill-status-error-bg' : 'fill-status-waiting-bg'
                }
                data-band=""
              />
            )}
          </For>
          {/* Grid and value ticks: recessive hairlines; the floor's is the baseline. */}
          <For each={ticks()}>
            {tick => (
              <>
                <line
                  x1={PAD.left}
                  x2={PAD.left + plot().width}
                  y1={crispY(tickY(tick))}
                  y2={crispY(tickY(tick))}
                  stroke="var(--border-default)"
                  stroke-width="1"
                  data-grid={tick === domain().min ? 'baseline' : ''}
                />
                <text
                  x={PAD.left - 6}
                  y={tickY(tick)}
                  text-anchor="end"
                  dominant-baseline="middle"
                  class="fill-[var(--text-secondary)] text-[10px] tabular-nums"
                >
                  {tick === 0 ? '0' : props.format(tick)}
                </text>
              </>
            )}
          </For>
          <For each={[props.span.from, (props.span.from + props.span.to) / 2, props.span.to]}>
            {(time, i) => (
              <text
                x={xOf(time)}
                y={height() - 4}
                text-anchor={i() === 0 ? 'start' : i() === 2 ? 'end' : 'middle'}
                class="fill-[var(--text-secondary)] text-[10px] tabular-nums"
              >
                {props.formatTime(time)}
              </text>
            )}
          </For>
          <g transform={`translate(${PAD.left} ${PAD.top})`}>
            <For each={props.series}>
              {(s, i) => (
                <g class={s.class ?? SERIES_CLASS[i()] ?? 'text-secondary'} data-series={s.id}>
                  <Show when={s.area}>
                    <path
                      d={seriesAreaPath(s.points, valueBox(), props.span, domain(), {
                        step: !!s.step,
                        smooth: !!s.smooth,
                      })}
                      fill="currentColor"
                      opacity="0.12"
                    />
                  </Show>
                  <path
                    d={seriesPath(s.points, valueBox(), props.span, domain(), {
                      step: !!s.step,
                      smooth: !!s.smooth,
                    })}
                    fill="none"
                    stroke="currentColor"
                    stroke-width="2"
                    stroke-linejoin="round"
                    stroke-linecap="round"
                    stroke-dasharray={(s.dashed ?? i() === 1) ? '5 3' : undefined}
                  />
                </g>
              )}
            </For>
          </g>
          {/* The reference over the series: a target is never hidden under a line at the floor. */}
          <Show when={props.reference}>
            {ref => (
              <line
                x1={PAD.left}
                x2={PAD.left + plot().width}
                y1={crispY(yOf(ref().value))}
                y2={crispY(yOf(ref().value))}
                stroke="var(--text-secondary)"
                stroke-opacity="0.8"
                stroke-width="1"
                stroke-dasharray={ref().dashed ? '4 3' : undefined}
                data-reference=""
              />
            )}
          </Show>
          <Show when={cursorT() !== null}>
            <line
              x1={crispX(xOf(cursorT()!))}
              x2={crispX(xOf(cursorT()!))}
              y1={PAD.top}
              y2={PAD.top + plot().height}
              stroke="var(--text-secondary)"
              stroke-width="1"
              data-crosshair=""
            />
            <For each={props.series}>
              {(s, i) => {
                const v = () => valueAt(s, cursorT()!);
                return (
                  <Show when={v() !== null}>
                    <circle
                      cx={xOf(cursorT()!)}
                      cy={yOf(v()!)}
                      r="4"
                      class={SERIES_CLASS[i()] ?? 'text-secondary'}
                      fill="currentColor"
                      stroke="var(--surface-popup)"
                      stroke-width="2"
                    />
                  </Show>
                );
              }}
            </For>
          </Show>
        </svg>
        <Show when={cursorT() !== null}>
          {/* One readout, every series; values lead. Flips to the left of the
              crosshair past the middle so it never leaves the plot. */}
          <div
            role="status"
            class="pointer-events-none absolute top-1 z-10 min-w-24 rounded-md border border-bdr-popup bg-surface-popup px-2 py-1 text-[11px] shadow-md"
            style={
              xOf(cursorT()!) > width() / 2
                ? { right: `${width() - xOf(cursorT()!) + 8}px` }
                : { left: `${xOf(cursorT()!) + 8}px` }
            }
            data-testid={props.testId ? `${props.testId}-readout` : undefined}
          >
            <div class="text-secondary tabular-nums">{props.formatTime(cursorT()!)}</div>
            <For each={props.series}>
              {s => {
                const v = () => valueAt(s, cursorT()!);
                return (
                  <div class="flex items-baseline justify-between gap-3">
                    <span class="font-semibold tabular-nums text-heading">
                      {v() === null ? noDataLabel() : props.format(v()!)}
                    </span>
                    <span class="text-secondary">{s.label}</span>
                  </div>
                );
              }}
            </For>
          </div>
        </Show>
      </div>
      <table class="sr-only">
        <caption>{props.title}</caption>
        <thead>
          <tr>
            <th scope="col">{format(t({ ctx: 'column header' })`Time`)}</th>
            <For each={props.series}>{s => <th scope="col">{s.label}</th>}</For>
          </tr>
        </thead>
        <tbody>
          <For each={tableRows()}>
            {time => (
              <tr>
                <th scope="row">{props.formatTime(time)}</th>
                <For each={props.series}>
                  {s => {
                    const v = valueAt(s, time);
                    return <td>{v === null ? noDataLabel() : props.format(v)}</td>;
                  }}
                </For>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </figure>
  );
}
