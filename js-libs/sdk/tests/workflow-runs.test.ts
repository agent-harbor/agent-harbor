/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Client-side handling of durable workflow-graph runs (GW4,
 * `specs/Graph-Workflows.md` §"Lowering and durable execution").
 *
 * Why a stubbed `fetch`: these cases pin what the CLIENT puts on the wire and
 * what it does with an answer — that a definition the SDK's validator refuses
 * is never sent, that asset bytes travel as UTF-8 text, that a wait returns
 * only for a succeeded run and is paced against a server that answers early,
 * that cancel carries its precondition. A blocked run or a server that
 * predates runs cannot be provoked on demand from a real server. The positive
 * paths against the real server run in the GW4 end-to-end test in
 * `crates/ah-rest-server/tests/gw_structured_execution.rs`.
 *
 * Each test writes its requests to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { createHash } from 'node:crypto';
import { appendFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  TaskOrchestrationSDK,
  UnsupportedContract,
  WorkflowDefinitionRejected,
  WorkflowRunNotSucceeded,
  WorkflowRunWaitTimeout,
  defaultWorkflowGraphContract,
  type WorkflowRunStatus,
  type WorkflowRunView,
} from '../src/index.js';

const RUN_ID = 'run_0123456789abcdef0123456789abcdef';
let logPath = '';

