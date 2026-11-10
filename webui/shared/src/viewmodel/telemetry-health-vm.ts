/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Telemetry-health ViewModel (OpenTelemetry campaign M5).
 *
 * Derives the Settings → Telemetry view from the two export-health endpoints
 * (`telemetry-health-client.ts`):
 *
 * - `GET /api/v1/telemetry/otel/status` becomes a {@link TelemetryHealthView}:
 *   the configured table (or "not configured"), totals, one row per exporting
 *   process, and the alerts the operator must see (the table cannot export,
 *   items were dropped, a process went stale);
 * - `POST /api/v1/telemetry/otel/test-export` becomes a
 *   {@link TestExportResultView}, and its RFC 7807 failures become a readable
 *   {@link TelemetryErrorView}.
 *
 * **Key Principle**: no framework or styling dependency. Everything here is
 * plain data in and plain data out, so the derivation is unit-tested without
 * rendering and any frontend can reuse it.
 */

import type {
  OtelDropReason,
  OtelDroppedCount,
  OtelExportSignal,
  OtelExporterProcess,
  OtelExporterState,
  OtelExportTotals,
  OtelStatusResponse,
  OtelTestExportResponse,
} from '../services/telemetry-health-client.js';

/** How often the view re-reads the status document while it is visible. */
export const TELEMETRY_HEALTH_POLL_MS = 5_000;

/** Timeout the view asks the server to allow a self-test (server accepts 1–60 s). */
export const TEST_EXPORT_TIMEOUT_SECS = 15;

// =============================================================================
// Labels and formatting
// =============================================================================

const COMPONENT_LABELS: Record<string, string> = {
  'ah-server': 'Server',
  'ah-recorder': 'Recorder',
  'llm-api-proxy': 'LLM API proxy',
  'ah-cli': 'CLI',
  'ah-server-test-export': 'Server self-test',
};

/** Human label for an exporting component; unknown components show their id. */
export function componentLabel(component: string): string {
  return COMPONENT_LABELS[component] ?? component;
}

const SIGNAL_LABELS: Record<OtelExportSignal, string> = {
  spans: 'spans',
  metrics: 'metric points',
};

/** Human label for an OpenTelemetry signal; unknown signals show their id. */
export function signalLabel(signal: OtelExportSignal | string): string {
  return SIGNAL_LABELS[signal as OtelExportSignal] ?? signal;
}

const REASON_LABELS: Record<OtelDropReason, string> = {
  queue_full: 'queue full',
  timeout: 'export timed out',
  upstream_error: 'collector rejected or unreachable',
};

/** Human label for a drop reason; unknown reasons show their id. */
export function dropReasonLabel(reason: OtelDropReason | string): string {
  return REASON_LABELS[reason as OtelDropReason] ?? reason.replace(/_/g, ' ');
}

const STATE_LABELS: Record<OtelExporterState, string> = {
  active: 'Active',
  stale: 'Stale',
  stopped: 'Stopped',
};

/** Human label for a process state; unknown states show their id. */
export function exporterStateLabel(state: OtelExporterState | string): string {
  return STATE_LABELS[state as OtelExporterState] ?? state;
}

/** A count with thousands separators (`12,345`); non-finite values show `—`. */
export function formatCount(value: number): string {
  if (!Number.isFinite(value)) return '—';
  return Math.round(value).toLocaleString('en-US');
}

/**
 * How long ago `thenMs` was, relative to `nowMs`, in the coarsest unit that
 * keeps it readable (`just now`, `42 s ago`, `3 min ago`, `2 h ago`, `5 d ago`).
 * A timestamp in the future (clock skew between hosts) reads `just now`.
 */
export function formatAge(thenMs: number, nowMs: number): string {
  const deltaS = Math.floor((nowMs - thenMs) / 1000);
  if (!Number.isFinite(deltaS) || deltaS < 1) return 'just now';
  if (deltaS < 60) return `${deltaS} s ago`;
  const deltaMin = Math.floor(deltaS / 60);
  if (deltaMin < 60) return `${deltaMin} min ago`;
  const deltaH = Math.floor(deltaMin / 60);
  if (deltaH < 48) return `${deltaH} h ago`;
  return `${Math.floor(deltaH / 24)} d ago`;
}

/** `"<label> (pid N)"`, plus `#instance` when a component runs several exporters. */
export function processName(process: Pick<OtelExporterProcess, 'component' | 'pid' | 'instance'>) {
  const instance = process.instance > 0 ? ` #${process.instance}` : '';
  return `${componentLabel(process.component)} (pid ${process.pid}${instance})`;
}

