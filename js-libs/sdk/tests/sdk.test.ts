/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import {
  BudgetExhausted,
  FeedbackSessionRequired,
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

  it('reads a task-scoped session resource with an encoded id', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      expect(init?.method).toBeUndefined();
      expect(new Headers(init?.headers).get('Authorization')).toBe('AhSdkToken token-1');
      expect(String(input)).toBe('http://localhost:3001/api/v1/sessions/session%2F1');
      return json({ id: 'session/1', status: 'completed' });
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(sdk.readSession('session/1')).resolves.toMatchObject({
      id: 'session/1',
      status: 'completed',
    });
  });

  it('speculation reaches the server: isolation, the exploration record and the continuation', async () => {
    const calls: Array<{ method: string; url: string; body: unknown }> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({
        method: init?.method ?? 'GET',
        url,
        body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
      });
      if (url.endsWith('/sub-sessions')) return json({ id: 'ses-a', status: 'queued' }, 201);
      if (url.endsWith('/exploration')) return json({ id: '7', exploration: {} });
      throw new Error(`unexpected URL ${url}`);
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await sdk.spawnSession({ role: 'research', prompt: 'explore a', workingCopy: 'worktree' });
    await sdk.feedback.explore('7', {
      maxConcurrent: 2,
      answers: [{ answer: 'a', sessionId: 'ses-a', state: 'exploring' }],
    });
    await sdk.spawnSession({
      role: 'research',
      prompt: 'narrowed brief',
      continuesFrom: 'ses-a',
      workingCopy: 'inherit',
    });

    expect(calls.map(call => `${call.method} ${call.url}`)).toEqual([
      'POST http://localhost:3001/api/v1/tasks/task-1/sub-sessions',
      'PUT http://localhost:3001/api/v1/tasks/task-1/feedback/7/exploration',
      'POST http://localhost:3001/api/v1/tasks/task-1/sub-sessions',
    ]);
    expect(calls[0].body).toMatchObject({ workingCopy: 'worktree' });
    expect(calls[1].body).toEqual({
      maxConcurrent: 2,
      answers: [{ answer: 'a', sessionId: 'ses-a', state: 'exploring' }],
    });
    expect(calls[2].body).toMatchObject({ continuesFrom: 'ses-a', workingCopy: 'inherit' });
  });

  it('a feedback request names the session the SDK runs in', async () => {
    const bodies: unknown[] = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      expect(String(input)).toBe('http://localhost:3001/api/v1/tasks/task-1/feedback');
      expect(init?.method).toBe('POST');
      bodies.push(JSON.parse(String(init?.body)));
      return json({ id: 'fb-1', status: 'pending' }, 201);
    });
    vi.stubEnv('AH_SESSION_ID', 'ses-from-env');
    try {
      const fromEnv = new TaskOrchestrationSDK({
        baseUrl: 'http://localhost:3001/api/v1',
        token: 'token-1',
        taskId: 'task-1',
        fetch: fetchMock as typeof fetch,
      });
      await fromEnv.feedback.queue({ type: 'question', question: 'Ship it?' });
      // A session the request names itself wins over the environment's.
      await fromEnv.feedback.ask({ type: 'question', question: 'Now?', sessionId: 'ses-own' });
      const fromOption = new TaskOrchestrationSDK({
        baseUrl: 'http://localhost:3001/api/v1',
        token: 'token-1',
        taskId: 'task-1',
        sessionId: 'ses-option',
        fetch: fetchMock as typeof fetch,
      });
      await fromOption.feedback.queue({ type: 'question', question: 'Later?' });
    } finally {
      vi.unstubAllEnvs();
    }

    expect(bodies).toEqual([
      { type: 'question', question: 'Ship it?', sessionId: 'ses-from-env' },
      { type: 'question', question: 'Now?', sessionId: 'ses-own' },
      { type: 'question', question: 'Later?', sessionId: 'ses-option' },
    ]);
  });

  it('a feedback request with no session is refused before the server is called', async () => {
    const fetchMock = vi.fn(async () => json({ id: 'fb-1', status: 'pending' }, 201));
    // Blank is no session: the variable an unrelated launcher left empty
    // must not be sent as one.
    vi.stubEnv('AH_SESSION_ID', '  ');
    try {
      const sdk = new TaskOrchestrationSDK({
        baseUrl: 'http://localhost:3001/api/v1',
        token: 'token-1',
        taskId: 'task-1',
        fetch: fetchMock as typeof fetch,
      });
      const refused = sdk.feedback.queue({ type: 'question', question: 'Ship it?' });
      await expect(refused).rejects.toBeInstanceOf(FeedbackSessionRequired);
      await expect(refused).rejects.toThrow(/sessionId/);
      await expect(
        sdk.feedback.ask({ type: 'question', question: 'Ship it?', sessionId: '' }),
      ).rejects.toBeInstanceOf(FeedbackSessionRequired);
    } finally {
      vi.unstubAllEnvs();
    }
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('cancelSession accepts the empty 200 the server answers a DELETE with', async () => {
    // `DELETE /sessions/{id}` answers `200` with no body. Parsing that as JSON
    // made every cancellation throw after the daemon had already cancelled.
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      expect(String(input)).toBe('http://localhost:3001/api/v1/sessions/ses-1');
      expect(init?.method).toBe('DELETE');
      return new Response('', { status: 200 });
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(sdk.cancelSession('ses-1')).resolves.toBeUndefined();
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
    expect(body.locked).toBe(false);
  });

  it('rejects a pre-aborted event subscription before starting fetch', async () => {
    const cancellation = new Error('operator cancelled before subscription');
    const abort = new AbortController();
    abort.abort(cancellation);
    const fetchMock = vi.fn();
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as unknown as typeof fetch,
    });

    const iterator = sdk.subscribeEvents('session-1', abort.signal);
    await expect(iterator.next()).rejects.toBe(cancellation);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('aborts an active event iterator and releases its response body', async () => {
    let cancelCount = 0;
    let receivedSignal: AbortSignal | null | undefined;
    const body = new ReadableStream<Uint8Array>({
      cancel() {
        cancelCount++;
      },
    });
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      receivedSignal = init?.signal;
      return new Response(body, {
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
      });
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });
    const abort = new AbortController();
    const cancellation = new Error('operator cancelled active stream');
    const iterator = sdk.subscribeEvents('session-1', abort.signal);
    const next = iterator.next();

    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledOnce());
    abort.abort(cancellation);

    await expect(next).rejects.toBe(cancellation);
    expect(receivedSignal).toBe(abort.signal);
    expect(cancelCount).toBe(1);
    expect(body.locked).toBe(false);
  });

  it('releases the reader after an event stream completes normally', async () => {
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(
          new TextEncoder().encode('data: {"type":"status","status":"completed"}\n\n'),
        );
        controller.close();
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

    const events: unknown[] = [];
    for await (const event of sdk.subscribeEvents('session-1')) events.push(event);

    expect(events).toEqual([{ type: 'status', status: 'completed' }]);
    expect(body.locked).toBe(false);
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

  // -------------------------------------------------------------------------
  // Task graphs (M16)
  // -------------------------------------------------------------------------

  it('pipeline emits per-item chains with NO barrier between stages', () => {
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
    });

    const milestones = [{ id: 'M1' }, { id: 'M2' }, { id: 'M3' }];
    const graph = sdk.pipeline(
      milestones,
      (_previous, milestone) => ({
        id: `impl-${milestone.id}`,
        role: 'implementation' as const,
        prompt: `Complete ${milestone.id}`,
      }),
      (previous, milestone) => ({
        id: `review-${milestone.id}`,
        role: 'reviewer' as const,
        prompt: `Review {{ inputs.${previous!.id}.summary }}`,
      }),
    );

    expect(graph.nodes.map(node => node.id)).toEqual([
      'impl-M1',
      'review-M1',
      'impl-M2',
      'review-M2',
      'impl-M3',
      'review-M3',
    ]);
    // The assertion that matters is the EDGE SET, not the node count: a review
    // depends on its OWN implementation and on nothing else. A review that
    // depended on all three would be a barrier, which is the shape this
    // constructor exists to avoid, and the node list alone would not show it.
    for (const milestone of milestones) {
      const review = graph.nodes.find(node => node.id === `review-${milestone.id}`);
      expect(review?.dependsOn).toEqual([`impl-${milestone.id}`]);
      const implementation = graph.nodes.find(node => node.id === `impl-${milestone.id}`);
      expect(implementation?.dependsOn).toEqual([]);
    }
    // And the fan-out width came from the INPUT, not from a fixture: three
    // milestones in, three chains out.
    expect(graph.nodes.filter(node => node.role === 'implementation')).toHaveLength(
      milestones.length,
    );
  });

  it('parallel adds exactly one barrier, and only when asked', () => {
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
    });

    const reviewers = ['correctness', 'security', 'perf'].map(lens => ({
      id: `review-${lens}`,
      role: 'reviewer' as const,
      prompt: `Review for ${lens}.`,
    }));

    const barriered = sdk.parallel(reviewers, {
      then: { id: 'decide', role: 'supervisor', prompt: 'CONTINUE / NEW_ROUND / COMPLETE' },
    });
    expect(barriered.nodes).toHaveLength(4);
    expect(barriered.nodes.at(-1)?.dependsOn).toEqual([
      'review-correctness',
      'review-security',
      'review-perf',
    ]);
    for (const reviewer of reviewers) {
      expect(barriered.nodes.find(node => node.id === reviewer.id)?.dependsOn).toEqual([]);
    }

    // Without `then` there is no barrier node at all — `parallel` must not
    // invent one.
    const bare = sdk.parallel(reviewers);
    expect(bare.nodes).toHaveLength(3);
    expect(bare.nodes.every(node => node.dependsOn?.length === 0)).toBe(true);
  });

  it('neither constructor reaches the server', async () => {
    // `pipeline` and `parallel` are CLIENT-SIDE: they add no server surface of
    // their own. A future implementation that asked the server to expand a
    // pipeline would pass every other assertion in this file.
    const fetchMock = vi.fn(async () => json({}));
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    sdk.pipeline([{ id: 'M1' }], (_previous, m) => ({
      id: `impl-${m.id}`,
      role: 'implementation',
      prompt: 'go',
    }));
    sdk.parallel([{ id: 'review', role: 'reviewer', prompt: 'go' }]);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('putGraph sends If-Match and readGraph reports the gate', async () => {
    let putBody: unknown;
    let ifMatch: string | null = null;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith('/tasks/task-1/graph') && init?.method === 'PUT') {
        ifMatch = new Headers(init.headers).get('If-Match');
        putBody = JSON.parse(String(init.body));
        return json({ etag: '"v2"', nodes: [], convergence: gate });
      }
      if (url.endsWith('/tasks/task-1/graph')) {
        return json({ graph: { nodes: [] }, etag: '"v2"', nodes: [], convergence: gate });
      }
      throw new Error(`unexpected URL ${url}`);
    });
    const gate = {
      cleanReviewers: 0,
      dirtyReviewers: 0,
      uncountedReviewers: [{ id: 'review-a', status: 'skipped' }],
      requiredCleanReviewers: 2,
      converged: false,
      stalled: true,
      reason: 'reviewer nodes are uncounted',
    };

    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await sdk.putGraph({ nodes: [{ id: 'a', role: 'implementation', prompt: 'go' }] }, '"v1"');
    expect(ifMatch).toBe('"v1"');
    expect(putBody).toEqual({ nodes: [{ id: 'a', role: 'implementation', prompt: 'go' }] });

    const read = await sdk.readGraph();
    expect(read.convergence.converged).toBe(false);
    expect(read.convergence.cleanReviewers).toBe(0);
  });

  it('a refused graph raises a typed error that names the cycle', async () => {
    const fetchMock = vi.fn(async () =>
      json(
        {
          error: 'graph_cycle',
          detail: 'the graph is not acyclic: a -> b -> c -> a',
          cycle: ['a', 'b', 'c', 'a'],
          node: 'a',
        },
        400,
      ),
    );
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(sdk.putGraph({ nodes: [] })).rejects.toMatchObject({
      name: 'GraphRejected',
      error: 'graph_cycle',
      cycle: ['a', 'b', 'c', 'a'],
    });
  });

  it('budget() reads the ceiling and never offers a way to raise it', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      expect(init?.method ?? 'GET').toBe('GET');
      expect(String(input)).toBe('http://localhost:3001/api/v1/tasks/task-1/budget');
      return json({
        unit: 'tokens',
        total: 200000,
        spent: 140000,
        remaining: 60000,
        reserved: 40000,
        breakdown: { asks: 0, sessions: 140000 },
      });
    });
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(sdk.budget()).resolves.toMatchObject({
      unit: 'tokens',
      total: 200000,
      remaining: 60000,
      reserved: 40000,
    });

    // There is no setter. Asserted rather than merely absent, because "we did
    // not add one" is a property a later author undoes by accident: the ceiling
    // is set at task creation and a Manager that wants more asks the user.
    for (const forbidden of ['setBudget', 'writeBudget', 'putBudget', 'raiseBudget']) {
      expect(forbidden in sdk).toBe(false);
    }
  });

  it('a spend refusal is a typed BudgetExhausted carrying the numbers', async () => {
    // The `429` a Manager has to act on. It must be distinguishable from the
    // ask-COUNT ceiling, which is also a 429 and calls for a different
    // response — "this loop is looping" rather than "ask the user for more
    // budget" — so the discriminator is the machine-readable code, never prose.
    const fetchMock = vi.fn(async () =>
      json(
        {
          error: 'budget_exhausted',
          unit: 'tokens',
          remaining: 60000,
          reserved: 40000,
          available: 20000,
          required: 40000,
          detail: "a 'reviewer' sub-session needs 40000 tokens and this task has 20000 available",
        },
        429,
      ),
    );
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    const error = await sdk
      .spawnSession({ role: 'reviewer', prompt: 'Review it.' })
      .catch((err: unknown) => err);
    expect(error).toBeInstanceOf(BudgetExhausted);
    expect(error).toMatchObject({
      name: 'BudgetExhausted',
      status: 429,
      unit: 'tokens',
      remaining: 60000,
      reserved: 40000,
      available: 20000,
      required: 40000,
    });
  });

  it('the ask-count ceiling stays a plain SdkError, not a BudgetExhausted', async () => {
    // The control for the test above. Both are 429; only one means "the spend
    // ceiling would not cover this". Without this, `BudgetExhausted` could be
    // "any 429" and a Manager would ask the user to raise a budget that was
    // never the problem.
    const fetchMock = vi.fn(async () =>
      json({ detail: 'task t-1 has reached its ask ceiling of 2000' }, 429),
    );
    const sdk = new TaskOrchestrationSDK({
      baseUrl: 'http://localhost:3001/api/v1',
      token: 'token-1',
      taskId: 'task-1',
      fetch: fetchMock as typeof fetch,
    });

    const error = await sdk.ask({ prompt: 'Is this safe?' }).catch((err: unknown) => err);
    expect(error).not.toBeInstanceOf(BudgetExhausted);
    expect((error as Error).name).toBe('SdkError');
  });
});

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
