/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { MarketplaceBrowseResponse } from '../src/types.js';

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

const catalog: MarketplaceBrowseResponse = {
  registry: '/srv/market',
  extensions: [
    {
      name: 'figma-wireframing',
      versions: ['1.0.0', '1.2.0'],
      latestVersion: '1.2.0',
      publisherId: 'metacraft',
      description: 'design bridge',
      privileged: true,
      contentAddress: 'blake3:abcd',
      skills: ['skills/figma.md'],
      mcpServers: [{ name: 'figma', transport: 'http', url: 'https://mcp.figma.com' }],
      credentials: [
        {
          name: 'figma-key',
          kind: 'api_key',
          scopes: ['figma:read'],
          injectAs: 'env:FIGMA_API_KEY',
        },
      ],
      plugins: ['figma-plugin'],
    },
  ],
};

describe('test_rest_client_marketplace_browse', () => {
  it('browses the marketplace catalog with a registry + search term', async () => {
    const fetchMock = vi.fn(async () => jsonResponse(catalog));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.browseMarketplace({ registry: '/srv/market', q: 'figma' });

    expect(response).toEqual(catalog);
    // The capability-audit surface a reviewer inspects survives the round-trip.
    expect(response.extensions?.[0]?.mcpServers?.[0]?.url).toBe('https://mcp.figma.com');
    expect(response.extensions?.[0]?.credentials?.[0]?.scopes).toEqual(['figma:read']);
    expect(response.extensions?.[0]?.plugins).toEqual(['figma-plugin']);

    // The registry + q are sent as query params on a GET (no method override).
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/marketplace/extensions?registry=%2Fsrv%2Fmarket&q=figma',
      expect.objectContaining({ headers: expect.any(Object) }),
    );
    const [, init] = fetchMock.mock.calls[0]!;
    expect((init as RequestInit).method).toBeUndefined();
  });

  it('omits the query string entirely when no options are given', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ registry: '', extensions: [] }));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await client.browseMarketplace();

    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/marketplace/extensions',
      expect.objectContaining({ headers: expect.any(Object) }),
    );
  });
});
