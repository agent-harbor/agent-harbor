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

  it('closes the event stream when the consumer stops reading', async () => {
    // A consumer breaks out of `subscribeEvents` as soon as its session reports
    // a terminal event. If the body is not cancelled the socket stays open, and
    // a loop that spawned several sessions never exits — it finishes its work
    // and then hangs on live handles.
    let cancelled = false;
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(
          new TextEncoder().encode('data: {"type":"turn_complete","final":true}\n\n'),
        );
        // Never closed: an event stream stays open until one side ends it,
        // which is exactly the condition the cancel exists for.
      },
      cancel() {
        cancelled = true;
      },
    });

    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: (async () =>
        new Response(body, {
          status: 200,
          headers: { 'Content-Type': 'text/event-stream' },
        })) as unknown as typeof fetch,
    });

    for await (const event of sdk.subscribeEvents('session-1')) {
      expect(event).toMatchObject({ type: 'turn_complete', final: true });
      break;
    }

    expect(cancelled).toBe(true);
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
