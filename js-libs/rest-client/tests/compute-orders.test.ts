/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Contract tests for the compute-order REST client wrappers
 * (`createComputeOrder` / `getComputeOrder`; FBAL-AREQ9 of
 * `specs/Fleet-Balance/Compute-Remedies.md` § 7).
 *
 * The routes are those registered in `crates/ah-rest-server/src/server.rs`
 * (`/compute-orders`, `/compute-orders/:id`); the shapes are the schemas of
 * `public-repo/api/openapi.json` generated from
 * `crates/ah-rest-api-contract/src/compute_orders.rs`. The first group checks
 * the request line (method, path, body) the client sends and that a refusal
 * reaches the caller; the second checks fully populated documents typed with
 * the client's own types against the generated schemas, so a renamed,
 * misspelled or missing field on either side fails here rather than against a
 * live server. Vendors are `example.test` and every price is invented.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import { ApiClientError } from '../src/errors.js';
import type { ComputeOrder, CreateComputeOrder } from '../src/types.js';

interface Recorded {
  url: string;
  method: string;
  body: unknown;
}

function clientRecording(
  response: unknown,
  status = 200,
): { client: ApiClient; calls: Recorded[] } {
  const calls: Recorded[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({
      url: typeof input === 'string' ? input : input.toString(),
      method: init?.method ?? 'GET',
      body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
    });
    return new Response(JSON.stringify(response), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  const client = new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as typeof fetch,
  });
  return { client, calls };
}

const MACHINE = { os: 'linux', arch: 'x86_64', minCpuCores: 64, minMemoryGib: 256 };

const FULL_CREATE: CreateComputeOrder = {
  recommendation: {
    reviewId: 'review-1',
    kind: 'lease',
    vendor: { name: 'Vendor One', site: 'shop.vendor-one.example.test' },
    currency: 'EUR',
    lines: [
      {
        description: 'Server X, 64 cores',
        quantity: 2,
        unitPriceMinor: 400000,
        priceSource: 'listing https://shop.vendor-one.example.test/server-x',
        priceAsOf: '2026-11-10',
        expect: MACHINE,
      },
    ],
    contract: true,
    checkoutUrl: 'https://shop.vendor-one.example.test/checkout',
    paymentMethod: 'virtual-card-1',
    confirmationUrl: 'https://shop.vendor-one.example.test/done',
  },
  expiresAt: '2026-11-20T10:00:00.000Z',
  sessionId: 'session-1',
  taskId: 'task-1',
};

/** A lease a session holding both `pay` and `sign` covered: pending its window. */
const FULL_ORDER: ComputeOrder = {
  request: {
    id: '42',
    status: 'pending',
    category: 'spend.approve',
    step: {
      kind: 'payment',
      summary: 'Order from Vendor One: 1 line(s), 800000 minor units of EUR',
      counterparty: 'Vendor One',
      details: [{ label: 'order', value: 'lease from vendor one' }],
      site: 'shop.vendor-one.example.test',
      amountMinor: 800000,
      currency: 'EUR',
    },
    createdAt: '2026-11-13T10:00:00.000Z',
    pendingGrant: {
      grantId: 'grant-pay',
      capability: 'pay',
      runsAt: '2026-11-13T10:05:00.000Z',
      alsoGrantIds: ['grant-sign'],
    },
    alsoCoveredBy: ['grant-sign'],
    audit: [],
    links: {
      self: '/api/v1/approval-requests/42',
      decision: '/api/v1/approval-requests/42/decision',
      withdraw: '/api/v1/approval-requests/42/withdraw',
    },
  },
  order: {
    reviewId: 'review-1',
    kind: 'lease',
    vendor: { name: 'Vendor One', site: 'shop.vendor-one.example.test' },
    currency: 'EUR',
    lines: [
      {
        description: 'Server X, 64 cores',
        quantity: 2,
        unitPriceMinor: 400000,
        lineTotalMinor: 800000,
        priceSource: 'listing https://shop.vendor-one.example.test/server-x',
        priceAsOf: '2026-11-10',
        expect: MACHINE,
      },
    ],
    totalMinor: 800000,
    delivery: [{ label: 'Recipient', value: 'Example Receiving Desk' }],
    hosting: [{ label: 'Facility', value: 'Example Colo Hall 1' }],
    document: 'compute-acquisition.md',
    expiresAt: '2026-11-20T10:00:00.000Z',
    requires: ['spend.approve', 'legal.approve'],
    verification: {
      matches: [{ executorId: 'executor-1', line: 0, at: '2026-11-14T10:00:00.000Z' }],
      verifiedAt: '2026-11-14T10:00:00.000Z',
    },
  },
};

