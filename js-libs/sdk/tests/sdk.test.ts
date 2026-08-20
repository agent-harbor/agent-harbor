/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import {
  LoopStateConflict,
  OutputSchemaRejected,
  SdkScopeViolation,
  TaskOrchestrationSDK,
} from '../src/index.js';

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

  it('carries a declared output shape and its repair budget to the server', async () => {
    let spawnBody: Record<string, unknown> | undefined;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith('/tasks/task-1/sub-sessions')) {
        spawnBody = JSON.parse(String(init?.body)) as Record<string, unknown>;
        return json({ id: 'session-1', role: 'reviewer', status: 'queued' }, 201);
      }
      throw new Error(`unexpected URL ${url}`);
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await sdk.spawnSession({
      role: 'reviewer',
      prompt: 'review the bundle',
      outputSchema: { type: 'object', required: ['verdict'] },
      outputRepairAttempts: 3,
    });

    expect(spawnBody).toMatchObject({
      outputSchema: { type: 'object', required: ['verdict'] },
      outputRepairAttempts: 3,
    });
  });

  // The 422 is the whole repair mechanism seen from the callee's side. A caller
  // that got a plain `SdkError` would have the status and nothing to act on;
  // the failing paths ARE the repair instruction, so they must survive the
  // response-to-exception mapping.
  it('surfaces a refused result as a typed rejection carrying the failing paths', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      expect(String(input)).toContain('/sessions/session-1/result');
      return json(
        {
          accepted: false,
          errors: [
            { path: '/verdict', message: '"maybe" is not one of ["clean","findings"]' },
            { path: '/', message: '"findings" is a required property' },
          ],
          attemptsRemaining: 1,
        },
        422,
      );
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    const rejection = await sdk
      .submitResult('session-1', { verdict: 'maybe' })
      .then(() => undefined)
      .catch((error: unknown) => error);

    expect(rejection).toBeInstanceOf(OutputSchemaRejected);
    const typed = rejection as OutputSchemaRejected;
    expect(typed.attemptsRemaining).toBe(1);
    expect(typed.errors.map(error => error.path)).toEqual(['/verdict', '/']);
    expect(typed.message).toContain('/verdict');
    expect(typed.message).toContain('is a required property');
  });

  it('accepts a conforming result', async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      expect(init?.method).toBe('POST');
      expect(JSON.parse(String(init?.body))).toEqual({ verdict: 'clean', findings: [] });
      return json({ accepted: true });
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      sdk.submitResult('session-1', { verdict: 'clean', findings: [] }),
    ).resolves.toEqual({ accepted: true });
  });

  it('sends an ask schema through without touching provider selection', async () => {
    let askBody: Record<string, unknown> | undefined;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      expect(String(input)).toContain('/ask');
      askBody = JSON.parse(String(init?.body)) as Record<string, unknown>;
      return json({
        results: [
          {
            provider: 'stub',
            content: '{"category":"flake","confidence":0.5}',
            value: { category: 'flake', confidence: 0.5 },
          },
        ],
        asksSpent: 1,
        askLimit: 2000,
      });
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await sdk.ask({
      prompt: 'Classify this failure.',
      schema: {
        type: 'object',
        required: ['category', 'confidence'],
        properties: {
          category: { enum: ['flake', 'regression', 'infra'] },
          confidence: { type: 'number' },
        },
      },
    });

    expect(askBody).toMatchObject({ prompt: 'Classify this failure.' });
    // The schema rides along and NOTHING else changes: no provider field, no
    // credential, no endpoint. It is a parsing contract, not a capability.
    expect(Object.keys(askBody ?? {}).sort()).toEqual(['prompt', 'schema']);
    expect(response.results[0]?.value).toEqual({ category: 'flake', confidence: 0.5 });
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
