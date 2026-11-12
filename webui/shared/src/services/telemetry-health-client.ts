/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * REST client for the OpenTelemetry export-health endpoints (OpenTelemetry
 * campaign M5):
 *
 * - `GET  /api/v1/telemetry/otel/status`      — the configured export table,
 *   per-process exporter health and installation-wide totals;
 * - `POST /api/v1/telemetry/otel/test-export` — a server-run self-test that
 *   sends a canary trace through the configured table and reports what the
 *   exporter accepted.
 *
 * Both endpoints are host-administrator only. Neither request nor response
 * carries a credential: the server never returns the exporter's headers or
 * tokens, and this client never sends any.
 *
 * Like `scheduled-tasks-client.ts` this is a thin `fetch` wrapper beside the
 * shared `@agent-harbor/rest-client`, so the WebUI can call the endpoints
 * without the generated client knowing them. It keeps that client's transport
 * contract: cookies are sent (`credentials: 'include'`), mutating requests echo
 * the CSRF cookie in the CSRF header, and a non-2xx answer rejects with the
 * same `ApiClientError` (RFC 7807 problem details parsed into `apiError`), so
 * callers handle errors exactly as they do for every other REST call.
 * https://www.rfc-editor.org/rfc/rfc7807
 */

import { ApiClientError, CSRF_COOKIE_NAME, CSRF_HEADER, readCookie } from '../api.js';

// =============================================================================
// Wire types (camelCase JSON, mirrors the server's status/test-export DTOs)
// =============================================================================

/** The OpenTelemetry signal an exporter counter refers to. */
export type OtelExportSignal = 'spans' | 'metrics';

/** Why an exporter dropped telemetry items instead of exporting them. */
export type OtelDropReason = 'queue_full' | 'timeout' | 'upstream_error';

/**
 * Liveness of one exporting process: `active` reported recently, `stale`
 * stopped reporting without saying goodbye, `stopped` shut down cleanly.
 */
export type OtelExporterState = 'active' | 'stale' | 'stopped';

/** The server's configured `[telemetry.otel]` table, as the server resolved it. */
export interface OtelConfiguredExport {
  enabled: boolean;
  preset: string;
  protocol: string;
  endpoint: string;
  /** Where the table came from (configuration file, environment, …). */
  source: string;
  /** Why the table cannot export; absent when the table is usable. */
  error?: string;
}

/** Dropped-item count for one `(signal, reason)` pair. */
export interface OtelDroppedCount {
  signal: OtelExportSignal;
  reason: OtelDropReason;
  count: number;
}

/** Health of one process that runs an OpenTelemetry exporter. */
export interface OtelExporterProcess {
  /** `ah-server`, `ah-recorder`, `llm-api-proxy`, `ah-cli`, `ah-server-test-export`. */
  component: string;
  pid: number;
  instance: number;
  preset: string;
  protocol: string;
  endpoint: string;
  startedAtUnixMs: number;
  updatedAtUnixMs: number;
  state: OtelExporterState;
  queueDepth: number;
  maxQueueSize: number;
  exportedSpans: number;
  exportedMetricPoints: number;
  droppedItems: number;
  dropped: OtelDroppedCount[];
  /** Secret-shield redactions applied to exported attributes. */
  redactionsApplied: number;
}

/** Installation-wide sums over every reported process. */
export interface OtelExportTotals {
  activeExporters: number;
  queueDepth: number;
  exportedSpans: number;
  exportedMetricPoints: number;
  droppedItems: number;
  redactionsApplied: number;
}

/** `GET /api/v1/telemetry/otel/status` response. */
export interface OtelStatusResponse {
  /** Absent when no `[telemetry.otel]` table is configured. */
  configured?: OtelConfiguredExport;
  processes: OtelExporterProcess[];
  totals: OtelExportTotals;
}

