/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Realistic OpenTelemetry export-health documents, in the exact wire shape the
 * server serves from `GET /api/v1/telemetry/otel/status` and
 * `POST /api/v1/telemetry/otel/test-export`. Shared by the view-model unit
 * tests and the WebUI panel test so both read the same contract.
 */

import type {
  OtelStatusResponse,
  OtelTestExportResponse,
} from '../../services/telemetry-health-client.js';

/** The clock the fixtures were captured at. */
export const FIXTURE_NOW_MS = 1_762_700_010_000;

/**
 * A Langfuse export with three reporting processes: a healthy server, a proxy
 * that dropped spans and metric points, and a recorder that went stale.
 */
export function telemetryStatusFixture(): OtelStatusResponse {
  const endpoint = 'https://cloud.langfuse.com/api/public/otel';
  return {
    configured: {
      enabled: true,
      preset: 'langfuse',
      protocol: 'otlp-http',
      endpoint,
      source: 'configuration',
    },
    processes: [
      {
        component: 'llm-api-proxy',
        pid: 4242,
        instance: 0,
        preset: 'langfuse',
        protocol: 'otlp-http',
        endpoint,
        startedAtUnixMs: 1_762_700_000_000,
        updatedAtUnixMs: 1_762_700_005_000,
        state: 'active',
        queueDepth: 3,
        maxQueueSize: 4096,
        exportedSpans: 120,
        exportedMetricPoints: 48,
        droppedItems: 9,
        dropped: [
          { signal: 'spans', reason: 'queue_full', count: 7 },
          { signal: 'metrics', reason: 'upstream_error', count: 2 },
        ],
        redactionsApplied: 2,
      },
      {
        component: 'ah-recorder',
        pid: 5150,
        instance: 0,
        preset: 'langfuse',
        protocol: 'otlp-http',
        endpoint,
        startedAtUnixMs: 1_762_699_000_000,
        updatedAtUnixMs: 1_762_699_830_000,
        state: 'stale',
        queueDepth: 0,
        maxQueueSize: 2048,
        exportedSpans: 31,
        exportedMetricPoints: 0,
        droppedItems: 0,
        dropped: [],
        redactionsApplied: 0,
      },
      {
        component: 'ah-server',
        pid: 1001,
        instance: 0,
        preset: 'langfuse',
        protocol: 'otlp-http',
        endpoint,
        startedAtUnixMs: 1_762_699_900_000,
        updatedAtUnixMs: 1_762_700_008_000,
        state: 'active',
        queueDepth: 1,
        maxQueueSize: 4096,
        exportedSpans: 1840,
        exportedMetricPoints: 512,
        droppedItems: 0,
        dropped: [],
        redactionsApplied: 5,
      },
    ],
    totals: {
      activeExporters: 2,
      queueDepth: 4,
      exportedSpans: 1991,
      exportedMetricPoints: 560,
      droppedItems: 9,
      redactionsApplied: 7,
    },
  };
}

/** A server with no `[telemetry.otel]` table and nothing reporting. */
export function unconfiguredStatusFixture(): OtelStatusResponse {
  return {
    processes: [],
    totals: {
      activeExporters: 0,
      queueDepth: 0,
      exportedSpans: 0,
      exportedMetricPoints: 0,
      droppedItems: 0,
      redactionsApplied: 0,
    },
  };
}

/** A self-test against a local collector that passed every check. */
export function testExportSuccessFixture(): OtelTestExportResponse {
  return {
    ok: true,
    accepted: true,
    canaryReplaced: true,
    endpoint: 'http://127.0.0.1:4318',
    preset: 'custom',
    exportedSpans: 3,
    expectedSpans: 3,
    exportedMetricPoints: 4,
    droppedItems: 0,
    canaryRedactions: 1,
    traceId: '0af7651916cd43dd8448eb211c80319c',
  };
}