// =============================================================================
// Status → view
// =============================================================================

/** The configured table, or the fact that there is none. */
export type ConfiguredExportView =
  | { kind: 'not-configured' }
  | {
      kind: 'configured';
      enabled: boolean;
      preset: string;
      protocol: string;
      endpoint: string;
      source: string;
      /** Why the table cannot export, or null when it can. */
      error: string | null;
    };

/** One dropped-item counter, labelled. */
export interface DropRowView {
  signal: string;
  signalLabel: string;
  reason: string;
  reasonLabel: string;
  count: number;
  countText: string;
}

/** One exporting process, labelled. */
export interface ExporterProcessView {
  /** Stable key for list rendering: `component:pid:instance`. */
  key: string;
  component: string;
  name: string;
  state: string;
  stateLabel: string;
  isStale: boolean;
  preset: string;
  protocol: string;
  endpoint: string;
  queueDepth: number;
  maxQueueSize: number;
  /** `queueDepth / maxQueueSize` as a 0–100 integer, or null without a bound. */
  queueFillPercent: number | null;
  exportedSpans: number;
  exportedMetricPoints: number;
  droppedItems: number;
  drops: DropRowView[];
  redactionsApplied: number;
  /** When the process last reported (Unix ms). */
  updatedAtUnixMs: number;
  /** "updated 4 s ago" style age of the last report. */
  lastReportText: string;
}

export type TelemetryAlertKind = 'config-error' | 'disabled' | 'dropped' | 'stale';

/** Something the operator should notice, most severe first. */
export interface TelemetryAlert {
  kind: TelemetryAlertKind;
  severity: 'error' | 'warning' | 'info';
  /** Stable key for list rendering. */
  key: string;
  message: string;
  /** Per-signal/reason breakdown for `dropped` alerts. */
  drops: DropRowView[];
}

export interface TelemetryHealthView {
  configured: ConfiguredExportView;
  totals: OtelExportTotals;
  processes: ExporterProcessView[];
  alerts: TelemetryAlert[];
  /** True when the totals or any process report dropped items. */
  hasDrops: boolean;
  /** Number of processes whose state is `stale`. */
  staleCount: number;
}

function dropRow(drop: OtelDroppedCount): DropRowView {
  return {
    signal: drop.signal,
    signalLabel: signalLabel(drop.signal),
    reason: drop.reason,
    reasonLabel: dropReasonLabel(drop.reason),
    count: drop.count,
    countText: formatCount(drop.count),
  };
}

function processView(process: OtelExporterProcess, nowMs: number): ExporterProcessView {
  const bounded = process.maxQueueSize > 0;
  return {
    key: `${process.component}:${process.pid}:${process.instance}`,
    component: process.component,
    name: processName(process),
    state: process.state,
    stateLabel: exporterStateLabel(process.state),
    isStale: process.state === 'stale',
    preset: process.preset,
    protocol: process.protocol,
    endpoint: process.endpoint,
    queueDepth: process.queueDepth,
    maxQueueSize: process.maxQueueSize,
    queueFillPercent: bounded
      ? Math.min(100, Math.round((process.queueDepth / process.maxQueueSize) * 100))
      : null,
    exportedSpans: process.exportedSpans,
    exportedMetricPoints: process.exportedMetricPoints,
    droppedItems: process.droppedItems,
    drops: (process.dropped ?? []).filter(d => d.count > 0).map(dropRow),
    redactionsApplied: process.redactionsApplied,
    updatedAtUnixMs: process.updatedAtUnixMs,
    lastReportText: `updated ${formatAge(process.updatedAtUnixMs, nowMs)}`,
  };
}

/** A process dropped items if its counter or any breakdown entry says so. */
function processHasDrops(process: ExporterProcessView): boolean {
  return process.droppedItems > 0 || process.drops.length > 0;
}

