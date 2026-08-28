/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

describe('AgentFS import requests', () => {
  it('sends the optional full-AHR materialization mode', async () => {
    const fetchMock = vi.fn(async () => {
      return new Response(
        JSON.stringify({
          importId: 'import-1',
          branchId: 'branch-1',
          mountPath: '/tmp/agentfs/import-1',
          sourceUrl: 'agent-harbor://fs/branch/branch-1?host=http%3A%2F%2F127.0.0.1%3A1',
        }),
        {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        },
      );
    });
    const client = new ApiClient({
      baseUrl: 'http://127.0.0.1:3000/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.createAgentFsImport({
      url: 'agent-harbor://fs/branch/branch-1?host=http%3A%2F%2F127.0.0.1%3A1',
      materializationMode: 'full-ahr',
    });

    expect(response.importId).toBe('import-1');
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe('http://127.0.0.1:3000/api/v1/agentfs/imports');
    expect(init.method).toBe('POST');
    expect(init.credentials).toBe('include');
    expect(JSON.parse(init.body as string)).toEqual({
      url: 'agent-harbor://fs/branch/branch-1?host=http%3A%2F%2F127.0.0.1%3A1',
      materializationMode: 'full-ahr',
    });
    expect(new Headers(init.headers).get('Content-Type')).toBe('application/json');
  });
});
