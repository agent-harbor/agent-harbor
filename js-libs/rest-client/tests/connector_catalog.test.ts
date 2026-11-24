/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Department SaaS Connectors M6 - the REST client's Department Connector
 * catalog (`GET /api/v1/extensions?category=saas-connector|department-preset`),
 * connector proposal reads (`GET /api/v1/proposals[/{id}]`) and decisions
 * (`POST /api/v1/proposals/{id}/approve|reject`, operator decision Q), and the
 * per-Extension credential status
 * (`GET /api/v1/extensions/{name}/credential-status`).
 *
 * Mock justification: the transport (`fetch`) is replaced by a recording fake,
 * because this file tests the client's request construction (method, URL,
 * query and path escaping) in isolation; the catalog is tested over a real
 * server in `crates/ah-rest-server/tests/connector_catalog.rs`, the proposal
 * endpoints in `crates/ah-rest-server/tests/connector_proposals.rs`, the
 * credential status in `crates/ah-rest-server/tests/connector_credentials.rs`, and the
 * wire shapes are pinned by the Rust contract tests, so nothing here stands in
 * for server behaviour that is not tested elsewhere.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ConnectorCatalogResponse,
  ConnectorProposalListResponse,
  ExtensionCredentialStatusResponse,
} from '../src/types.js';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function makeClient(fetchMock: ReturnType<typeof vi.fn>): ApiClient {
  return new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as unknown as typeof fetch,
  });
}

function requestedUrl(fetchMock: ReturnType<typeof vi.fn>, call = 0): string {
  return String(fetchMock.mock.calls[call]![0]);
}

const CATALOG: ConnectorCatalogResponse = {
  extensions: [
    {
      name: 'docusign-pandadoc-legal',
      version: '1.0.0',
      description: 'd',
      categories: ['saas-connector'],
      source: 'built-in',
      dependsOn: [],
      connectorPolicy: {
        department: 'legal',
        allowedEgressHosts: ['api.pandadoc.com'],
        shieldPatterns: [],
        readOnlyTools: ['pandadoc.documents.list'],
        writeGatedTools: [],
        forbiddenTools: [],
      },
      accessMode: { default: 'read-only', values: ['read-only'] },
    },
  ],
  problems: [],
};

describe('connector_catalog_client', () => {
  it('lists connectors and presets by their category', async () => {
    const fetchMock = vi.fn(async () => jsonResponse(CATALOG));
    const client = makeClient(fetchMock);

    const connectors = await client.listSaasConnectors();
    await client.listDepartmentPresets();

    expect(requestedUrl(fetchMock, 0)).toBe(
      'http://localhost:8080/api/v1/extensions?category=saas-connector',
    );
    expect(requestedUrl(fetchMock, 1)).toBe(
      'http://localhost:8080/api/v1/extensions?category=department-preset',
    );
    expect(connectors.extensions[0]!.connectorPolicy!.department).toBe('legal');
  });

  it('lists proposals with optional filters and reads one by escaped id', async () => {
    const empty: ConnectorProposalListResponse = { proposals: [] };
    const fetchMock = vi.fn(async () => jsonResponse(empty));
    const client = makeClient(fetchMock);

    await client.listConnectorProposals();
    await client.listConnectorProposals({ department: 'legal ops', status: 'pending' });
    await client.getConnectorProposal('prop_01/..');

    expect(requestedUrl(fetchMock, 0)).toBe('http://localhost:8080/api/v1/proposals');
    expect(requestedUrl(fetchMock, 1)).toBe(
      'http://localhost:8080/api/v1/proposals?department=legal+ops&status=pending',
    );
    expect(requestedUrl(fetchMock, 2)).toBe('http://localhost:8080/api/v1/proposals/prop_01%2F..');
    for (const call of fetchMock.mock.calls) {
      const init = call[1] as RequestInit | undefined;
      expect(init?.method ?? 'GET').toBe('GET');
    }
  });

  it('decides a proposal by escaped id (decision Q)', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ id: 'prop_01' }));
    const client = makeClient(fetchMock);

    await client.approveConnectorProposal('prop_01/..');
    await client.approveConnectorProposal('prop_02', { note: 'ok' });
    await client.rejectConnectorProposal('prop_03', 'Refund the original card');

    expect(requestedUrl(fetchMock, 0)).toBe(
      'http://localhost:8080/api/v1/proposals/prop_01%2F../approve',
    );
    expect(requestedUrl(fetchMock, 1)).toBe(
      'http://localhost:8080/api/v1/proposals/prop_02/approve',
    );
    expect(requestedUrl(fetchMock, 2)).toBe(
      'http://localhost:8080/api/v1/proposals/prop_03/reject',
    );
    const bodies = fetchMock.mock.calls.map(call => {
      const init = call[1] as RequestInit;
      expect(init.method).toBe('POST');
      // The SDS5 CSRF proof the server needs before the WebUI's cookie decides.
      expect(new Headers(init.headers).get('x-ah-requested-with')).toBe('webui');
      return JSON.parse(String(init.body)) as unknown;
    });
    expect(bodies).toEqual([{}, { note: 'ok' }, { note: 'Refund the original card' }]);

    const refused = vi.fn(async () =>
      jsonResponse({ type: 'about:blank', title: 'Forbidden', status: 403, detail: 'no' }, 403),
    );
    await expect(makeClient(refused).rejectConnectorProposal('prop_04', 'x')).rejects.toMatchObject(
      { status: 403 },
    );
  });

  it('reads an Extension credential status by escaped name', async () => {
    const answer: ExtensionCredentialStatusResponse = {
      name: 'stripe-finance',
      vault: 'readable',
      credentials: [
        { name: 'stripe-restricted-key', role: 'session', kind: 'api_key', state: 'missing' },
        { name: 'stripe-write-key', role: 'executor', kind: 'api_key', state: 'missing' },
      ],
    };
    const fetchMock = vi.fn(async () => jsonResponse(answer));
    const client = makeClient(fetchMock);

    const status = await client.getExtensionCredentialStatus('stripe-finance');
    await client.getExtensionCredentialStatus('../a b');

    expect(requestedUrl(fetchMock, 0)).toBe(
      'http://localhost:8080/api/v1/extensions/stripe-finance/credential-status',
    );
    expect(requestedUrl(fetchMock, 1)).toBe(
      'http://localhost:8080/api/v1/extensions/..%2Fa%20b/credential-status',
    );
    expect(status.credentials[0]!.state).toBe('missing');
    expect(status.credentials.map(c => c.role)).toEqual(['session', 'executor']);
    const init = fetchMock.mock.calls[0]![1] as RequestInit | undefined;
    expect(init?.method ?? 'GET').toBe('GET');
  });
});
