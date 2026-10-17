/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Client-side contract handling of the durable operation API
 * (`specs/Graph-Workflows.md` §"Shared operation API", GW1).
 *
 * Why a stubbed `fetch`: these cases are about what the CLIENT does with a
 * response a current server never sends — a server that predates operations
 * and reports no `contracts`, one that advertises a different contract
 * version, or one (or a proxy in front of one) that answers a `wait` without
 * holding it. A real server cannot be made to answer that way without building
 * an old one. The positive paths (negotiate, start, replay, conflict, wait for
 * a validated result) run against the real server through the real wrapper in
 * `crates/ah-rest-server/tests/gw_operations.rs`
 * (`e2e_gw_operation_contract_and_idempotency`).
 */

import { describe, expect, it, vi } from 'vitest';
import {
  OperationNotSucceeded,
  OperationWaitTimeout,
  OperationRejected,
  SdkScopeViolation,
  TaskOrchestrationSDK,
  UnsupportedContract,
  isContractErrorBody,
  type OperationRecord,
} from '../src/index.js';

const contracts = {
  operations: { versions: [1], kinds: ['session'], lifecycle: ['cancel', 'resume', 'reconcile'] },
  workflowGraph: { schemaVersions: [1], nodeKinds: ['session'], expressionOperators: ['ref'] },
  workflowRegistry: { versions: [1] },
};

function record(status: OperationRecord['status'], extra: Partial<OperationRecord> = {}) {
  return {
    contractVersion: 1,
    id: 'op_0123456789abcdef0123456789abcdef',
    taskId: 'task-1',
    key: 'k',
    scope: {},
    kind: 'session',
    status,
    inputDigest: 'sha256:00',
    request: {},
    revision: 1,
    attempts: 1,
    receipts: [],
    createdBy: { role: 'manager', subject: 'manager:task-1' },
    createdAt: 't',
    updatedAt: 't',
    ...extra,
  };
}

function sdkWith(handler: (url: string, init?: RequestInit) => Response): {
  sdk: TaskOrchestrationSDK;
  calls: string[];
} {
  const calls: string[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push(`${init?.method ?? 'GET'} ${url}`);
    return handler(url, init);
  });
  const sdk = new TaskOrchestrationSDK({
    baseUrl: 'http://localhost:3001/api/v1',
    token: 'token-1',
    fetch: fetchMock as typeof fetch,
  });
  return { sdk, calls };
}

describe('operation contract negotiation', () => {
  it('refuses to start an operation against a server that advertises no contracts', async () => {
    const { sdk, calls } = sdkWith(url => {
      if (url.endsWith('/sdk')) return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
      throw new Error(`unexpected ${url}`);
    });
    const error = await sdk
      .startOperation({ kind: 'session', key: 'k', role: 'reviewer', prompt: 'p' })
      .catch((err: unknown) => err);
    expect(error).toBeInstanceOf(UnsupportedContract);
    expect((error as UnsupportedContract).code).toBe('unsupported_contract_version');
    expect(calls.some(call => call.startsWith('POST'))).toBe(false);
  });

  it('refuses a server that reads only another contract version', async () => {
    const { sdk } = sdkWith(() =>
      json({
        version: '1.0',
        taskId: 'task-1',
        capabilities: [],
        contracts: { ...contracts, operations: { ...contracts.operations, versions: [2] } },
      }),
    );
    const error = await sdk.negotiateContracts().catch((err: unknown) => err);
    expect(error).toBeInstanceOf(UnsupportedContract);
    expect((error as UnsupportedContract).supported).toEqual([2]);
  });

  it('sends the contract version it negotiated and caches the negotiation', async () => {
    const { sdk, calls } = sdkWith((url, init) => {
      if (url.endsWith('/sdk')) {
        return json({ version: '1.0', taskId: 'task-1', capabilities: [], contracts });
      }
      expect(JSON.parse(String(init?.body))).toMatchObject({
        contractVersion: 1,
        kind: 'session',
        key: 'impl/M2',
      });
      return json({ disposition: 'created', operation: record('running') }, 201);
    });
    await sdk.startOperation({ kind: 'session', key: 'impl/M2', role: 'reviewer', prompt: 'p' });
    await sdk.startOperation({ kind: 'session', key: 'impl/M2', role: 'reviewer', prompt: 'p' });
    expect(calls.filter(call => call.endsWith('/sdk'))).toHaveLength(1);
  });
});

describe('typed operation errors', () => {
  it('maps a role refusal to OperationRejected, not a token-scope violation', async () => {
    const body = { error: 'role_forbidden', detail: 'startOperation is limited to manager' };
    expect(isContractErrorBody(body)).toBe(true);
    const { sdk } = sdkWith(url => {
      if (url.endsWith('/sdk')) {
        return json({ version: '1.0', taskId: 'task-1', capabilities: [], contracts });
      }
      return json(body, 403);
    });
    const error = await sdk
      .startOperation({ kind: 'session', key: 'k', role: 'reviewer', prompt: 'p' })
      .catch((err: unknown) => err);
    expect(error).toBeInstanceOf(OperationRejected);
    expect(error).not.toBeInstanceOf(SdkScopeViolation);
    expect((error as OperationRejected).code).toBe('role_forbidden');
  });

  it('keeps a plain 403 without a contract code as a scope violation', async () => {
    const { sdk } = sdkWith(() => json({ detail: 'SDK token is scoped to a different task' }, 403));
    await expect(sdk.discover()).rejects.toBeInstanceOf(SdkScopeViolation);
  });
});