beforeEach(context => {
  const slug = context.task.name.replace(/[^a-z0-9]+/gi, '-').slice(0, 80);
  logPath = join(tmpdir(), `agent-harbor-ts-sdk-gw4-${slug}-${process.pid}-${Date.now()}.log`);
  appendFileSync(logPath, `test: ${context.task.name}\n`);
  context.onTestFailed(() => {
    console.log(`TS_SDK_TEST_LOG path=${logPath} size=${statSync(logPath).size}`);
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function sha256(text: string): string {
  return `sha256:${createHash('sha256').update(Buffer.from(text, 'utf8')).digest('hex')}`;
}

function view(status: WorkflowRunStatus, extra: Record<string, unknown> = {}): WorkflowRunView {
  return {
    graphSchemaVersion: 2,
    run: {
      contractVersion: 1,
      id: RUN_ID,
      taskId: 'task-1',
      key: 'nightly',
      definitionDigest: 'sha256:00',
      definition: WAIT_DEFINITION as never,
      requestDigest: 'sha256:01',
      status,
      revision: 3,
      input: null,
      depth: 1,
      rounds: [],
      budgets: { iterationsUsed: 0, runningOperations: 0 },
      events: [],
      createdBy: { role: 'manager', subject: 'manager:task-1' },
      createdAt: 't',
      updatedAt: 't',
      ...extra,
    },
    nodes: [],
  };
}

const WAIT_DEFINITION = {
  id: 'w',
  schemaVersion: 1,
  body: { kind: 'wait', id: 'hold', until: { on: 'event', event: 'go' } },
};

const SCRIPT = 'echo é\n';
const SCRIPT_DEFINITION = {
  id: 's',
  schemaVersion: 1,
  assets: [{ path: 'step.sh', digest: sha256(SCRIPT) }],
  body: { kind: 'script', id: 'step', asset: 'step.sh' },
};

interface Call {
  method: string;
  url: string;
  headers: Headers;
  body: unknown;
  at: number;
}

function sdkWith(
  handler: (call: Call) => Response,
  options: { runs?: boolean } = {},
): { sdk: TaskOrchestrationSDK; calls: Call[] } {
  const calls: Call[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const call: Call = {
      method: init?.method ?? 'GET',
      url: String(input),
      headers: new Headers(init?.headers),
      body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
      at: Date.now(),
    };
    calls.push(call);
    appendFileSync(logPath, `${call.method} ${call.url} ${JSON.stringify(call.body)}\n`);
    if (call.url.endsWith('/sdk')) {
      const contracts: Record<string, unknown> = {
        operations: { versions: [1], kinds: ['session', 'script', 'wait'], lifecycle: [] },
        workflowGraph: defaultWorkflowGraphContract(),
        workflowRegistry: { versions: [1] },
      };
      if (options.runs !== false) {
        contracts['workflowRuns'] = {
          versions: [1],
          lifecycle: ['cancel'],
          builtinGates: ['review'],
        };
      }
      return json({
        version: '1.0',
        taskId: 'task-1',
        capabilities: [],
        contracts,
        limits: { memoryPerFileBytes: 1, memoryTotalBytes: 1, graphNodes: 512, graphDepth: 32 },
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

const nonDiscovery = (calls: Call[]) => calls.filter(call => !call.url.endsWith('/sdk'));

describe('starting a workflow run', () => {
  it('refuses a server that does not run workflow graphs, before sending anything', async () => {
    const { sdk, calls } = sdkWith(() => json({}), { runs: false });
    await expect(
      sdk.startWorkflowRun({ definition: WAIT_DEFINITION }, { key: 'k' }),
    ).rejects.toBeInstanceOf(UnsupportedContract);
    expect(nonDiscovery(calls)).toEqual([]);
  });

  it('validates the definition client-side and sends nothing it refuses', async () => {
    const { sdk, calls } = sdkWith(() => json({}));
    const invalid = { ...WAIT_DEFINITION, body: { kind: 'sequence', id: 'x', steps: 'nope' } };
    const error = await sdk
      .startWorkflowRun({ definition: invalid }, { key: 'k' })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(WorkflowDefinitionRejected);
    expect((error as WorkflowDefinitionRejected).diagnostics[0]!.field).toBe('body.steps');
    // A script asset whose bytes do not match its pin is refused too.
    const tampered = await sdk
      .startWorkflowRun(
        { definition: SCRIPT_DEFINITION, assets: { 'step.sh': 'echo changed\n' } },
        { key: 'k' },
      )
      .catch((caught: unknown) => caught);
    expect(tampered).toBeInstanceOf(WorkflowDefinitionRejected);
    expect(nonDiscovery(calls)).toEqual([]);
  });

  it('sends the definition, input and asset bytes as UTF-8 text', async () => {
    const { sdk, calls } = sdkWith(() => json({ disposition: 'created', ...view('running') }, 201));
    const started = await sdk.startWorkflowRun(
      {
        definition: SCRIPT_DEFINITION,
        assets: new Map([['step.sh', new TextEncoder().encode(SCRIPT)]]),
      },
      { key: 'nightly', input: { n: 1 } },
    );
    expect(started.disposition).toBe('created');
    const [post] = nonDiscovery(calls);
    expect(post!.method).toBe('POST');
    expect(post!.url).toBe('http://localhost:3001/api/v1/tasks/task-1/workflow-runs');
    expect(post!.body).toEqual({
      contractVersion: 1,
      key: 'nightly',
      definition: SCRIPT_DEFINITION,
      assets: { 'step.sh': SCRIPT },
      input: { n: 1 },
    });
    // A Record of text travels unchanged; a definition without assets sends none.
    await sdk.startWorkflowRun(
      { definition: SCRIPT_DEFINITION, assets: { 'step.sh': SCRIPT } },
      { key: 'again' },
    );
    await sdk.startWorkflowRun({ definition: WAIT_DEFINITION }, { key: 'plain' });
    const posts = nonDiscovery(calls);
    expect((posts[1]!.body as { assets: unknown }).assets).toEqual({ 'step.sh': SCRIPT });
    expect(posts[2]!.body).toEqual({
      contractVersion: 1,
      key: 'plain',
      definition: WAIT_DEFINITION,
    });
  });

  it('names the agent its session nodes launch only when asked to, and validates a computed prompt', async () => {
    const { sdk, calls } = sdkWith(() => json({ disposition: 'created', ...view('running') }, 201));
    const RENDERED = {
      id: 'r',
      schemaVersion: 1,
      assets: [{ path: 'step.sh', digest: sha256(SCRIPT) }],
      body: {
        kind: 'sequence',
        id: 'main',
        steps: [
          {
            kind: 'script',
            id: 'render',
            asset: 'step.sh',
            outputSchema: { type: 'object', properties: { prompt: { type: 'string' } } },
          },
          {
            kind: 'session',
            id: 'work',
            role: 'implementation',
            prompt: { op: 'ref', path: 'render.prompt' },
          },
        ],
      },
    };
    await sdk.startWorkflowRun(
      { definition: RENDERED, assets: { 'step.sh': SCRIPT } },
      { key: 'campaign', agent: 'codex' },
    );
    const [post] = nonDiscovery(calls);
    expect((post!.body as { agent?: string }).agent).toBe('codex');
    expect((post!.body as { definition: unknown }).definition).toEqual(RENDERED);
    // A computed prompt that is not a string is refused before anything is sent.
    const mistyped = structuredClone(RENDERED);
    (mistyped.body.steps[1] as { prompt: unknown }).prompt = {
      op: 'length',
      arg: { op: 'ref', path: 'render.prompt' },
    };
    const refused = await sdk
      .startWorkflowRun({ definition: mistyped, assets: { 'step.sh': SCRIPT } }, { key: 'bad' })
      .catch((caught: unknown) => caught);
    expect(refused).toBeInstanceOf(WorkflowDefinitionRejected);
    expect((refused as WorkflowDefinitionRejected).diagnostics.map(d => [d.code, d.field])).toEqual(
      [['type_mismatch', 'body.steps[1].prompt']],
    );
    expect(nonDiscovery(calls)).toHaveLength(1);
  });

  it('refuses asset bytes that are not UTF-8', async () => {
    const { sdk, calls } = sdkWith(() => json({}));
    await expect(
      sdk.startWorkflowRun(
        { definition: SCRIPT_DEFINITION, assets: new Map([['step.sh', new Uint8Array([0xff])]]) },
        { key: 'k' },
      ),
    ).rejects.toThrow(/not valid UTF-8/);
    expect(nonDiscovery(calls)).toEqual([]);
  });
});

describe('reading, waiting for and cancelling a run', () => {
  it('reads and lists runs at their routes', async () => {
    const { sdk, calls } = sdkWith(call =>
      call.url.endsWith('/workflow-runs')
        ? json({ runs: [view('running').run] })
        : json(view('running')),
    );
    expect((await sdk.readWorkflowRun(RUN_ID)).run.id).toBe(RUN_ID);
    expect(await sdk.listWorkflowRuns()).toHaveLength(1);
    expect(nonDiscovery(calls).map(call => call.url)).toEqual([
      `http://localhost:3001/api/v1/tasks/task-1/workflow-runs/${RUN_ID}`,
      'http://localhost:3001/api/v1/tasks/task-1/workflow-runs',
    ]);
  });

  it('waits until the run succeeds, pacing a server that answers early', async () => {
    let answers = 0;
    const { sdk, calls } = sdkWith(() => {
      answers += 1;
      return json(answers < 3 ? view('running') : view('succeeded', { output: { ok: true } }));
    });
    const output = await sdk.waitWorkflowRun<{ ok: boolean }>(RUN_ID);
    expect(output).toEqual({ ok: true });
    const waits = nonDiscovery(calls);
    expect(waits).toHaveLength(3);
    expect(waits[0]!.url).toContain(`/workflow-runs/${RUN_ID}/wait?timeoutMs=30000`);
    for (let i = 1; i < waits.length; i++) {
      expect(waits[i]!.at - waits[i - 1]!.at).toBeGreaterThanOrEqual(150);
    }
  });

  it('throws for a blocked, failed or cancelled run, carrying the view', async () => {
    for (const [status, extra] of [
      [
        'blocked',
        {
          blockers: [{ code: 'condition_unknown', detail: 'the test is unknown', nodeId: 'check' }],
        },
      ],
      ['failed', { error: { error: 'completion_gate_unmet', detail: 'only 1 clean reviewer' } }],
      ['cancelled', { error: { error: 'cancelled', detail: 'by manager' } }],
    ] as const) {
      const { sdk } = sdkWith(() => json(view(status, extra)));
      const error = await sdk.waitWorkflowRunView(RUN_ID).catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(WorkflowRunNotSucceeded);
      expect((error as WorkflowRunNotSucceeded).view.run.status).toBe(status);
      expect(String((error as Error).message)).toMatch(
        /condition_unknown|completion_gate_unmet|cancelled/,
      );
    }
  });

  it('honours its own deadline', async () => {
    const { sdk, calls } = sdkWith(() => json(view('running')));
    await expect(sdk.waitWorkflowRunView(RUN_ID, { timeoutMs: 50 })).rejects.toBeInstanceOf(
      WorkflowRunWaitTimeout,
    );
    expect(nonDiscovery(calls)[0]!.url).toContain('timeoutMs=50');
  });

  it('cancels with the ETag precondition', async () => {
    const { sdk, calls } = sdkWith(() => json(view('cancelled')));
    await sdk.cancelWorkflowRun(RUN_ID, '"run-r3"');
    await sdk.cancelWorkflowRun(RUN_ID);
    const [first, second] = nonDiscovery(calls);
    expect(first!.method).toBe('POST');
    expect(first!.url).toBe(
      `http://localhost:3001/api/v1/tasks/task-1/workflow-runs/${RUN_ID}/cancel`,
    );
    expect(first!.headers.get('If-Match')).toBe('"run-r3"');
    expect(second!.headers.get('If-Match')).toBe('*');
  });
});