/** `POST /api/v1/telemetry/otel/test-export` request body. */
export interface OtelTestExportRequest {
  /** How long the server waits for the export to complete (1–60 s). */
  timeoutSecs?: number;
}

/** `POST /api/v1/telemetry/otel/test-export` response. */
export interface OtelTestExportResponse {
  ok: boolean;
  /** Whether the collector accepted the export. */
  accepted: boolean;
  /** Whether the secret shield replaced the canary secret before export. */
  canaryReplaced: boolean;
  endpoint: string;
  preset: string;
  exportedSpans: number;
  expectedSpans: number;
  exportedMetricPoints: number;
  droppedItems: number;
  canaryRedactions: number;
  traceId: string;
  /** Present when `ok` is false. */
  error?: string;
}

// =============================================================================
// Client
// =============================================================================

export interface TelemetryHealthClientOptions {
  /**
   * Base URL of the REST API including the version segment (e.g.
   * `/api/v1`). A trailing slash is stripped.
   */
  baseUrl: string;
  /** Optional fetch (defaults to `globalThis.fetch`), e.g. the auth-aware one. */
  fetch?: typeof fetch;
}

/** Path of the status endpoint, relative to the versioned API base. */
const OTEL_STATUS_PATH = '/telemetry/otel/status';
/** Path of the self-test endpoint, relative to the versioned API base. */
const OTEL_TEST_EXPORT_PATH = '/telemetry/otel/test-export';

/** Thin client for the OpenTelemetry export-health endpoints. */
export class TelemetryHealthClient {
  private readonly baseUrl: string;
  private readonly fetchFn: typeof fetch;

  constructor(options: TelemetryHealthClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/$/, '');
    const baseFetch = options.fetch ?? globalThis.fetch;
    if (!baseFetch) {
      throw new Error('TelemetryHealthClient: no fetch implementation available');
    }
    // Preserve fetch's window context: wrap to avoid "Illegal invocation".
    this.fetchFn = (...args: Parameters<typeof fetch>) => baseFetch(...args);
  }

  /**
   * Reads the exporter health document. Rejects with `ApiClientError` on a
   * non-2xx answer (401/403 for a caller who is not a host administrator).
   */
  getStatus(signal?: AbortSignal): Promise<OtelStatusResponse> {
    return this.requestJson<OtelStatusResponse>(OTEL_STATUS_PATH, {
      method: 'GET',
      ...(signal ? { signal } : {}),
    });
  }

  /**
   * Runs the server-side export self-test. Rejects with `ApiClientError` on a
   * non-2xx answer: 403 not a host administrator, 409 no table configured or a
   * self-test already running, 422 the table cannot export, 400 a bad timeout.
   */
  runTestExport(
    request: OtelTestExportRequest = {},
    signal?: AbortSignal,
  ): Promise<OtelTestExportResponse> {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    // The server's cookie-session CSRF guard requires the double-submit token
    // on every mutating request, exactly as the shared REST client sends it.
    const csrf = readCookie(CSRF_COOKIE_NAME);
    if (csrf) headers[CSRF_HEADER] = csrf;
    return this.requestJson<OtelTestExportResponse>(OTEL_TEST_EXPORT_PATH, {
      method: 'POST',
      headers,
      body: JSON.stringify(request),
      ...(signal ? { signal } : {}),
    });
  }

  private async requestJson<T>(path: string, init: RequestInit): Promise<T> {
    const response = await this.fetchFn(`${this.baseUrl}${path}`, {
      ...init,
      credentials: 'include',
      headers: { Accept: 'application/json', ...(init.headers as Record<string, string>) },
    });
    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }
    const text = await response.text();
    try {
      return JSON.parse(text) as T;
    } catch {
      // A 2xx body that is not JSON means something other than the API
      // answered (an SPA fallback, a proxy page); say so instead of throwing a
      // bare SyntaxError.
      throw ApiClientError.fromNonJsonBody(response, text);
    }
  }
}
