/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Enhanced Usage Dashboard ViewModel (M9)
 *
 * Pure, framework-free logic for the commercial usage dashboard: date-range
 * filtering, statistics (average / peak / totals), formatting, cost accumulation,
 * SVG chart geometry (line + bar charts rendered with inline SVG, matching the
 * webui's no-external-chart-library convention), project/workspace + team-member
 * breakdown projection, CSV export formatting, and the immutable page-load state
 * machine. The SolidJS components in `platform/src/usage/*` thread these pure
 * functions through signals; the VM unit tests drive the same functions with no
 * DOM.
 *
 * The rest-client surface is declared structurally as {@link UsageApi} so the VM
 * stays decoupled from the concrete `ApiClient` and is trivially mockable. The
 * read methods go over the browser cookie-session + CSRF transport
 * (`requestWithCookies`) in the real client — browser JS holds no bearer token.
 *
 * This module is mirrored by the open-source contract stub at
 * `js-libs/platform-contract/src/viewmodel/usage-vm.ts`; keep the two in sync so
 * the `@agent-harbor/platform-contract/viewmodel/usage-vm` seam is type-compatible
 * in both the submodule-present and submodule-absent builds.
 */

import type {
  UsageDataPoint,
  SeatUsageData,
  ExecutorUsageData,
  UsageBreakdownEntry,
  UsageExportParams,
} from '@agent-harbor/rest-client';
// Currency / hours formatters are shared with the M8 billing UI and live in
// `billing-vm.ts`; reuse them here (rather than redefining + re-exporting) to
// keep the helpers DRY and to avoid an ambiguous re-export from the aggregated
// `@agent-harbor/platform-contract` barrel (both viewmodels are `export *`-ed
// from the contract index) — exactly the M8 decision that kept the card
// formatters in `subscription-vm`. Components import these from `billing-vm`.
import { formatCurrency } from './billing-vm';

// =============================================================================
// Types
// =============================================================================

/** Tab selection for the usage dashboard. */
export type UsageTab = 'control-plane' | 'executors';

/** Predefined date range for filtering usage data. */
export type DateRange = '7d' | '30d' | '90d';

// =============================================================================
// Date range filtering
// =============================================================================

/** Maps a {@link DateRange} value to its number of days. */
export function rangeToDays(range: DateRange): number {
  switch (range) {
    case '7d':
      return 7;
    case '30d':
      return 30;
    case '90d':
      return 90;
  }
}

/**
 * Filters data points to only those within the given trailing range. Points
 * older than `range` days from today (local midnight) are excluded.
 */
export function filterDataByRange(data: UsageDataPoint[], range: DateRange): UsageDataPoint[] {
  const days = rangeToDays(range);
  const cutoff = new Date();
  cutoff.setDate(cutoff.getDate() - days);
  cutoff.setHours(0, 0, 0, 0);
  return data.filter(dp => new Date(dp.date) >= cutoff);
}

// =============================================================================
// Statistics calculations
// =============================================================================

/** Arithmetic mean of data-point values (0 for an empty series). */
export function calculateAverage(data: UsageDataPoint[]): number {
  if (data.length === 0) return 0;
  return data.reduce((acc, dp) => acc + dp.value, 0) / data.length;
}

/** Maximum value across data points (0 for an empty series). */
export function calculatePeak(data: UsageDataPoint[]): number {
  if (data.length === 0) return 0;
  return Math.max(...data.map(dp => dp.value));
}

/** Sum of all data-point values. */
export function calculateTotal(data: UsageDataPoint[]): number {
  return data.reduce((acc, dp) => acc + dp.value, 0);
}

// =============================================================================
// Formatting helpers
// =============================================================================

/** Formats a usage value with its metric unit (e.g. "5 seats", "12.5 hrs"). */
export function formatUsageValue(value: number, metric: string): string {
  if (metric === 'seats') {
    const rounded = Math.round(value);
    return `${rounded} ${rounded === 1 ? 'seat' : 'seats'}`;
  }
  if (metric === 'hours') {
    const rounded = Math.round(value * 10) / 10;
    return `${rounded} ${rounded === 1 ? 'hr' : 'hrs'}`;
  }
  return `${value} ${metric}`;
}

/**
 * Formats hours to one decimal place with the "hr"/"hrs" suffix. Distinct from
 * billing-vm's `formatHours` (which renders the value verbatim) because the usage
 * dashboard rounds raw aggregates to a single decimal for display.
 */
function formatHoursRounded(hours: number): string {
  return formatUsageValue(hours, 'hours');
}

/** Formats an ISO date (YYYY-MM-DD) to a short "MM-DD" axis label. */
export function formatAxisDate(isoDate: string): string {
  // Slice the leading YYYY- so the chart axis shows month-day only.
  return isoDate.length >= 10 ? isoDate.slice(5, 10) : isoDate;
}

// =============================================================================
// Cost accumulation
// =============================================================================

/**
 * Produces a cumulative running-total series from executor hours. Used to draw
 * the "cost accumulation" line chart: each point is the sum of all prior points'
 * values up to and including itself.
 */
export function calculateCostAccumulation(executorData: ExecutorUsageData): UsageDataPoint[] {
  let cumulative = 0;
  return executorData.dataPoints.map(dp => {
    cumulative += dp.value;
    return { date: dp.date, value: cumulative };
  });
}

// =============================================================================
// SVG chart geometry
// =============================================================================
//
// The webui renders charts as inline SVG (no external chart library — see
// `webui/app/src/components/portal/PortalUsageChart.tsx`). These pure helpers
// compute the geometry the SolidJS chart components draw, so the math is unit
// tested without a DOM.

/** Dimensions + padding for a chart viewport. */
export interface ChartDimensions {
  width: number;
  height: number;
  padding: number;
}

/** A laid-out point in SVG coordinate space. */
export interface ChartPoint {
  x: number;
  y: number;
  /** The source data point this maps to. */
  source: UsageDataPoint;
}

/** A laid-out bar in SVG coordinate space. */
export interface ChartBar {
  x: number;
  y: number;
  width: number;
  height: number;
  source: UsageDataPoint;
}

const DEFAULT_DIMENSIONS: ChartDimensions = { width: 600, height: 200, padding: 24 };

/**
 * The maximum value used for the y-axis. Always >= 1 so a flat-zero series still
 * renders (avoids divide-by-zero) and the axis has a sensible top.
 */
export function chartYMax(data: UsageDataPoint[]): number {
  const peak = calculatePeak(data);
  return peak > 0 ? peak : 1;
}

/**
 * Lay out a line-chart series as evenly-spaced SVG points. The first point sits
 * at the left padding edge, the last at the right padding edge; y is inverted so
 * larger values are higher on screen. A single-point series is centered.
 */
export function lineChartPoints(
  data: UsageDataPoint[],
  dims: ChartDimensions = DEFAULT_DIMENSIONS,
): ChartPoint[] {
  if (data.length === 0) return [];
  const { width, height, padding } = dims;
  const innerW = width - padding * 2;
  const innerH = height - padding * 2;
  const yMax = chartYMax(data);
  const step = data.length > 1 ? innerW / (data.length - 1) : 0;
  return data.map((source, i) => {
    const x = data.length > 1 ? padding + step * i : width / 2;
    const y = padding + innerH - (source.value / yMax) * innerH;
    return { x: round2(x), y: round2(y), source };
  });
}

/**
 * Build an SVG polyline `points` attribute ("x,y x,y ...") from laid-out points.
 */
export function polylinePoints(points: ChartPoint[]): string {
  return points.map(p => `${p.x},${p.y}`).join(' ');
}

/**
 * Lay out a bar-chart series as evenly-spaced SVG rects. Bars occupy 70% of each
 * slot width with the remainder as inter-bar gap.
 */
export function barChartBars(
  data: UsageDataPoint[],
  dims: ChartDimensions = DEFAULT_DIMENSIONS,
): ChartBar[] {
  if (data.length === 0) return [];
  const { width, height, padding } = dims;
  const innerW = width - padding * 2;
  const innerH = height - padding * 2;
  const yMax = chartYMax(data);
  const slot = innerW / data.length;
  const barW = slot * 0.7;
  return data.map((source, i) => {
    const barH = (source.value / yMax) * innerH;
    const x = padding + slot * i + (slot - barW) / 2;
    const y = padding + innerH - barH;
    return {
      x: round2(x),
      y: round2(y),
      width: round2(barW),
      height: round2(barH),
      source,
    };
  });
}

// =============================================================================
// Machine-class + attribution breakdowns
// =============================================================================

/** One machine-class breakdown row (hours + cost), pre-formatted for display. */
export interface MachineClassRow {
  machineClass: string;
  hours: number;
  hoursLabel: string;
  cost: number;
  costLabel: string;
}

/**
 * Project the `byMachineClass` map into sorted display rows (highest cost first),
 * with pre-formatted labels. Total executor cost is the sum of the rows.
 */
export function machineClassRows(executorData: ExecutorUsageData): MachineClassRow[] {
  return Object.entries(executorData.byMachineClass)
    .map(([machineClass, v]) => ({
      machineClass,
      hours: v.hours,
      hoursLabel: formatHoursRounded(v.hours),
      cost: v.cost,
      costLabel: formatCurrency(v.cost),
    }))
    .sort((a, b) => b.cost - a.cost);
}

/** Total executor cost (cents) across all machine classes. */
export function totalExecutorCost(executorData: ExecutorUsageData): number {
  return Object.values(executorData.byMachineClass).reduce((sum, v) => sum + v.cost, 0);
}

/** One attributed-usage breakdown row (project/workspace or member), formatted. */
export interface BreakdownRow {
  id: string;
  label: string;
  hours: number;
  hoursLabel: string;
  cost: number;
  costLabel: string;
}

/**
 * Project a list of attributed breakdown entries (by project/workspace or by
 * team member) into sorted display rows (highest cost first), with pre-formatted
 * labels. Returns an empty array when the server did not attribute usage.
 */
export function breakdownRows(entries: UsageBreakdownEntry[] | undefined): BreakdownRow[] {
  if (!entries || entries.length === 0) return [];
  return entries
    .map(e => ({
      id: e.id,
      label: e.label,
      hours: e.hours,
      hoursLabel: formatHoursRounded(e.hours),
      cost: e.cost,
      costLabel: formatCurrency(e.cost),
    }))
    .sort((a, b) => b.cost - a.cost);
}

// =============================================================================
// CSV export
// =============================================================================

/** Formats a single CSV data row as `date,metric,value`. */
export function formatCsvRow(date: string, metric: string, value: number): string {
  return `${date},${metric},${formatCsvValue(value)}`;
}

/** Formats a numeric CSV value (integers drop the trailing `.0`). */
export function formatCsvValue(value: number): string {
  return Number.isInteger(value) ? `${value}` : `${value}`;
}

/**
 * Generate CSV content (header + seat rows + executor-hour rows) for a client-
 * side download. Matches the server's `/usage/export` CSV contract exactly
 * (`date,metric,value` with `seats` / `executor_hours` metrics) so the in-browser
 * fallback and the server export are byte-compatible.
 */
export function generateCsvContent(
  seatData: SeatUsageData,
  executorData: ExecutorUsageData,
): string {
  const lines: string[] = ['date,metric,value'];
  for (const dp of seatData.dataPoints) {
    lines.push(formatCsvRow(dp.date, 'seats', dp.value));
  }
  for (const dp of executorData.dataPoints) {
    lines.push(formatCsvRow(dp.date, 'executor_hours', dp.value));
  }
  return lines.join('\n');
}

/** Builds the export filename for a usage CSV download. */
export function usageCsvFilename(date: Date = new Date()): string {
  return `usage-${date.toISOString().slice(0, 10)}.csv`;
}

/**
 * Build the {@link UsageExportParams} for a trailing date range, derived from a
 * {@link DateRange} selector. `endDate` is today; `startDate` is `range` days
 * earlier. Both are ISO-8601 date instants.
 */
export function exportParamsForRange(
  range: DateRange,
  now: Date = new Date(),
): UsageExportParams {
  const end = new Date(now);
  const start = new Date(now);
  start.setDate(start.getDate() - rangeToDays(range));
  return {
    startDate: start.toISOString(),
    endDate: end.toISOString(),
    format: 'csv',
  };
}

// =============================================================================
// Rest-client surface (structural)
// =============================================================================

/**
 * Minimal slice of the rest-client the usage page needs — declared structurally
 * so the VM + components stay decoupled and trivially mockable. The read methods
 * go over the cookie-session + CSRF transport in the real client;
 * `getUsageExportUrl` is synchronous (it only builds a same-origin URL).
 */
export interface UsageApi {
  getSeatUsage(orgId: string, params?: { days?: number }): Promise<SeatUsageData>;
  getExecutorUsage(orgId: string, params?: { days?: number }): Promise<ExecutorUsageData>;
  getUsageExportUrl(orgId: string, params: UsageExportParams): string;
  exportUsage(orgId: string, params: UsageExportParams): Promise<Blob>;
}

/** Extract a user-facing message from an unknown thrown error. */
export function usageErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

// =============================================================================
// Page load state
// =============================================================================

/** Lifecycle of the initial usage-page load. */
export type UsageLoadStatus = 'loading' | 'loaded' | 'error';

/** Immutable snapshot of the loaded usage-page data. */
export interface UsageData {
  status: UsageLoadStatus;
  seats: SeatUsageData | null;
  executors: ExecutorUsageData | null;
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) usage data state. */
export function initialUsageData(): UsageData {
  return { status: 'loading', seats: null, executors: null, error: '' };
}

/**
 * Load the seat + executor usage for an org over the given range in parallel. On
 * failure the status is `error` and the message is surfaced for a banner. Pure
 * with respect to the injected `api`.
 */
export async function loadUsage(
  api: UsageApi,
  orgId: string,
  range: DateRange,
): Promise<UsageData> {
  try {
    const days = rangeToDays(range);
    const [seats, executors] = await Promise.all([
      api.getSeatUsage(orgId, { days }),
      api.getExecutorUsage(orgId, { days }),
    ]);
    return { status: 'loaded', seats, executors, error: '' };
  } catch (err) {
    return {
      status: 'error',
      seats: null,
      executors: null,
      error: usageErrorMessage(err, 'Failed to load usage data. Please try again.'),
    };
  }
}

// =============================================================================
// Internal numeric helpers
// =============================================================================

/** Round to two decimal places (SVG coordinates need no more precision). */
function round2(v: number): number {
  return Math.round(v * 100) / 100;
}
