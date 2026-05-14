/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { LoopStateConflict, SdkScopeViolation, TaskOrchestrationSDK } from '../src/index.js';

describe('TaskOrchestrationSDK', () => {
  it('uses AhSdkToken auth and hides task id after discovery', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      expect(init?.headers).toBeDefined();
      const headers = new Headers(init?.headers);
      expect(headers.get('Authorization')).toBe('AhSdkToken token-1');

      if (url.endsWith('/sdk')) {
        return json({ version: '1.0', taskId: 'task-1', capabilities: ['spawnSession'] });
      }
      if (url.endsWith('/tasks/task-1/sub-sessions')) {
        expect(init?.method).toBe('POST');
        expect(JSON.parse(String(init.body))).toMatchObject({
          role: 'implementation',
          prompt: 'Implement M19',
        });
        return json({ id: 'session-1', role: 'implementation', status: 'queued' }, 201);
      }
      throw new Error(`unexpected URL ${url}`);
    });

    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      sdk.spawnSession({ role: 'implementation', prompt: 'Implement M19' }),
    ).resolves.toMatchObject({ id: 'session-1' });
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it('raises typed errors for SDK scope and loop-state conflicts', async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      if (init?.method === 'PUT') {
        return json({ detail: 'etag mismatch' }, 412);
      }
      return json({ detail: 'forbidden' }, 403);
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(sdk.rawRequest('/tasks')).resolves.toHaveProperty('status', 403);
    await expect(sdk.discover()).rejects.toBeInstanceOf(SdkScopeViolation);
    await expect(sdk.writeLoopState({ iteration: 1 }, '"old"')).rejects.toBeInstanceOf(
      LoopStateConflict,
    );
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