function deriveAlerts(
  configured: ConfiguredExportView,
  totals: OtelExportTotals,
  processes: ExporterProcessView[],
  nowMs: number,
): TelemetryAlert[] {
  const alerts: TelemetryAlert[] = [];

  if (configured.kind === 'configured' && configured.error !== null) {
    alerts.push({
      kind: 'config-error',
      severity: 'error',
      key: 'config-error',
      message: `The configured export table cannot export: ${configured.error}`,
      drops: [],
    });
  } else if (configured.kind === 'configured' && !configured.enabled) {
    alerts.push({
      kind: 'disabled',
      severity: 'info',
      key: 'disabled',
      message: 'OpenTelemetry export is configured but disabled.',
      drops: [],
    });
  }

  const dropping = processes.filter(processHasDrops);
  for (const process of dropping) {
    const total = Math.max(
      process.droppedItems,
      process.drops.reduce((sum, d) => sum + d.count, 0),
    );
    alerts.push({
      kind: 'dropped',
      severity: 'warning',
      key: `dropped:${process.key}`,
      message: `${process.name} dropped ${formatCount(total)} ${total === 1 ? 'item' : 'items'}`,
      drops: process.drops,
    });
  }
  // The totals can count drops from processes no longer listed (they exited and
  // their row was retired); the operator still has to see that data was lost.
  if (dropping.length === 0 && totals.droppedItems > 0) {
    alerts.push({
      kind: 'dropped',
      severity: 'warning',
      key: 'dropped:totals',
      message: `${formatCount(totals.droppedItems)} telemetry ${
        totals.droppedItems === 1 ? 'item was' : 'items were'
      } dropped`,
      drops: [],
    });
  }

  for (const process of processes.filter(p => p.isStale)) {
    alerts.push({
      kind: 'stale',
      severity: 'warning',
      key: `stale:${process.key}`,
      message: `${process.name} stopped reporting (last report ${formatAge(
        process.updatedAtUnixMs,
        nowMs,
      )})`,
      drops: [],
    });
  }

  return alerts;
}

/**
 * Builds the Telemetry view from a status document.
 *
 * Processes are ordered active → stale → stopped, then by component and pid,
 * so the rows that matter come first and the order is stable between polls.
 *
 * @param status - the `GET /api/v1/telemetry/otel/status` body
 * @param nowMs - the viewer's clock (for "updated N s ago")
 */
export function buildTelemetryHealthView(
  status: OtelStatusResponse,
  nowMs: number,
): TelemetryHealthView {
  const configured: ConfiguredExportView = status.configured
    ? {
        kind: 'configured',
        enabled: status.configured.enabled,
        preset: status.configured.preset,
        protocol: status.configured.protocol,
        endpoint: status.configured.endpoint,
        source: status.configured.source,
        error:
          typeof status.configured.error === 'string' && status.configured.error.length > 0
            ? status.configured.error
            : null,
      }
    : { kind: 'not-configured' };

  const stateRank: Record<string, number> = { active: 0, stale: 1, stopped: 2 };
  const sorted = [...(status.processes ?? [])].sort(
    (a, b) =>
      (stateRank[a.state] ?? 3) - (stateRank[b.state] ?? 3) ||
      a.component.localeCompare(b.component) ||
      a.pid - b.pid ||
      a.instance - b.instance,
  );
  const processes = sorted.map(p => processView(p, nowMs));
  const alerts = deriveAlerts(configured, status.totals, processes, nowMs);

  return {
    configured,
    totals: status.totals,
    processes,
    alerts,
    hasDrops: status.totals.droppedItems > 0 || processes.some(processHasDrops),
    staleCount: processes.filter(p => p.isStale).length,
  };
}

// =============================================================================
// Test export
// =============================================================================

/** One pass/fail line of the self-test result. */
export interface TestExportCheck {
  key: 'accepted' | 'spans' | 'canary' | 'dropped';
  label: string;
  passed: boolean;
}

export interface TestExportResultView {
  ok: boolean;
  headline: string;
  checks: TestExportCheck[];
  /** "3 of 3 spans exported". */
  spansText: string;
  exportedMetricPoints: number;
  droppedItems: number;
  canaryRedactions: number;
  traceId: string;
  endpoint: string;
  preset: string;
  error: string | null;
}

/**
 * The self-test button's lifecycle. `running` disables the button so a second
 * self-test is never requested while one is in flight (the server would answer
 * 409 anyway).
 */
export type TestExportState =
  | { phase: 'idle' }
  | { phase: 'running' }
  | { phase: 'done'; result: TestExportResultView }
  | { phase: 'failed'; error: TelemetryErrorView };

