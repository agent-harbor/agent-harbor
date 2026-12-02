/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { ExtensionsListResponse, ExtensionsMutationResponse } from '../src/types.js';

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('test_rest_client_extras_management', () => {
  it('lists the effective default set and installed store', async () => {
    const listResponse: ExtensionsListResponse = {
      default: ['figma', 'playwright'],
      installed: ['figma'],
      clamped: ['playwright'],
    };
    const fetchMock = vi.fn(async () => jsonResponse(listResponse));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.listExtensions();

    expect(response).toEqual(listResponse);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/extensions',
      expect.objectContaining({ headers: expect.any(Object) }),
    );
    // A plain list is a GET (no explicit method override).
    const [, init] = fetchMock.mock.calls[0]!;
    expect((init as RequestInit).method).toBeUndefined();
  });

  it('adds an Extension to the default set via POST /extras', async () => {
    const mutation: ExtensionsMutationResponse = {
      scope: 'user',
      reference: 'figma',
      default: ['figma'],
      floorWarning: 'privileged Extension added at an untrusted scope',
    };
    const fetchMock = vi.fn(async () => jsonResponse(mutation));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.addExtra({ name: 'figma' });

    expect(response).toEqual(mutation);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/extensions',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({ name: 'figma' }),
      }),
    );
  });

  it('removes an Extension via DELETE /extras/{name} with scope + purge query', async () => {
    const mutation: ExtensionsMutationResponse = {
      scope: 'repo',
      reference: 'figma',
      default: [],
    };
    const fetchMock = vi.fn(async () => jsonResponse(mutation));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.removeExtra('figma', { scope: 'repo', purge: true });

    expect(response).toEqual(mutation);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/extensions/figma?scope=repo&purge=true',
      expect.objectContaining({ method: 'DELETE' }),
    );
  });

  it('removes an Extension with the default user scope when no options are given', async () => {
    const mutation: ExtensionsMutationResponse = {
      scope: 'user',
      reference: 'playwright',
      default: [],
    };
    const fetchMock = vi.fn(async () => jsonResponse(mutation));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await client.removeExtra('playwright');

    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/extensions/playwright',
      expect.objectContaining({ method: 'DELETE' }),
    );
  });

  it('percent-encodes the Extension name in the info endpoint', async () => {
    const fetchMock = vi.fn(async () =>
      jsonResponse({
        name: 'org/figma',
        version: '1.0.0',
        description: 'Figma design bridge',
        privileged: true,
        contentAddress: 'blake3:abcd',
      }),
    );
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const info = await client.getExtra('org/figma');

    expect(info.name).toBe('org/figma');
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/extensions/org%2Ffigma',
      expect.objectContaining({ headers: expect.any(Object) }),
    );
  });
});
