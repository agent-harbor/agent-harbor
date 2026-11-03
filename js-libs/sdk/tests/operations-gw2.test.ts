/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Client-side handling of the GW2 durable-operation surface
 * (`specs/Graph-Workflows.md` §"Shared operation API"): script-asset pinning,
 * negotiation of the `script`/`workflow`/`integration`/`wait` kinds, the
 * `reconcile` lifecycle action and the wait-event buffer.
 *
 * Why a stubbed `fetch`: these cases pin what the CLIENT puts on the wire and
 * what it does with an answer — that a path-named asset is read, digested and
 * sent as given; that a kind the server does not advertise is refused before
 * anything is sent; that refusals (`event_buffer_full`, an `eventId`
 * conflict) surface as typed errors. Several of those answers (a full buffer,
 * a server that executes only some kinds) cannot be provoked from a real
 * server without configuring one specially for each case. The positive paths
 * against the real server run in the GW2 end-to-end test in
 * `crates/ah-rest-server/tests/`, which drives this SDK and the Python one as
 * processes. The asset file, by contrast, is real: pinning reads a temporary
 * file from disk and the digest is checked against an independent hash.
 *
 * Each test writes its requests to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { createHash } from 'node:crypto';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  CONTRACT_ERROR_CODES,
  OperationNotSucceeded,
  OperationRejected,
  TaskOrchestrationSDK,
  UnsupportedContract,
  inferScriptInterpreter,
  isContractErrorBody,
  pinScriptAsset,
  readScriptAsset,
  ScriptAssetError,
  type OperationKind,
  type OperationRecord,
  type StartOperationRequest,
} from '../src/index.js';

const OPERATION_ID = 'op_0123456789abcdef0123456789abcdef';

let logPath = '';
let assetRoot = '';

beforeEach(async context => {
  const slug = context.task.name.replace(/[^a-z0-9]+/gi, '-').slice(0, 80);
  logPath = join(tmpdir(), `agent-harbor-ts-sdk-gw2-${slug}-${process.pid}-${Date.now()}.log`);
  appendFileSync(logPath, `test: ${context.task.name}\n`);
  assetRoot = await mkdtemp(join(tmpdir(), 'agent-harbor-ts-sdk-assets-'));
  context.onTestFailed(() => {
    console.log(`TS_SDK_TEST_LOG path=${logPath} size=${statSync(logPath).size}`);
  });
});

afterEach(async () => {
  await rm(assetRoot, { recursive: true, force: true });
});

function log(message: string): void {
  appendFileSync(logPath, `${message}\n`);
}

function contracts(kinds: OperationKind[]) {
  return {
    operations: { versions: [1], kinds, lifecycle: ['cancel', 'resume', 'reconcile'] },
    workflowGraph: { schemaVersions: [1], nodeKinds: ['session'], expressionOperators: ['ref'] },
    workflowRegistry: { versions: [1] },
  };
}