describe('waitOperation', () => {
  it('waits across server-side timeouts and returns only a succeeded result', async () => {
    let waits = 0;
    const { sdk } = sdkWith(url => {
      if (url.endsWith('/sdk')) return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
      expect(url).toContain('/operations/op_0123456789abcdef0123456789abcdef/wait?timeoutMs=');
      waits += 1;
      return waits < 3
        ? json(record('running'))
        : json(record('succeeded', { result: { verdict: 'clean' } }));
    });
    await expect(sdk.waitOperation('op_0123456789abcdef0123456789abcdef')).resolves.toEqual({
      verdict: 'clean',
    });
    expect(waits).toBe(3);
  });

  it('paces a server that answers waits without holding them, and honours the deadline', async () => {
    // Regression: the loop re-issued a wait the moment an unsettled answer
    // came back, so a server (or a proxy) that answers at once was polled as
    // fast as the connection allowed — thousands of requests a second.
    const waits: { at: number; timeoutMs: number }[] = [];
    const { sdk } = sdkWith(url => {
      if (url.endsWith('/sdk')) return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
      waits.push({
        at: Date.now(),
        timeoutMs: Number(new URL(url).searchParams.get('timeoutMs')),
      });
      return json(record('running'));
    });
    const started = Date.now();
    const error = await sdk
      .waitOperation('op_0123456789abcdef0123456789abcdef', { timeoutMs: 1000 })
      .catch((err: unknown) => err);
    const elapsed = Date.now() - started;

    expect(error).toBeInstanceOf(OperationWaitTimeout);
    expect((error as OperationWaitTimeout).operation.status).toBe('running');
    // Not given up early, not overrun by more than a pause.
    expect(elapsed).toBeGreaterThanOrEqual(1000);
    expect(elapsed).toBeLessThan(1500);
    // A handful of requests, at least the pacing interval apart (with slack
    // for timer granularity). The last one may follow sooner: the pause
    // before it is cut to the deadline, and a timer can fire a millisecond
    // early, leaving one more round trip to observe the deadline.
    expect(waits.length).toBeLessThanOrEqual(7);
    for (let index = 1; index < waits.length - 1; index += 1) {
      expect(waits[index]!.at - waits[index - 1]!.at).toBeGreaterThanOrEqual(150);
    }
    // The server is asked to hold for the whole remaining time, never for
    // nothing while time remains.
    expect(waits[0]!.timeoutMs).toBeGreaterThanOrEqual(900);
    expect(waits[0]!.timeoutMs).toBeLessThanOrEqual(1000);
  });

  it('caps each server wait at the server maximum when the caller waits longer', async () => {
    const requested: number[] = [];
    const { sdk } = sdkWith(url => {
      if (url.endsWith('/sdk')) return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
      requested.push(Number(new URL(url).searchParams.get('timeoutMs')));
      return json(record('succeeded', { result: { ok: true } }));
    });
    await sdk.waitOperation('op_0123456789abcdef0123456789abcdef', { timeoutMs: 600_000 });
    await sdk.waitOperation('op_0123456789abcdef0123456789abcdef');
    expect(requested).toEqual([60_000, 30_000]);
  });

  it('stops pacing as soon as the caller aborts', async () => {
    const controller = new AbortController();
    let waits = 0;
    const { sdk } = sdkWith(url => {
      if (url.endsWith('/sdk')) return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
      waits += 1;
      // Abort while the client is in its pause after this early answer.
      setTimeout(() => controller.abort(new Error('caller gave up')), 20);
      return json(record('running'));
    });
    const started = Date.now();
    const error = await sdk
      .waitOperation('op_0123456789abcdef0123456789abcdef', { signal: controller.signal })
      .catch((err: unknown) => err);
    expect((error as Error).message).toBe('caller gave up');
    expect(waits).toBe(1);
    expect(Date.now() - started).toBeLessThan(150);
  });

  it('throws for a settled operation that supplies no result', async () => {
    for (const status of ['blocked', 'deferred', 'failed', 'cancelled'] as const) {
      const { sdk } = sdkWith(url => {
        if (url.endsWith('/sdk')) {
          return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
        }
        return json(
          record(status, {
            error: { error: 'placement_unsatisfied', detail: 'os.windows' },
          }),
        );
      });
      const error = await sdk
        .waitOperation('op_0123456789abcdef0123456789abcdef')
        .catch((err: unknown) => err);
      expect(error).toBeInstanceOf(OperationNotSucceeded);
      expect((error as OperationNotSucceeded).operation.status).toBe(status);
    }
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
