/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The workspace index's client calls (`specs/Workspace-Index.md` § REST API).
 *
 * Mock justification: the transport (`fetch`) is replaced by a recording fake,
 * because this file tests the client's request construction (paths and the
 * escaping of identities, issue names and AREQ ids) and that a `409` from a
 * server that does not host the checkout reaches the caller as an error. The
 * server side is not implemented yet (Workspace-Index.md § Implementation
 * Status); nothing here stands in for its behaviour.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { WorkspaceIndexSummary } from '../src/types.js';

const WORKSPACE = 'ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6';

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

const SUMMARY: WorkspaceIndexSummary = {
  workspaceId: WORKSPACE,
  revision: 'r1',
  computedAt: '2026-11-23T10:00:00Z',
  issues: {
    live: 3,
    total: 4,
    byStatus: { filed: 1, provisional: 0, open: 2, in_progress: 0, nonconforming: 1 },
    legacyMarkdown: 0,
  },
  areqs: {
    outstanding: 2,
    total: 5,
    byStatus: {
      proposed: 1,
      approved: 1,
      planned: 0,
      implemented: 3,
      rejected: 0,
      superseded: 0,
      withdrawn: 0,
    },
    citedOutstanding: 1,
    uncarded: 0,
    evidenceComplete: true,
  },
};

function calledUrl(fetchMock: ReturnType<typeof vi.fn>): string {
  const [input] = fetchMock.mock.calls[0] as [RequestInfo | URL];
  return typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
}

describe('workspace_index_client', () => {
  it('reads the summary from the workspace index path', async () => {
    const fetchMock = vi.fn(async () => jsonResponse(SUMMARY));
    const summary = await makeClient(fetchMock).getWorkspaceIndex(WORKSPACE);
    expect(summary.issues.live).toBe(3);
    expect(calledUrl(fetchMock)).toBe(`http://localhost:8080/api/v1/workspaces/${WORKSPACE}/index`);
  });

  it('escapes the issue name and the AREQ id in detail paths', async () => {
    const issueFetch = vi.fn(async () => jsonResponse({}));
    await makeClient(issueFetch).getWorkspaceIssue(WORKSPACE, 'a b/c');
    expect(calledUrl(issueFetch)).toBe(
      `http://localhost:8080/api/v1/workspaces/${WORKSPACE}/issues/a%20b%2Fc`,
    );

    const areqFetch = vi.fn(async () => jsonResponse({}));
    await makeClient(areqFetch).getWorkspaceAreq(WORKSPACE, 'WSIX-AREQ1');
    expect(calledUrl(areqFetch)).toBe(
      `http://localhost:8080/api/v1/workspaces/${WORKSPACE}/areqs/WSIX-AREQ1`,
    );
  });

  it('lists issues and AREQs from their collection paths', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ items: [] }));
    const client = makeClient(fetchMock);
    await client.listWorkspaceIssues(WORKSPACE);
    await client.listWorkspaceAreqs(WORKSPACE);
    const urls = fetchMock.mock.calls.map(call => String(call[0]));
    expect(urls[0]).toMatch(/\/workspaces\/ws_[A-Z0-9]+\/issues$/);
    expect(urls[1]).toMatch(/\/workspaces\/ws_[A-Z0-9]+\/areqs$/);
  });

  it('rejects when the server does not host the checkout (409)', async () => {
    const fetchMock = vi.fn(async () =>
      jsonResponse({ title: 'Conflict', detail: 'workspace is not hosted by this server' }, 409),
    );
    await expect(makeClient(fetchMock).getWorkspaceIndex(WORKSPACE)).rejects.toThrow();
  });
});
