/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

describe('test_rest_client_session_branch', () => {
  it('posts a stable moment reference to the session branch endpoint', async () => {
    const fetchMock = vi.fn(async () => {
      return new Response(
        JSON.stringify({
          id: 'child-session-1',
          parentSessionId: 'parent-session-1',
          parentSessionIds: ['parent-session-1'],
          momentId: 'moment-file_edit-2026-05-13T10:00:02.000Z-abcd',
          snapshotId: 'snap-midpoint',
          branchId: 'branch-child-1',
          baseSnapshot: {
            kind: 'snapshot',
            id: 'snap-midpoint',
            contentId: 'ah1s:midpoint',
          },
          headSnapshot: {
            kind: 'snapshot',
            id: 'snap-midpoint',
            contentId: 'ah1s:midpoint',
          },
          workspaceMount: '/tmp/child-workspace',
          status: 'queued',
          injectedMessageId: 'msg-1',
        }),
        {
          status: 201,
          headers: { 'Content-Type': 'application/json' },
        },
      );
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.branchSession('parent-session-1', {
      momentId: 'moment-file_edit-2026-05-13T10:00:02.000Z-abcd',
      name: 'branch-2',
      injectedMessage: 'try alternate ending',
    });

    expect(response).toMatchObject({
      id: 'child-session-1',
      parentSessionId: 'parent-session-1',
      parentSessionIds: ['parent-session-1'],
      momentId: 'moment-file_edit-2026-05-13T10:00:02.000Z-abcd',
      snapshotId: 'snap-midpoint',
      branchId: 'branch-child-1',
      workspaceMount: '/tmp/child-workspace',
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/sessions/parent-session-1/branch',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({
          momentId: 'moment-file_edit-2026-05-13T10:00:02.000Z-abcd',
          name: 'branch-2',
          injectedMessage: 'try alternate ending',
        }),
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
      }),
    );
  });
});