function record(status: OperationRecord['status'], extra: Partial<OperationRecord> = {}) {
  return {
    contractVersion: 1,
    id: OPERATION_ID,
    taskId: 'task-1',
    key: 'k',
    scope: {},
    kind: 'script',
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

interface Call {
  method: string;
  url: string;
  headers: Headers;
  body: unknown;
}

/**
 * An SDK whose `fetch` answers `GET /sdk` with `kinds` advertised and hands
 * every other request to `handler`. Every call is recorded and logged.
 */
function sdkWith(
  kinds: OperationKind[],
  handler: (call: Call) => Response = () =>
    json({ disposition: 'created', operation: record('pending') }, 201),
): { sdk: TaskOrchestrationSDK; calls: Call[] } {
  const calls: Call[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const call: Call = {
      method: init?.method ?? 'GET',
      url: String(input),
      headers: new Headers(init?.headers),
      body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
    };
    calls.push(call);
    log(`${call.method} ${call.url} ${JSON.stringify(call.body)}`);
    if (call.url.endsWith('/sdk')) {
      return json({
        version: '1.0',
        taskId: 'task-1',
        capabilities: [],
        contracts: contracts(kinds),
      });
    }
    return handler(call);
  });
  const sdk = new TaskOrchestrationSDK({
    baseUrl: 'http://localhost:3001/api/v1',
    token: 'token-1',
    fetch: fetchMock as typeof fetch,
  });
  return { sdk, calls };
}

function posts(calls: Call[]): Call[] {
  return calls.filter(call => call.method === 'POST');
}

function sha256(text: string): string {
  return `sha256:${createHash('sha256').update(Buffer.from(text, 'utf8')).digest('hex')}`;
}

describe('script-asset pinning', () => {
  it('reads the file, digests its bytes, infers the interpreter and sends the path as given', async () => {
    const content = 'const input = 1;\nconsole.log("héllo ✓");\n';
    await writeFile(join(assetRoot, 'check.mjs'), content, 'utf8');
    const { sdk, calls } = sdkWith(['script']);

    await sdk.startOperation(
      { kind: 'script', key: 'lint', asset: 'check.mjs', idempotent: true, timeoutSeconds: 30 },
      { assetRoot },
    );

    const [post] = posts(calls);
    expect(post!.url).toBe('http://localhost:3001/api/v1/tasks/task-1/operations');
    expect(post!.body).toEqual({
      contractVersion: 1,
      kind: 'script',
      key: 'lint',
      idempotent: true,
      timeoutSeconds: 30,
      asset: { path: 'check.mjs', digest: sha256(content), interpreter: 'node', content },
    });
  });

  it('honours an explicit interpreter and does not send it at the top level', async () => {
    await writeFile(join(assetRoot, 'run.sh'), 'echo ok\n', 'utf8');
    const { sdk, calls } = sdkWith(['script']);

    await sdk.startOperation(
      { kind: 'script', key: 'k', asset: 'run.sh', interpreter: 'sh' },
      { assetRoot },
    );

    const body = posts(calls)[0]!.body as Record<string, unknown>;
    expect(body).not.toHaveProperty('interpreter');
    expect(body['asset']).toMatchObject({ path: 'run.sh', interpreter: 'sh' });
  });

  it('refuses an extension that implies no interpreter before any request', async () => {
    await writeFile(join(assetRoot, 'notes.txt'), 'x', 'utf8');
    const { sdk, calls } = sdkWith(['script']);

    const error = await sdk
      .startOperation({ kind: 'script', key: 'k', asset: 'notes.txt' }, { assetRoot })
      .catch((err: unknown) => err);

    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toContain('notes.txt');
    expect(calls).toHaveLength(0);
  });

  it('refuses an unreadable file, naming it, before any request', async () => {
    const { sdk, calls } = sdkWith(['script']);

    const error = await sdk
      .startOperation({ kind: 'script', key: 'k', asset: 'missing/run.py' }, { assetRoot })
      .catch((err: unknown) => err);

    expect((error as Error).message).toContain('missing/run.py');
    expect(calls).toHaveLength(0);
  });

  it('refuses a file that is not valid UTF-8', async () => {
    await writeFile(join(assetRoot, 'bad.py'), Buffer.from([0x70, 0xff, 0xfe, 0x0a]));
    await expect(pinScriptAsset('bad.py', { assetRoot })).rejects.toThrow(/not valid UTF-8/);
  });

  it('pinScriptAsset resolves nested paths against the asset root and keeps the path verbatim', async () => {
    const { mkdir } = await import('node:fs/promises');
    await mkdir(join(assetRoot, 'scripts'));
    const content = 'print("ok")\n';
    await writeFile(join(assetRoot, 'scripts', 'step.py'), content, 'utf8');

    await expect(pinScriptAsset('scripts/step.py', { assetRoot })).resolves.toEqual({
      path: 'scripts/step.py',
      digest: sha256(content),
      interpreter: 'python',
      content,
    });
  });

  it('pinScriptAsset never reads outside the asset root, symlinks included', async () => {
    const { mkdir, symlink } = await import('node:fs/promises');
    const outside = await mkdtemp(join(tmpdir(), 'agent-harbor-ts-sdk-outside-'));
    try {
      await writeFile(join(outside, 'secret.py'), 'print("secret")\n', 'utf8');
      await mkdir(join(assetRoot, 'links'));
      // A symlink inside the root whose target is outside it, a symlinked
      // directory leading out, and a `..` path: all refused, none read.
      await symlink(join(outside, 'secret.py'), join(assetRoot, 'links', 'escape.py'));
      await symlink(outside, join(assetRoot, 'links', 'out'));
      const up = `../${basename(outside)}/secret.py`;
      for (const path of [
        'links/escape.py',
        'links/out/secret.py',
        up,
        join(outside, 'secret.py'),
      ]) {
        const error = await pinScriptAsset(path, { assetRoot }).catch((err: unknown) => err);
        expect(error, path).toBeInstanceOf(ScriptAssetError);
        expect((error as ScriptAssetError).reason, path).toBe('outside_root');
      }
      // A missing file is unreadable, not outside.
      const error = await readScriptAsset('links/missing.py', { assetRoot }).catch(
        (err: unknown) => err,
      );
      expect((error as ScriptAssetError).reason).toBe('unreadable');
      // A symlink that stays inside the root is followed.
      await writeFile(join(assetRoot, 'inside.py'), 'print("in")\n', 'utf8');
      await symlink(join(assetRoot, 'inside.py'), join(assetRoot, 'links', 'alias.py'));
      await expect(pinScriptAsset('links/alias.py', { assetRoot })).resolves.toMatchObject({
        path: 'links/alias.py',
        content: 'print("in")\n',
      });
    } finally {
      await rm(outside, { recursive: true, force: true });
    }
  });

  it('passes an inline asset through untouched', async () => {
    const asset = { path: 'a.js', digest: sha256('1'), interpreter: 'node' as const, content: '1' };
    const { sdk, calls } = sdkWith(['script']);

    await sdk.startOperation({ kind: 'script', key: 'k', asset });

    expect((posts(calls)[0]!.body as { asset: unknown }).asset).toEqual(asset);
  });

  it('infers interpreters exactly as the Rust contract does', () => {
    expect(
      ['a.mjs', 'a.js', 'a.cjs', 'a.py', 'a.sh', 'a.bash', 'a.txt', 'Makefile'].map(
        inferScriptInterpreter,
      ),
    ).toEqual(['node', 'node', 'node', 'python', 'bash', 'bash', undefined, undefined]);
  });
});

describe('negotiation of the GW2 kinds', () => {
  const requests: Record<'workflow' | 'integration' | 'wait', StartOperationRequest> = {
    workflow: { kind: 'workflow', key: 'k', command: 'release-notes', args: ['--since', 'v1'] },
    integration: { kind: 'integration', key: 'k', action: 'notify-n8n', input: { ok: true } },
    wait: {
      kind: 'wait',
      key: 'k',
      until: { on: 'event', event: 'deploy', correlation: 'c-1' },
      timeoutSeconds: 60,
    },
  };

  for (const [kind, request] of Object.entries(requests) as Array<
    [OperationKind, StartOperationRequest]
  >) {
    it(`sends a '${kind}' operation only when the server advertises it`, async () => {
      const refused = sdkWith(['session']);
      const error = await refused.sdk.startOperation(request).catch((err: unknown) => err);
      expect(error).toBeInstanceOf(UnsupportedContract);
      expect((error as UnsupportedContract).code).toBe('unsupported_operation_kind');
      expect(posts(refused.calls)).toHaveLength(0);

      const accepted = sdkWith(['session', kind]);
      await accepted.sdk.startOperation(request);
      expect(posts(accepted.calls)[0]!.body).toEqual({ contractVersion: 1, ...request });
    });
  }

  it("refuses a 'script' operation the server does not execute after pinning locally", async () => {
    await writeFile(join(assetRoot, 'x.js'), '1', 'utf8');
    const { sdk, calls } = sdkWith(['session']);
    const error = await sdk
      .startOperation({ kind: 'script', key: 'k', asset: 'x.js' }, { assetRoot })
      .catch((err: unknown) => err);
    expect((error as UnsupportedContract).code).toBe('unsupported_operation_kind');
    expect(posts(calls)).toHaveLength(0);
  });
});

describe('reconcileOperation', () => {
  it('posts the decision with If-Match to the reconcile route', async () => {
    const { sdk, calls } = sdkWith(['integration'], () =>
      json(record('succeeded', { result: { sent: true } })),
    );

    const settled = await sdk.reconcileOperation(
      OPERATION_ID,
      { outcome: 'performed', result: { sent: true } },
      '"rev-4"',
    );
    await sdk.reconcileOperation(OPERATION_ID, { outcome: 'notPerformed' });

    expect(settled.status).toBe('succeeded');
    const [performed, notPerformed] = posts(calls);
    expect(performed!.url).toBe(
      `http://localhost:3001/api/v1/tasks/task-1/operations/${OPERATION_ID}/reconcile`,
    );
    expect(performed!.headers.get('If-Match')).toBe('"rev-4"');
    expect(performed!.body).toEqual({ outcome: 'performed', result: { sent: true } });
    expect(notPerformed!.headers.get('If-Match')).toBe('*');
    expect(notPerformed!.body).toEqual({ outcome: 'notPerformed' });
  });

  it('surfaces a refused transition as OperationRejected', async () => {
    const { sdk } = sdkWith(['integration'], () =>
      json({ error: 'invalid_lifecycle_transition', detail: 'operation is running' }, 409),
    );
    const error = await sdk
      .reconcileOperation(OPERATION_ID, { outcome: 'notPerformed' })
      .catch((err: unknown) => err);
    expect((error as OperationRejected).code).toBe('invalid_lifecycle_transition');
  });
});

describe('wait events', () => {
  const held = {
    eventId: 'evt-1',
    event: 'deploy',
    correlation: 'c-1',
    payload: { sha: 'abc' },
    receivedAt: '2026-10-10T00:00:00Z',
  };

  it('delivers with contractVersion after negotiating, and returns the disposition', async () => {
    const { sdk, calls } = sdkWith(['wait'], () =>
      json({ disposition: 'created', event: held }, 201),
    );

    const delivered = await sdk.deliverWaitEvent({
      event: 'deploy',
      eventId: 'evt-1',
      correlation: 'c-1',
      payload: { sha: 'abc' },
    });

    expect(delivered).toEqual({ disposition: 'created', event: held });
    expect(calls[0]!.url.endsWith('/sdk')).toBe(true);
    const [post] = posts(calls);
    expect(post!.url).toBe('http://localhost:3001/api/v1/tasks/task-1/wait-events');
    expect(post!.body).toEqual({
      contractVersion: 1,
      event: 'deploy',
      eventId: 'evt-1',
      correlation: 'c-1',
      payload: { sha: 'abc' },
    });
  });

  it('sends a null payload and no correlation when none is given', async () => {
    const { sdk, calls } = sdkWith(['wait'], () => json({ disposition: 'existing', event: held }));
    await sdk.deliverWaitEvent({ event: 'deploy', eventId: 'evt-1' });
    expect(posts(calls)[0]!.body).toEqual({
      contractVersion: 1,
      event: 'deploy',
      eventId: 'evt-1',
      payload: null,
    });
  });

  it('refuses to deliver to a server that does not speak the contract', async () => {
    const calls: string[] = [];
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      fetch: (async (input: RequestInfo | URL, init?: RequestInit) => {
        calls.push(`${init?.method ?? 'GET'} ${String(input)}`);
        return json({ version: '1.0', taskId: 'task-1', capabilities: [] });
      }) as typeof fetch,
    });
    const error = await sdk
      .deliverWaitEvent({ event: 'e', eventId: 'i' })
      .catch((err: unknown) => err);
    expect((error as UnsupportedContract).code).toBe('unsupported_contract_version');
    expect(calls.some(call => call.startsWith('POST'))).toBe(false);
  });

  it('surfaces a full buffer and an eventId conflict as OperationRejected with their codes', async () => {
    const answers = [
      json({ error: 'event_buffer_full', detail: 'task-1 buffers at most 256 events' }, 429),
      json(
        {
          error: 'operation_key_conflict',
          detail: 'evt-1 was delivered with other content',
          field: 'eventId',
        },
        409,
      ),
    ];
    const { sdk } = sdkWith(['wait'], () => answers.shift()!);

    const full = await sdk
      .deliverWaitEvent({ event: 'deploy', eventId: 'evt-1' })
      .catch((err: unknown) => err);
    expect(full).toBeInstanceOf(OperationRejected);
    expect((full as OperationRejected).code).toBe('event_buffer_full');
    expect((full as OperationRejected).status).toBe(429);

    const conflict = await sdk
      .deliverWaitEvent({ event: 'deploy', eventId: 'evt-1' })
      .catch((err: unknown) => err);
    expect((conflict as OperationRejected).code).toBe('operation_key_conflict');
    expect((conflict as OperationRejected).body.field).toBe('eventId');
  });

  it('lists the buffered and consumed events', async () => {
    const consumed = {
      ...held,
      eventId: 'evt-2',
      consumedBy: OPERATION_ID,
      consumedAt: '2026-10-10T00:00:01Z',
    };
    const { sdk, calls } = sdkWith(['wait'], () => json({ events: [held, consumed] }));

    const events = await sdk.listWaitEvents();

    expect(events).toEqual([held, consumed]);
    expect(calls.at(-1)!.method).toBe('GET');
    expect(calls.at(-1)!.url).toBe('http://localhost:3001/api/v1/tasks/task-1/wait-events');
  });
});

