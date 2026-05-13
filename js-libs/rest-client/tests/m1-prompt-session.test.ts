/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

describe('test_rest_client_prompt_session', () => {
  it('posts prompt text to the session prompt endpoint', async () => {
    const fetchMock = vi.fn(async () => {
      return new Response(
        JSON.stringify({
          sessionId: 'leaf-session-1',
          accepted: true,
        }),
        {
          status: 202,
          headers: { 'Content-Type': 'application/json' },
        },
      );
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.promptSession('leaf-session-1', 'rerun the focused tests');

    expect(response).toEqual({
      sessionId: 'leaf-session-1',
      accepted: true,
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/sessions/leaf-session-1/prompt',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({ prompt: 'rerun the focused tests' }),
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
      }),
    );
  });
});
