/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Workspace Templates M7 - the REST client's `applyWorkspaceTemplate`
 * (`POST /api/v1/workspaces/{id}/template`).
 *
 * Mock justification: the transport (`fetch`) is replaced by a recording fake,
 * because this file tests the client's request construction (method, URL
 * escaping, JSON body) and its refusal handling in isolation; the endpoint
 * itself is tested over a real server in
 * `crates/ah-rest-server/tests/workspace_template_apply.rs`, and the
 * server's wire shape is pinned by the Rust contract tests, so nothing here
 * stands in for server behaviour that is not tested elsewhere.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { ApplyWorkspaceTemplateResponse } from '../src/types.js';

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

describe('workspace_template_apply_client', () => {
  it('posts the template, overrides, connectors and dry-run flag to the workspace', async () => {
    const answer: ApplyWorkspaceTemplateResponse = {
      dryRun: true,
      plan: {
        root: '.',
        configuration: {
          path: '.agents/workspace.toml',
          exists: false,
          changes: [{ key: 'extensions.solo-full-company.enabled', change: 'add', new: true }],
        },
        hints: ['enable the practice later'],
      },
      applied: null,
    };
    const fetchMock = vi.fn(async () => jsonResponse(answer));
    const client = makeClient(fetchMock);

    const response = await client.applyWorkspaceTemplate(WORKSPACE, {
      template: 'solo-full-company',
      overrides: { monthly_spend_cap_usd: '1000' },
      connectors: ['stripe-finance'],
      dryRun: true,
    });

    expect(response).toEqual(answer);
    expect(response.applied).toBeNull();
    const [url, init] = fetchMock.mock.calls[0]! as unknown as [string, RequestInit];
    expect(url).toBe(`http://localhost:8080/api/v1/workspaces/${WORKSPACE}/template`);
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body as string)).toEqual({
      template: 'solo-full-company',
      overrides: { monthly_spend_cap_usd: '1000' },
      connectors: ['stripe-finance'],
      dryRun: true,
    });
  });

  it('escapes the workspace identity in the path', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ dryRun: false, plan: {}, applied: null }));
    await makeClient(fetchMock).applyWorkspaceTemplate('ws_a/../b', { template: 't' });
    const [url] = fetchMock.mock.calls[0]! as unknown as [string];
    expect(url).toBe('http://localhost:8080/api/v1/workspaces/ws_a%2F..%2Fb/template');
  });

  it('rejects with the server refusal for not hosted (409) and refused (422)', async () => {
    for (const status of [409, 422, 403, 404]) {
      const fetchMock = vi.fn(async () =>
        jsonResponse({ error: `refused ${status}`, message: `refused ${status}` }, status),
      );
      await expect(
        makeClient(fetchMock).applyWorkspaceTemplate(WORKSPACE, { template: 't' }),
      ).rejects.toThrow();
    }
  });
});
