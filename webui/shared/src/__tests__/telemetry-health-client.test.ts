/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Unit tests of the telemetry-health REST client.
 *
 * Mock justification: the client's whole job is the HTTP exchange (path,
 * method, body, CSRF header, problem-details parsing), and the unit-test run
 * has no Agent Harbor server to talk to. The client takes its `fetch` by
 * injection, so these tests pass a recording function that answers with real
 * `Response` objects; the response parsing and error construction under test
 * are the production code paths. The end-to-end exchange with the real server
 * is covered by the server's own route tests.
 */

import { afterEach, describe, expect, it } from 'vitest';

import { ApiClientError, CSRF_COOKIE_NAME, CSRF_HEADER } from '@agent-harbor/rest-client';
import {
  telemetryStatusFixture,
  testExportSuccessFixture,
} from '../viewmodel/__fixtures__/telemetry-health.js';
import { TelemetryHealthClient } from '../services/telemetry-health-client.js';

interface Recorded {
  url: string;
  init: RequestInit;
}

function recordingFetch(response: () => Response): { fetch: typeof fetch; calls: Recorded[] } {
  const calls: Recorded[] = [];
  const fn = (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    calls.push({ url: String(input), init: init ?? {} });
    return Promise.resolve(response());
  };
  return { fetch: fn as typeof fetch, calls };
}

const json = (body: unknown, status = 200, type = 'application/json') =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': type } });

afterEach(() => {
  Reflect.deleteProperty(globalThis, 'document');
});

describe('TelemetryHealthClient', () => {
  it('reads the status document from the versioned API base', async () => {
    const { fetch, calls } = recordingFetch(() => json(telemetryStatusFixture()));
    const client = new TelemetryHealthClient({ baseUrl: '/api/v1/', fetch });
    const status = await client.getStatus();
    expect(status.totals.exportedSpans).toBe(1991);
    expect(calls).toHaveLength(1);
    expect(calls[0]!.url).toBe('/api/v1/telemetry/otel/status');
    expect(calls[0]!.init.method).toBe('GET');
    expect(calls[0]!.init.credentials).toBe('include');
  });

  it('posts the self-test with its timeout and the CSRF token', async () => {
    // The CSRF helper reads `document.cookie`; the node test environment has no
    // document, so provide the one property the helper reads.
    Object.defineProperty(globalThis, 'document', {
      value: { cookie: `${CSRF_COOKIE_NAME}=tok123` },
      configurable: true,
    });
    const { fetch, calls } = recordingFetch(() => json(testExportSuccessFixture()));
    const client = new TelemetryHealthClient({ baseUrl: '/api/v1', fetch });
    const result = await client.runTestExport({ timeoutSecs: 15 });
    expect(result.ok).toBe(true);
    expect(calls[0]!.url).toBe('/api/v1/telemetry/otel/test-export');
    expect(calls[0]!.init.method).toBe('POST');
    expect(calls[0]!.init.body).toBe('{"timeoutSecs":15}');
    const headers = calls[0]!.init.headers as Record<string, string>;
    expect(headers[CSRF_HEADER]).toBe('tok123');
    expect(headers['Content-Type']).toBe('application/json');
  });

  it('rejects with the parsed problem details on a non-2xx answer', async () => {
    const { fetch } = recordingFetch(() =>
      json(
        { type: 'about:blank', title: 'Conflict', status: 409, detail: 'already running' },
        409,
        'application/problem+json',
      ),
    );
    const client = new TelemetryHealthClient({ baseUrl: '/api/v1', fetch });
    const error = await client.runTestExport().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiClientError);
    expect((error as ApiClientError).status).toBe(409);
    expect((error as ApiClientError).apiError?.detail).toBe('already running');
  });

  it('rejects a 2xx body that is not JSON instead of throwing a SyntaxError', async () => {
    const { fetch } = recordingFetch(
      () =>
        new Response('<html></html>', { status: 200, headers: { 'Content-Type': 'text/html' } }),
    );
    const client = new TelemetryHealthClient({ baseUrl: '/api/v1', fetch });
    const error = await client.getStatus().catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiClientError);
    expect((error as ApiClientError).apiError?.type).toBe('non-json-response');
  });
});