describe('GW2 error codes', () => {
  it('lists every code in the Rust ContractErrorCode::ALL order', () => {
    expect(CONTRACT_ERROR_CODES.slice(-7)).toEqual([
      'effect_ambiguous',
      'wait_timed_out',
      'event_buffer_full',
      'not_registered',
      'run_not_found',
      'condition_unknown',
      'completion_gate_unmet',
    ]);
    expect(CONTRACT_ERROR_CODES).toHaveLength(28);
  });

  it('recognises the new codes as contract errors', () => {
    for (const code of [
      'effect_ambiguous',
      'wait_timed_out',
      'event_buffer_full',
      'not_registered',
    ]) {
      expect(isContractErrorBody({ error: code, detail: 'd' })).toBe(true);
    }
  });

  it('maps a not_registered refusal to OperationRejected', async () => {
    const { sdk } = sdkWith(['workflow'], () =>
      json({ error: 'not_registered', detail: "no workflow command 'x'", field: 'command' }, 400),
    );
    const error = await sdk
      .startOperation({ kind: 'workflow', key: 'k', command: 'x' })
      .catch((err: unknown) => err);
    expect((error as OperationRejected).code).toBe('not_registered');
  });

  it('waitOperation throws OperationNotSucceeded for an effect_ambiguous block', async () => {
    const { sdk } = sdkWith(['integration'], () =>
      json(
        record('blocked', {
          error: { error: 'effect_ambiguous', detail: 'response never came' },
          pinned: { name: 'notify-n8n', digest: 'sha256:01', idempotent: false },
        }),
      ),
    );
    const error = await sdk.waitOperation(OPERATION_ID).catch((err: unknown) => err);
    expect(error).toBeInstanceOf(OperationNotSucceeded);
    expect((error as OperationNotSucceeded).operation.error?.error).toBe('effect_ambiguous');
    expect((error as OperationNotSucceeded).operation.pinned?.name).toBe('notify-n8n');
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
