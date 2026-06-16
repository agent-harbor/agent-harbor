/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from './client.js';

describe('ApiClient', () => {
  it('serializes listSessions tenant and project filters with REST query names', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () =>
        JSON.stringify({
          items: [],
          pagination: { page: 1, perPage: 50, total: 0, totalPages: 0 },
        }),
    });
    const client = new ApiClient({
      baseUrl: 'http://example.test/api/v1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    await client.listSessions({
      status: 'running',
      tenantId: 'tenant-e2e',
      projectId: 'project-e2e',
      taskId: 'task-1',
      page: 2,
      perPage: 50,
    });

    const [url] = fetchMock.mock.calls[0] ?? [];
    expect(url).toBe(
      'http://example.test/api/v1/sessions?status=running&tenant_id=tenant-e2e&project_id=project-e2e&task_id=task-1&page=2&perPage=50',
    );
  });
});