/** Turns a self-test answer into a headline and the checks behind it. */
export function describeTestExportResult(result: OtelTestExportResponse): TestExportResultView {
  const allSpans = result.exportedSpans >= result.expectedSpans;
  const error = typeof result.error === 'string' && result.error.length > 0 ? result.error : null;
  return {
    ok: result.ok,
    headline: result.ok
      ? 'Test export succeeded'
      : `Test export failed${error !== null ? `: ${error}` : ''}`,
    checks: [
      {
        key: 'accepted',
        label: result.accepted ? 'Collector accepted the export' : 'Collector did not accept',
        passed: result.accepted,
      },
      {
        key: 'spans',
        label: `${formatCount(result.exportedSpans)} of ${formatCount(result.expectedSpans)} spans exported`,
        passed: allSpans,
      },
      {
        key: 'canary',
        label: result.canaryReplaced
          ? 'Secret shield replaced the canary secret'
          : 'Canary secret was NOT replaced',
        passed: result.canaryReplaced,
      },
      {
        key: 'dropped',
        label:
          result.droppedItems > 0
            ? `${formatCount(result.droppedItems)} items dropped`
            : 'No items dropped',
        passed: result.droppedItems === 0,
      },
    ],
    spansText: `${formatCount(result.exportedSpans)} of ${formatCount(result.expectedSpans)} spans exported`,
    exportedMetricPoints: result.exportedMetricPoints,
    droppedItems: result.droppedItems,
    canaryRedactions: result.canaryRedactions,
    traceId: result.traceId,
    endpoint: result.endpoint,
    preset: result.preset,
    error,
  };
}

// =============================================================================
// Errors
// =============================================================================

/** A readable failure of either endpoint. */
export interface TelemetryErrorView {
  /** HTTP status, or null for a transport failure. */
  status: number | null;
  title: string;
  message: string;
  /**
   * Whether re-reading the status can fix this. Authorization and a missing
   * endpoint do not change between polls, so the view stops polling on them.
   */
  retryable: boolean;
}

/**
 * The server's own explanation: the problem's `detail`, else its `title`,
 * else the error message. Reads the shape duck-typed, so an `ApiClientError`
 * from any copy of the REST client module is understood.
 */
function serverDetail(error: unknown): string | null {
  if (typeof error !== 'object' || error === null) return null;
  const apiError = (error as { apiError?: { detail?: unknown; title?: unknown } }).apiError;
  if (apiError && typeof apiError.detail === 'string' && apiError.detail.length > 0) {
    return apiError.detail;
  }
  if (apiError && typeof apiError.title === 'string' && apiError.title.length > 0) {
    return apiError.title;
  }
  const message = (error as { message?: unknown }).message;
  return typeof message === 'string' && message.length > 0 ? message : null;
}

function errorStatus(error: unknown): number | null {
  if (typeof error !== 'object' || error === null) return null;
  const status = (error as { status?: unknown }).status;
  return typeof status === 'number' ? status : null;
}

const ADMIN_REQUIRED =
  'OpenTelemetry export health is available to host administrators only. Ask a host administrator to check it.';

/**
 * Maps a failure of the status read or the self-test to a readable message.
 *
 * @param error - what the client rejected with (usually an `ApiClientError`)
 * @param operation - which endpoint failed: the status codes mean different things
 */
export function describeTelemetryError(
  error: unknown,
  operation: 'status' | 'test-export',
): TelemetryErrorView {
  const status = errorStatus(error);
  const detail = serverDetail(error);
  const withDetail = (fallback: string) => detail ?? fallback;

  switch (status) {
    case 401:
      return {
        status,
        title: 'Signed out',
        message: 'Sign in again to view telemetry health.',
        retryable: false,
      };
    case 403:
      return {
        status,
        title: 'Host administrator required',
        message: ADMIN_REQUIRED,
        retryable: false,
      };
    case 404:
      return {
        status,
        title: 'Not available',
        message: 'This server does not report OpenTelemetry export health.',
        retryable: false,
      };
    default:
      break;
  }

  if (operation === 'test-export') {
    switch (status) {
      case 409:
        return {
          status,
          title: 'Test export not possible right now',
          message: withDetail(
            'No [telemetry.otel] table is configured, or a test export is already running.',
          ),
          retryable: true,
        };
      case 422:
        return {
          status,
          title: 'The configured table cannot export',
          message: withDetail('The [telemetry.otel] table is not valid.'),
          retryable: true,
        };
      case 400:
        return {
          status,
          title: 'Invalid test export request',
          message: withDetail('The server rejected the request.'),
          retryable: true,
        };
      default:
        break;
    }
  }

  if (status === null) {
    return {
      status,
      title: 'Server unreachable',
      message: withDetail('The request did not reach the server.'),
      retryable: true,
    };
  }
  return {
    status,
    title: `Request failed (HTTP ${status})`,
    message: withDetail('The server could not complete the request.'),
    retryable: true,
  };
}
