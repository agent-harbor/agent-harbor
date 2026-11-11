/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Unit tests of the telemetry-health view model (OpenTelemetry M5). The inputs
 * are status and self-test documents in the exact wire shape the server serves
 * (`__fixtures__/telemetry-health.ts`) and real `ApiClientError`s built from
 * RFC 7807 problem responses, so nothing is stood in for: the view model is a
 * pure function of those documents and the viewer's clock.
 */

import { describe, expect, it } from 'vitest';

import { ApiClientError } from '@agent-harbor/rest-client';
import {
  FIXTURE_NOW_MS,
  telemetryStatusFixture,
  testExportSuccessFixture,
  unconfiguredStatusFixture,
} from './__fixtures__/telemetry-health.js';
import {
  buildTelemetryHealthView,
  describeTelemetryError,
  describeTestExportResult,
  dropReasonLabel,
  formatAge,
  formatCount,
  processName,
} from './telemetry-health-vm.js';

function problem(status: number, detail: string): Promise<ApiClientError> {
  return ApiClientError.fromResponse(
    new Response(JSON.stringify({ type: 'about:blank', title: 'Problem', status, detail }), {
      status,
      headers: { 'Content-Type': 'application/problem+json' },
    }),
  );
}

describe('buildTelemetryHealthView', () => {
  it('shows the configured table and the totals', () => {
    const view = buildTelemetryHealthView(telemetryStatusFixture(), FIXTURE_NOW_MS);
    expect(view.configured).toEqual({
      kind: 'configured',
      enabled: true,
      preset: 'langfuse',
      protocol: 'otlp-http',
      endpoint: 'https://cloud.langfuse.com/api/public/otel',
      source: 'configuration',
      error: null,
    });
    expect(view.totals.exportedSpans).toBe(1991);
    expect(view.totals.redactionsApplied).toBe(7);
  });

  it('orders processes active first, then stale, then by component and pid', () => {
    const view = buildTelemetryHealthView(telemetryStatusFixture(), FIXTURE_NOW_MS);
    expect(view.processes.map(p => p.key)).toEqual([
      'ah-server:1001:0',
      'llm-api-proxy:4242:0',
      'ah-recorder:5150:0',
    ]);
    const proxy = view.processes[1]!;
    expect(proxy.name).toBe('LLM API proxy (pid 4242)');
    expect(proxy.queueFillPercent).toBe(0);
    expect(proxy.lastReportText).toBe('updated 5 s ago');
    expect(proxy.drops.map(d => [d.signalLabel, d.reasonLabel, d.count])).toEqual([
      ['spans', 'queue full', 7],
      ['metric points', 'collector rejected or unreachable', 2],
    ]);
  });

  it('raises a drop alert per dropping process and a stale alert per stale process', () => {
    const view = buildTelemetryHealthView(telemetryStatusFixture(), FIXTURE_NOW_MS);
    expect(view.hasDrops).toBe(true);
    expect(view.staleCount).toBe(1);
    expect(view.alerts.map(a => [a.kind, a.severity, a.message])).toEqual([
      ['dropped', 'warning', 'LLM API proxy (pid 4242) dropped 9 items'],
      ['stale', 'warning', 'Recorder (pid 5150) stopped reporting (last report 3 min ago)'],
    ]);
    expect(view.alerts[0]!.drops).toHaveLength(2);
  });

  it('still alerts on dropped totals when no listed process reports the drops', () => {
    const status = telemetryStatusFixture();
    status.processes = status.processes.filter(p => p.droppedItems === 0);
    status.totals.droppedItems = 1;
    const view = buildTelemetryHealthView(status, FIXTURE_NOW_MS);
    expect(view.hasDrops).toBe(true);
    expect(view.alerts.find(a => a.kind === 'dropped')?.message).toBe(
      '1 telemetry item was dropped',
    );
  });

  it('puts a table that cannot export first, as an error', () => {
    const status = telemetryStatusFixture();
    status.configured!.error = 'credential variable LANGFUSE_SECRET_KEY is not set';
    const view = buildTelemetryHealthView(status, FIXTURE_NOW_MS);
    expect(view.configured.kind === 'configured' && view.configured.error).toBe(
      'credential variable LANGFUSE_SECRET_KEY is not set',
    );
    expect(view.alerts[0]).toMatchObject({
      kind: 'config-error',
      severity: 'error',
      message:
        'The configured export table cannot export: credential variable LANGFUSE_SECRET_KEY is not set',
    });
  });

  it('notes a disabled table without raising a warning', () => {
    const status = telemetryStatusFixture();
    status.configured!.enabled = false;
    const view = buildTelemetryHealthView(status, FIXTURE_NOW_MS);
    expect(view.alerts[0]).toMatchObject({ kind: 'disabled', severity: 'info' });
  });

  it('reports a server without a table as not configured, with no alerts', () => {
    const view = buildTelemetryHealthView(unconfiguredStatusFixture(), FIXTURE_NOW_MS);
    expect(view.configured).toEqual({ kind: 'not-configured' });
    expect(view.processes).toEqual([]);
    expect(view.alerts).toEqual([]);
    expect(view.hasDrops).toBe(false);
  });
});

