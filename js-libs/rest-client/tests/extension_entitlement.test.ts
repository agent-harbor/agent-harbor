/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Per-Extension SKU catalog + entitlement + checkout client methods (PM1/PM2).
 * Asserts the fetch URL / method / body / transport for each method, mirroring
 * the D9/D10 marketplace + extras client tests.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { ExtensionSku, EntitlementCheck, CheckoutSessionResponse } from '../src/types.js';

function jsonResponse(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });
}

describe('test_rest_client_extra_entitlement', () => {
  it('lists the paid Extension SKU catalog via GET /catalog/extras', async () => {
    const catalog: ExtensionSku[] = [
      {
        id: 'extra-figma-pro',
        name: 'Figma Pro',
        description: 'Figma design-context integration.',
        unit: 'seat/month',
        priceCents: 1500,
        selfServe: true,
      },
    ];
    const fetchMock = vi.fn(async () => jsonResponse(catalog));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.listExtensionCatalog();

    expect(response).toEqual(catalog);
    expect(response[0]?.priceCents).toBe(1500);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/catalog/extras',
      expect.objectContaining({ headers: expect.any(Object) }),
    );
    // A plain catalog read is a GET (no explicit method override).
    const [, init] = fetchMock.mock.calls[0]!;
    expect((init as RequestInit).method).toBeUndefined();
  });

  it('checks an entitlement via GET /orgs/:org/entitlements/:sku over the cookie session', async () => {
    const check: EntitlementCheck = {
      sku: 'extra-figma-pro',
      entitled: false,
      state: 'none',
      reason: 'no entitlement record for this org and sku',
    };
    const fetchMock = vi.fn(async () => jsonResponse(check));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.getEntitlement('org-7', 'extra-figma-pro');

    expect(response).toEqual(check);
    expect(response.entitled).toBe(false);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/orgs/org-7/entitlements/extra-figma-pro',
      expect.objectContaining({ credentials: 'include' }),
    );
    // A safe GET carries no method override.
    const [, init] = fetchMock.mock.calls[0]!;
    expect((init as RequestInit).method).toBeUndefined();
  });

  it('percent-encodes the org id and sku path segments', async () => {
    const fetchMock = vi.fn(async () =>
      jsonResponse({ sku: 'a/b', entitled: true, state: 'active' }),
    );
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await client.getEntitlement('org/1', 'extra/slash');

    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/orgs/org%2F1/entitlements/extra%2Fslash',
      expect.objectContaining({ credentials: 'include' }),
    );
  });

  it('creates an Extension checkout via POST /orgs/:org/extensions/:sku/checkout (cookie session, no body)', async () => {
    const session: CheckoutSessionResponse = {
      url: 'https://checkout.stripe.test/extra-figma-pro',
      sessionId: 'cs_test_1',
    };
    const fetchMock = vi.fn(async () => jsonResponse(session));
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.createExtensionCheckout('org-7', 'extra-figma-pro');

    expect(response).toEqual(session);
    expect(response.url).toBe('https://checkout.stripe.test/extra-figma-pro');
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/orgs/org-7/extras/extra-figma-pro/checkout',
      expect.objectContaining({ method: 'POST', credentials: 'include' }),
    );
  });
});
