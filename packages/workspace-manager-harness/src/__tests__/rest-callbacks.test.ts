/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The manager harness's REST callbacks: with the task-scoped SDK credentials a
 * placed harness receives, a session is a sub-session of the token's task,
 * created through the SDK route with `Authorization: AhSdkToken <token>`
 * (issue `2026-10-10-the-manager-harness-cannot-create-sessions-on-a-hosted-server`, fixed in `f1d1b9a05a`).
 */

import { describe, it, expect } from 'vitest';
import {
  createRestApiCallbacks,
  resolveApiUrl,
  sdkEnvironmentFrom,
  type FetchFn,
} from '../rest-callbacks.js';

interface Recorded {
  url: string;
  method: string | undefined;
  headers: Record<string, string>;
  body: Record<string, unknown>;
}

function recordingFetch(status: number, answer: unknown): { fetchFn: FetchFn; calls: Recorded[] } {
  const calls: Recorded[] = [];
  const fetchFn: FetchFn = async (url, init) => {
    calls.push({
      url,
      method: init.method,
      headers: { ...(init.headers as Record<string, string>) },
      body: JSON.parse(String(init.body)) as Record<string, unknown>,
    });
    return new Response(JSON.stringify(answer), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  };
  return { fetchFn, calls };
}

describe('sdkEnvironmentFrom', () => {
  it('needs both the token and the task', () => {
    expect(sdkEnvironmentFrom({})).toBeUndefined();
    expect(sdkEnvironmentFrom({ AH_SDK_TOKEN: 't' })).toBeUndefined();
    expect(sdkEnvironmentFrom({ AH_TASK_ID: 'task-1' })).toBeUndefined();
    expect(sdkEnvironmentFrom({ AH_SDK_TOKEN: ' ', AH_TASK_ID: 'task-1' })).toBeUndefined();
    expect(
      sdkEnvironmentFrom({
        AH_SDK_TOKEN: 'token-1',
        AH_TASK_ID: 'task-1',
        AH_SDK_BASE_URL: 'https://cell.example.test/api/v1',
        AH_PARENT_SESSION_ID: 'session-manager',
      }),
    ).toEqual({
      token: 'token-1',
      taskId: 'task-1',
      baseUrl: 'https://cell.example.test/api/v1',
      parentSessionId: 'session-manager',
    });
  });

  it('prefers the SDK base URL over --api-url', () => {
    const sdk = sdkEnvironmentFrom({
      AH_SDK_TOKEN: 'token-1',
      AH_TASK_ID: 'task-1',
      AH_SDK_BASE_URL: 'https://cell.example.test/api/v1/',
    });
    expect(resolveApiUrl(sdk, 'http://localhost:1/api/v1')).toBe(
      'https://cell.example.test/api/v1',
    );
    expect(resolveApiUrl(undefined, 'http://localhost:1/api/v1')).toBe('http://localhost:1/api/v1');
    expect(resolveApiUrl(undefined, undefined)).toBe('http://localhost:8374/api/v1');
  });
});

describe('createRestApiCallbacks', () => {
  it('spawns a sub-session of the token task through the SDK route, authenticated', async () => {
    const { fetchFn, calls } = recordingFetch(201, {
      id: 'sub-1',
      task_id: 'task-1',
      status: 'queued',
      agent: 'codex',
      started_at: '2026-10-15T00:00:00Z',
    });
    const { createSession } = createRestApiCallbacks(
      'https://cell.example.test/api/v1',
      '/workspace',
      undefined,
      { token: 'token-1', taskId: 'task-1', parentSessionId: 'session-manager' },
      fetchFn,
    );
    const info = await createSession({
      prompt: 'review the change',
      role: 'reviewer',
      labels: { purpose: 'review' },
    });
    expect(calls).toHaveLength(1);
    const call = calls[0]!;
    expect(call.url).toBe('https://cell.example.test/api/v1/tasks/task-1/sub-sessions');
    expect(call.method).toBe('POST');
    expect(call.headers['Authorization']).toBe('AhSdkToken token-1');
    expect(call.body).toEqual({
      role: 'reviewer',
      prompt: 'review the change',
      parentSessionIds: ['session-manager'],
      labels: { purpose: 'review' },
    });
    expect(info).toMatchObject({
      id: 'sub-1',
      status: 'queued',
      taskId: 'task-1',
      role: 'reviewer',
    });
  });

  it('defaults the role, and refuses another task than the token one', async () => {
    const { fetchFn, calls } = recordingFetch(201, { id: 'sub-2', status: 'queued' });
    const { createSession } = createRestApiCallbacks(
      'https://cell.example.test/api/v1',
      '/workspace',
      undefined,
      { token: 'token-1', taskId: 'task-1' },
      fetchFn,
    );
    await createSession({ prompt: 'implement it' });
    expect(calls[0]!.body).toEqual({ role: 'implementation', prompt: 'implement it' });
    await expect(createSession({ prompt: 'elsewhere', taskId: 'task-2' })).rejects.toThrow(
      /scoped to task task-1/,
    );
    expect(calls).toHaveLength(1);
  });

  it('reports a refused spawn with its status and body', async () => {
    const { fetchFn } = recordingFetch(409, { error: 'no_matching_executor' });
    const { createSession } = createRestApiCallbacks(
      'https://cell.example.test/api/v1',
      '/workspace',
      undefined,
      { token: 'token-1', taskId: 'task-1' },
      fetchFn,
    );
    await expect(createSession({ prompt: 'x' })).rejects.toThrow(/409.*no_matching_executor/);
  });

  it('without SDK credentials keeps creating a local task, unauthenticated', async () => {
    const { fetchFn, calls } = recordingFetch(201, { task_id: 'task-9', session_ids: ['s-9'] });
    const { createSession } = createRestApiCallbacks(
      'http://localhost:8374/api/v1',
      '/workspace',
      'parent-1',
      undefined,
      fetchFn,
    );
    const info = await createSession({ prompt: 'local work' });
    expect(calls[0]!.url).toBe('http://localhost:8374/api/v1/tasks');
    expect(calls[0]!.headers['Authorization']).toBeUndefined();
    expect(calls[0]!.body['parentSessionId']).toBe('parent-1');
    expect(info).toMatchObject({ id: 's-9', taskId: 'task-9' });
  });
});