describe('formatting', () => {
  it('formats counts with separators and ages in the coarsest readable unit', () => {
    expect(formatCount(1234567)).toBe('1,234,567');
    expect(formatCount(Number.NaN)).toBe('—');
    expect(formatAge(1_000, 1_500)).toBe('just now');
    expect(formatAge(10_000, 1_000)).toBe('just now');
    expect(formatAge(0, 42_000)).toBe('42 s ago');
    expect(formatAge(0, 3 * 3_600_000)).toBe('3 h ago');
    expect(formatAge(0, 72 * 3_600_000)).toBe('3 d ago');
  });

  it('labels instances and unknown wire values readably', () => {
    expect(processName({ component: 'ah-cli', pid: 7, instance: 2 })).toBe('CLI (pid 7 #2)');
    expect(processName({ component: 'future-component', pid: 7, instance: 0 })).toBe(
      'future-component (pid 7)',
    );
    expect(dropReasonLabel('rate_limited')).toBe('rate limited');
  });
});

describe('describeTestExportResult', () => {
  it('passes every check for a clean self-test', () => {
    const view = describeTestExportResult(testExportSuccessFixture());
    expect(view.ok).toBe(true);
    expect(view.headline).toBe('Test export succeeded');
    expect(view.spansText).toBe('3 of 3 spans exported');
    expect(view.checks.every(c => c.passed)).toBe(true);
    expect(view.traceId).toBe('0af7651916cd43dd8448eb211c80319c');
    expect(view.error).toBeNull();
  });

  it('fails the checks that did not hold and carries the server error', () => {
    const view = describeTestExportResult({
      ...testExportSuccessFixture(),
      ok: false,
      accepted: false,
      canaryReplaced: false,
      exportedSpans: 1,
      droppedItems: 2,
      error: 'collector answered 401',
    });
    expect(view.headline).toBe('Test export failed: collector answered 401');
    expect(view.checks.filter(c => !c.passed).map(c => c.key)).toEqual([
      'accepted',
      'spans',
      'canary',
      'dropped',
    ]);
    expect(view.spansText).toBe('1 of 3 spans exported');
  });
});

describe('describeTelemetryError', () => {
  it('explains 403 as needing a host administrator and stops retrying', async () => {
    const error = describeTelemetryError(await problem(403, 'forbidden'), 'status');
    expect(error.title).toBe('Host administrator required');
    expect(error.message).toContain('host administrators only');
    expect(error.retryable).toBe(false);
  });

  it('shows the server explanation for 409 and 422 self-test refusals', async () => {
    const conflict = describeTelemetryError(
      await problem(409, 'a test export is already running'),
      'test-export',
    );
    expect(conflict).toMatchObject({
      status: 409,
      title: 'Test export not possible right now',
      message: 'a test export is already running',
    });

    const invalid = describeTelemetryError(
      await problem(422, 'environment variable LANGFUSE_SECRET_KEY is not set'),
      'test-export',
    );
    expect(invalid).toMatchObject({
      status: 422,
      title: 'The configured table cannot export',
      message: 'environment variable LANGFUSE_SECRET_KEY is not set',
    });
  });

  it('falls back to a generic message when the problem has no detail', () => {
    const conflict = describeTelemetryError(new ApiClientError('', 409), 'test-export');
    expect(conflict.message).toBe(
      'No [telemetry.otel] table is configured, or a test export is already running.',
    );
  });

  it('reports a transport failure as unreachable and retryable', () => {
    const error = describeTelemetryError(new TypeError('Failed to fetch'), 'status');
    expect(error).toEqual({
      status: null,
      title: 'Server unreachable',
      message: 'Failed to fetch',
      retryable: true,
    });
  });

  it('treats a missing endpoint as not available', async () => {
    const error = describeTelemetryError(await problem(404, 'not found'), 'status');
    expect(error.title).toBe('Not available');
    expect(error.retryable).toBe(false);
  });
});
