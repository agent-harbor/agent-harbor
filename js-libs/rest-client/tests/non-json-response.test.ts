/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Tests for what the client reports when the API endpoint answers with
 * something other than JSON.
 *
 * This is the single most common deployment fault and it used to be the least
 * legible one. A CDN that serves the SPA shell for unknown paths (Cloudflare
 * Pages does) answers a mistyped or stale API path with `200 text/html`, and a
 * proxy or sign-in redirect answers with an HTML error page. The old behaviour
 * was a bare `SyntaxError: Unexpected token '<'` on success, or the message
 * "Network Error: Unauthorized" on failure — neither of which says that the
 * request never reached the API.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import { ApiClientError, isNonJsonResponseError } from '../src/errors.js';

const SPA_SHELL =
  '<!DOCTYPE html><html><head><title>Agent Harbor</title></head><body></body></html>';

function htmlResponse(status: number, body = SPA_SHELL): Response {
  return new Response(body, {
    status,
    statusText: status === 401 ? 'Unauthorized' : 'OK',
    headers: { 'Content-Type': 'text/html; charset=utf-8' },
  });
}

function clientWith(response: () => Response): ApiClient {
  return new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: vi.fn(async () => response()) as unknown as typeof fetch,
  });
}

describe('non-JSON API responses', () => {
  it('reports an HTML body served in place of a successful JSON response', async () => {
    const client = clientWith(() => htmlResponse(200));

    const error = await client.listSessions().catch((thrown: unknown) => thrown);

    expect(error).toBeInstanceOf(ApiClientError);
    expect(isNonJsonResponseError(error)).toBe(true);
    const message = (error as ApiClientError).message;
    // Names what arrived...
    expect(message).toContain('text/html');
    // ...why that is expected to happen...
    expect(message).toContain('SPA fallback route');
    // ...and quotes the body so the reader can recognise the page.
    expect(message).toContain('<!DOCTYPE html>');
  });

  it('reports an HTML error page served for a failed request', async () => {
    const client = clientWith(() => htmlResponse(401));

    const error = (await client
      .listSessions()
      .catch((thrown: unknown) => thrown)) as ApiClientError;

    expect(error.status).toBe(401);
    expect(isNonJsonResponseError(error)).toBe(true);
    expect(error.isUnauthorized()).toBe(true);
    // The old wording for this case was the unhelpful "Network Error: Unauthorized".
    expect(error.message).not.toBe('Network Error: Unauthorized');
    expect(error.message).toContain('text/html');
  });

  it('leaves a JSON error body reported exactly as the API wrote it', async () => {
    const client = clientWith(
      () =>
        new Response(
          JSON.stringify({
            type: 'https://agent-harbor.com/problems/unauthorized',
            title: 'Unauthorized',
            status: 401,
            detail: 'Authentication required',
          }),
          { status: 401, headers: { 'Content-Type': 'application/json' } },
        ),
    );

    const error = (await client
      .listSessions()
      .catch((thrown: unknown) => thrown)) as ApiClientError;

    expect(error.message).toBe('Unauthorized: Authentication required');
    expect(error.status).toBe(401);
    expect(isNonJsonResponseError(error)).toBe(false);
  });

  it('keeps the generic wording for a failure with no body', async () => {
    const client = clientWith(() => new Response('', { status: 502, statusText: 'Bad Gateway' }));

    const error = (await client
      .listSessions()
      .catch((thrown: unknown) => thrown)) as ApiClientError;

    expect(error.message).toBe('Network Error: Bad Gateway');
    expect(isNonJsonResponseError(error)).toBe(false);
  });

  it('still treats an empty successful body as no content rather than a parse failure', async () => {
    const client = clientWith(() => new Response('', { status: 200 }));

    // `listSessions` normalizes an empty-bodied 200 into an empty listing; the
    // point here is that the guarded parse did not turn it into an error.
    await expect(client.listSessions()).resolves.toMatchObject({ items: [], total: 0 });
  });
});