describe('test_rest_client_compute_order_wrappers', () => {
  it('posts the recommendation to /compute-orders with camelCase fields', async () => {
    const { client, calls } = clientRecording(FULL_ORDER);
    await expect(client.createComputeOrder(FULL_CREATE)).resolves.toEqual(FULL_ORDER);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toEqual({
      url: 'http://localhost:8080/api/v1/compute-orders',
      method: 'POST',
      body: FULL_CREATE,
    });
  });

  it('reads an order from /compute-orders/{id}, encoding the id', async () => {
    const { client, calls } = clientRecording(FULL_ORDER);
    await client.getComputeOrder('42');
    await client.getComputeOrder('a/b c');
    expect(calls[0]).toMatchObject({
      url: 'http://localhost:8080/api/v1/compute-orders/42',
      method: 'GET',
      body: undefined,
    });
    expect(calls[1]?.url).toBe('http://localhost:8080/api/v1/compute-orders/a%2Fb%20c');
  });

  it('passes the grants that cover a lease through to the caller', async () => {
    const { client } = clientRecording(FULL_ORDER);
    const order = await client.getComputeOrder('42');
    expect(order.request.pendingGrant?.alsoGrantIds).toEqual(['grant-sign']);
    expect(order.request.alsoCoveredBy).toEqual(['grant-sign']);
    expect(order.order.requires).toEqual(['spend.approve', 'legal.approve']);
  });

  it('surfaces the server refusing an order without an acquisition document (409)', async () => {
    const { client } = clientRecording(
      { error: 'conflict', message: 'no compute acquisition document is configured' },
      409,
    );
    const error = (await client
      .createComputeOrder(FULL_CREATE)
      .catch((thrown: unknown) => thrown)) as ApiClientError;
    expect(error).toBeInstanceOf(ApiClientError);
    expect(error.status).toBe(409);
  });

  it('surfaces a refused recommendation (400)', async () => {
    const { client } = clientRecording(
      { error: 'bad_request', message: 'an order needs at least one line' },
      400,
    );
    const error = (await client
      .createComputeOrder({
        ...FULL_CREATE,
        recommendation: { ...FULL_CREATE.recommendation, lines: [] },
      })
      .catch((thrown: unknown) => thrown)) as ApiClientError;
    expect(error).toBeInstanceOf(ApiClientError);
    expect(error.status).toBe(400);
  });
});

describe('test_rest_client_compute_order_types_match_openapi', () => {
  type Schema = {
    properties?: Record<string, unknown>;
    required?: string[];
    enum?: string[];
  };
  const spec = JSON.parse(
    readFileSync(
      fileURLToPath(new URL('../../../public-repo/api/openapi.json', import.meta.url)),
      'utf8',
    ),
  ) as { components: { schemas: Record<string, Schema> } };

  /** The fixture's keys equal the schema's properties and cover its required ones. */
  function expectKeysMatch(schemaName: string, value: object): void {
    const schema = spec.components.schemas[schemaName];
    expect(schema, `schema ${schemaName} is in openapi.json`).toBeDefined();
    const properties = Object.keys(schema?.properties ?? {}).sort();
    expect(Object.keys(value).sort(), schemaName).toEqual(properties);
    for (const required of schema?.required ?? []) {
      expect(Object.keys(value), `${schemaName}.${required} is required`).toContain(required);
    }
  }

  it('matches the generated schemas field for field', () => {
    const recommendation = FULL_CREATE.recommendation;
    const order = FULL_ORDER.order;
    expectKeysMatch('CreateComputeOrder', FULL_CREATE);
    expectKeysMatch('AcquisitionRecommendation', recommendation);
    expectKeysMatch('RecommendedLine', recommendation.lines[0]!);
    expectKeysMatch('Vendor', recommendation.vendor);
    expectKeysMatch('ExecutorExpectation', MACHINE);
    expectKeysMatch('ComputeOrder', FULL_ORDER);
    expectKeysMatch('PreparedOrder', order);
    expectKeysMatch('OrderLine', order.lines[0]!);
    expectKeysMatch('OrderVerification', order.verification!);
    expectKeysMatch('EnrollmentMatch', order.verification!.matches![0]!);
  });

  it('spells the acquisition kinds as the server does', () => {
    expect(spec.components.schemas.AcquisitionKind?.enum).toEqual(['buy', 'colocate', 'lease']);
  });
});
