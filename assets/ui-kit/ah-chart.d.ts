// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Types of the UI kit's chart module (`ah-chart.js`, plain JavaScript so the
 * REST server can serve it as it stands), for its TypeScript callers: the
 * Extension Page Kit's client runtime (js-libs/plugin-host/src/client-runtime.ts)
 * and the kit's tests. specs/Design-System/UI-Kit.md § Classes,
 * `figure[data-ah-chart]`.
 */

/** One series of a chart spec. */
export interface ChartSeries {
  name?: string;
  values: (number | null)[];
  tone?: string;
  color?: string;
  dashed?: boolean;
}

/** A chart spec, as `data-ah-chart` declares it (JSON). */
export interface ChartSpec {
  type?: 'line' | 'bar' | 'scatter';
  x?: (string | number)[];
  series: ChartSeries[];
  xLabel?: string;
  yLabel?: string;
  title?: string;
  height?: number;
  width?: number;
  yMin?: number;
  yMax?: number;
  markers?: { x: string | number; label?: string }[];
  legend?: boolean;
}

/** Limits on a declared spec: its JSON text in bytes, its series and its points. */
export const CHART_LIMITS: Readonly<{ bytes: number; series: number; points: number }>;

/** The spec, or null when it is not a valid one (no partial acceptance). */
export function validateChartSpec(spec: unknown): ChartSpec | null;

/** Parses a declared spec (`data-ah-chart`'s text); null when it is not a valid one. */
export function parseChartSpec(text: unknown): ChartSpec | null;

/** A short label for a value: 1.2M, 34.5k, 0.25. */
export function formatValue(value: unknown): string;

/** A series' colour: its tone, a safe colour it names, else the palette's next. */
export function seriesColor(index: number, series?: Partial<ChartSeries>): string;

/** Draws a validated spec into `el` (its content replaced) as inline SVG. */
export function drawChart(el: Element, spec: ChartSpec, options?: { width?: number }): SVGSVGElement;

/**
 * Draws every `figure[data-ah-chart]` under `root` (the root included);
 * returns how many were drawn. A figure whose spec is not valid is left untouched.
 */
export function drawDeclaredCharts(root: Element | Document | DocumentFragment): number;
