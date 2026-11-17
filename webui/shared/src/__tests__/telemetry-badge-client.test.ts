/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Unit tests of the telemetry badge settings REST client.
 *
 * Mock justification: the client's whole job is the HTTP exchange (path,
 * method, body, CSRF header, problem-details parsing), and the unit-test run
 * has no Agent Harbor server to talk to. The client takes its `fetch` by
 * injection, so these tests pass a recording function that answers with real
 * `Response` objects; the response parsing and error construction under test
 * are the production code paths. The exchange with the real server is
 * covered by the server's own route tests (`crates/ah-rest-server`).
 */

import { afterEach, describe, expect, it } from 'vitest';

import { ApiClientError, CSRF_COOKIE_NAME, CSRF_HEADER } from '@agent-harbor/rest-client';
import { enabledBadgeFixture } from '../viewmodel/__fixtures__/telemetry-badge.js';
import { draftFromConfig, draftToConfig } from '../viewmodel/telemetry-badge-vm.js';
import { TelemetryBadgeClient } from '../services/telemetry-badge-client.js';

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

describe('TelemetryBadgeClient', () => {
  it('reads the settings from the versioned API base', async () => {
    const { fetch, calls } = recordingFetch(() => json(enabledBadgeFixture()));
    const client = new TelemetryBadgeClient({ baseUrl: '/api/v1/', fetch });
    const config = await client.getConfig();
    expect(config.handle).toBe('zah');
    expect(config.organizations).toHaveLength(3);
    expect(calls).toHaveLength(1);
    expect(calls[0]!.url).toBe('/api/v1/user/telemetry-badge-config');
    expect(calls[0]!.init.method).toBe('GET');
    expect(calls[0]!.init.credentials).toBe('include');
  });

  it('PUTs the whole configuration with the CSRF token', async () => {
    Object.defineProperty(globalThis, 'document', {
      value: { cookie: `${CSRF_COOKIE_NAME}=csrf-badge` },
      configurable: true,
    });
    const { fetch, calls } = recordingFetch(() => json(enabledBadgeFixture()));
    const client = new TelemetryBadgeClient({ baseUrl: '/api/v1', fetch });
    const body = draftToConfig(draftFromConfig(enabledBadgeFixture()));
    await client.putConfig(body);
    expect(calls[0]!.url).toBe('/api/v1/user/telemetry-badge-config');
    expect(calls[0]!.init.method).toBe('PUT');
    expect(JSON.parse(String(calls[0]!.init.body))).toEqual(body);
    const headers = calls[0]!.init.headers as Record<string, string>;
    expect(headers[CSRF_HEADER]).toBe('csrf-badge');
    expect(headers['Content-Type']).toBe('application/json');
  });

  it('rejects a refused save with the problem details', async () => {
    const { fetch } = recordingFetch(() =>
      json(
        { type: 'about:blank', title: 'Conflict', status: 409, detail: 'handle is taken' },
        409,
        'application/problem+json',
      ),
    );
    const client = new TelemetryBadgeClient({ baseUrl: '/api/v1', fetch });
    const error = await client
      .putConfig(draftToConfig(draftFromConfig(enabledBadgeFixture())))
      .catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiClientError);
    expect((error as ApiClientError).status).toBe(409);
    expect((error as ApiClientError).apiError?.detail).toBe('handle is taken');
  });

  it('says so when a 2xx answer is not JSON', async () => {
    const { fetch } = recordingFetch(
      () =>
        new Response('<html></html>', { status: 200, headers: { 'Content-Type': 'text/html' } }),
    );
    const client = new TelemetryBadgeClient({ baseUrl: '/api/v1', fetch });
    await expect(client.getConfig()).rejects.toBeInstanceOf(ApiClientError);
  });
});
