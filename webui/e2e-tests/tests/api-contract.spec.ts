/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

// These tests hit the Rust mock REST server directly. `start-servers.sh` spawns
// it on a dynamic port and exports MOCK_API_BASE_URL, which the `api-tests`
// project in playwright.config.ts uses as its baseURL — so the integration this
// suite was once waiting on is in place.
test.describe('API Contract Tests', () => {
  test.describe('Agents API', () => {
    test('GET /api/v1/agents returns correct schema', async ({ request }) => {
      const response = await request.get('/api/v1/agents');
      expect(response.ok()).toBeTruthy();

      const data = await response.json();
      expect(data).toHaveProperty('items');
      expect(Array.isArray(data.items)).toBe(true);

      // Check each agent has required properties
      data.items.forEach((agent: any) => {
        expect(agent).toHaveProperty('type');
        expect(typeof agent.type).toBe('string');
        expect(agent).toHaveProperty('versions');
        expect(Array.isArray(agent.versions)).toBe(true);
        // Per specs/REST-Service/API.md the agent capability entry is
        // exactly `{ type, versions }` (see the `GET /api/v1/agents` example),
        // and the contract type `AgentCapability` carries no other fields.
        expect(agent.versions.every((version: unknown) => typeof version === 'string')).toBe(true);
      });
    });
  });

  test.describe('Runtimes API', () => {
    test('GET /api/v1/runtimes returns correct schema', async ({ request }) => {
      const response = await request.get('/api/v1/runtimes');
      expect(response.ok()).toBeTruthy();

      const data = await response.json();
      expect(data).toHaveProperty('items');
      expect(Array.isArray(data.items)).toBe(true);

      // Check each runtime has required properties
      data.items.forEach((runtime: any) => {
        expect(runtime).toHaveProperty('type');
        expect(typeof runtime.type).toBe('string');
      });
    });
  });

  test.describe('Executors API', () => {
    test('GET /api/v1/executors returns correct schema', async ({ request }) => {
      const response = await request.get('/api/v1/executors');
      expect(response.ok()).toBeTruthy();

      const data = await response.json();
      expect(data).toHaveProperty('items');
      expect(Array.isArray(data.items)).toBe(true);

      // Check each executor has required properties
      data.items.forEach((executor: any) => {
        expect(executor).toHaveProperty('id');
        expect(executor).toHaveProperty('os');
        expect(executor).toHaveProperty('arch');
        expect(executor).toHaveProperty('snapshotCapabilities');
        expect(Array.isArray(executor.snapshotCapabilities)).toBe(true);
      });
    });
  });

  test.describe('Sessions API', () => {
    test('GET /api/v1/sessions returns correct schema', async ({ request }) => {
      const response = await request.get('/api/v1/sessions');
      expect(response.ok()).toBeTruthy();

      const data = await response.json();
      expect(data).toHaveProperty('items');
      expect(Array.isArray(data.items)).toBe(true);
      // specs/REST-Service/API.md: "Pagination: `page`, `perPage` query
      // params; responses include `nextPage` and `total`." The contract type is
      // `SessionListResponse { items, nextPage?, total }` — there is no nested
      // `pagination` object (that was the retired pre-M11 mock's shape).
      expect(data).toHaveProperty('total');
      expect(typeof data.total).toBe('number');
      if (data.nextPage !== undefined) {
        expect(typeof data.nextPage).toBe('string');
      }
    });

    test('GET /api/v1/sessions with filters works', async ({ request }) => {
      const response = await request.get('/api/v1/sessions?status=running&page=1&perPage=10');
      expect(response.ok()).toBeTruthy();

      const data = await response.json();
      expect(data).toHaveProperty('items');
      expect(Array.isArray(data.items)).toBe(true);
      expect(data).toHaveProperty('total');
    });

    test('POST /api/v1/tasks creates session correctly', async ({ request }) => {
      const taskData = {
        prompt: 'Test task creation',
        repo: {
          mode: 'git',
          url: 'https://github.com/test/repo.git',
          branch: 'main',
        },
        // `CreateTaskRequest` takes `agents` as an array with a `count`, and
        // `output` is required — see the request example under
        // `POST /api/v1/tasks` in specs/REST-Service/API.md.
        agents: [
          {
            type: 'claude-code',
            version: 'latest',
            count: 1,
          },
        ],
        runtime: {
          type: 'devcontainer',
        },
        output: {
          format: 'json',
          flavor: 'ah',
        },
      };

      const response = await request.post('/api/v1/tasks', {
        headers: {
          'Content-Type': 'application/json',
        },
        data: taskData,
      });

      expect(response.status()).toBe(201);

      const data = await response.json();
      // Response contract: `{ task_id, session_ids, status, links }`.
      expect(data).toHaveProperty('task_id');
      expect(typeof data.task_id).toBe('string');
      expect(data).toHaveProperty('session_ids');
      expect(Array.isArray(data.session_ids)).toBe(true);
      expect(data).toHaveProperty('status');
      expect(data).toHaveProperty('links');
      expect(data.links).toHaveProperty('self');
      expect(data.links).toHaveProperty('events');
      expect(data.links).toHaveProperty('logs');
    });

    test('GET /api/v1/sessions/:id returns session details', async ({ request }) => {
      // First create a session
      const taskData = {
        prompt: 'Test session retrieval',
        repo: {
          mode: 'git',
          url: 'https://github.com/test/repo.git',
          branch: 'main',
        },
        // `CreateTaskRequest` takes `agents` as an array with a `count`, and
        // `output` is required — see the request example under
        // `POST /api/v1/tasks` in specs/REST-Service/API.md.
        agents: [
          {
            type: 'claude-code',
            version: 'latest',
            count: 1,
          },
        ],
        runtime: {
          type: 'devcontainer',
        },
        output: {
          format: 'json',
          flavor: 'ah',
        },
      };

      const createResponse = await request.post('/api/v1/tasks', {
        data: taskData,
      });
      const createData = await createResponse.json();
      // A task may spawn several sessions; the per-session endpoints below act
      // on the first one. See the `session_ids` note under POST /api/v1/tasks.
      const sessionId = createData.session_ids[0];

      // Now retrieve the session
      const response = await request.get(`/api/v1/sessions/${sessionId}`);
      expect(response.ok()).toBeTruthy();

      const session = await response.json();
      expect(session).toHaveProperty('id', sessionId);
      expect(session).toHaveProperty('status');
      expect(session).toHaveProperty('createdAt');
      expect(session).toHaveProperty('links');
    });

    test('GET /api/v1/sessions/:id returns 404 for non-existent session', async ({ request }) => {
      const response = await request.get('/api/v1/sessions/non-existent-id');
      expect(response.status()).toBe(404);

      const error = await response.json();
      expect(error).toHaveProperty('type');
      expect(error).toHaveProperty('title');
      expect(error).toHaveProperty('status', 404);
      expect(error).toHaveProperty('detail');
    });

    test('POST /api/v1/sessions/:id/stop works correctly', async ({ request }) => {
      // First create a session
      const taskData = {
        prompt: 'Test session stop',
        repo: {
          mode: 'git',
          url: 'https://github.com/test/repo.git',
          branch: 'main',
        },
        // `CreateTaskRequest` takes `agents` as an array with a `count`, and
        // `output` is required — see the request example under
        // `POST /api/v1/tasks` in specs/REST-Service/API.md.
        agents: [
          {
            type: 'claude-code',
            version: 'latest',
            count: 1,
          },
        ],
        runtime: {
          type: 'devcontainer',
        },
        output: {
          format: 'json',
          flavor: 'ah',
        },
      };

      const createResponse = await request.post('/api/v1/tasks', {
        data: taskData,
      });
      const createData = await createResponse.json();
      // A task may spawn several sessions; the per-session endpoints below act
      // on the first one. See the `session_ids` note under POST /api/v1/tasks.
      const sessionId = createData.session_ids[0];

      // Now stop the session
      const response = await request.post(`/api/v1/sessions/${sessionId}/stop`);
      expect(response.ok()).toBeTruthy();

      // The spec (API.md "Stop / Cancel") defines the effect — "graceful stop
      // (agent asked to wrap up)" — but no response body; the handler is
      // `ServerResult<()>`. Assert the observable effect instead of the retired
      // mock's invented `{status:'accepted'}` envelope.
      const session = await (await request.get(`/api/v1/sessions/${sessionId}`)).json();
      expect(['stopping', 'stopped', 'cancelled', 'completed', 'queued']).toContain(session.status);
    });

    test('DELETE /api/v1/sessions/:id cancels session', async ({ request }) => {
      // First create a session
      const taskData = {
        prompt: 'Test session cancellation',
        repo: {
          mode: 'git',
          url: 'https://github.com/test/repo.git',
          branch: 'main',
        },
        // `CreateTaskRequest` takes `agents` as an array with a `count`, and
        // `output` is required — see the request example under
        // `POST /api/v1/tasks` in specs/REST-Service/API.md.
        agents: [
          {
            type: 'claude-code',
            version: 'latest',
            count: 1,
          },
        ],
        runtime: {
          type: 'devcontainer',
        },
        output: {
          format: 'json',
          flavor: 'ah',
        },
      };

      const createResponse = await request.post('/api/v1/tasks', {
        data: taskData,
      });
      const createData = await createResponse.json();
      // A task may spawn several sessions; the per-session endpoints below act
      // on the first one. See the `session_ids` note under POST /api/v1/tasks.
      const sessionId = createData.session_ids[0];

      // Now cancel the session. The spec ("DELETE /api/v1/sessions/{id} → force
      // terminate and cleanup") mandates the effect but not the status code;
      // the handler is `ServerResult<()>`, i.e. a success with an empty body.
      const response = await request.delete(`/api/v1/sessions/${sessionId}`);
      expect(response.ok()).toBeTruthy();

      // The effect is what matters: the session must be gone afterwards.
      const getResponse = await request.get(`/api/v1/sessions/${sessionId}`);
      expect(getResponse.status()).toBe(404);
    });

    test('GET /api/v1/sessions/:id/logs returns logs', async ({ request }) => {
      // First create a session
      const taskData = {
        prompt: 'Test logs retrieval',
        repo: {
          mode: 'git',
          url: 'https://github.com/test/repo.git',
          branch: 'main',
        },
        // `CreateTaskRequest` takes `agents` as an array with a `count`, and
        // `output` is required — see the request example under
        // `POST /api/v1/tasks` in specs/REST-Service/API.md.
        agents: [
          {
            type: 'claude-code',
            version: 'latest',
            count: 1,
          },
        ],
        runtime: {
          type: 'devcontainer',
        },
        output: {
          format: 'json',
          flavor: 'ah',
        },
      };

      const createResponse = await request.post('/api/v1/tasks', {
        data: taskData,
      });
      const createData = await createResponse.json();
      // A task may spawn several sessions; the per-session endpoints below act
      // on the first one. See the `session_ids` note under POST /api/v1/tasks.
      const sessionId = createData.session_ids[0];

      // Get logs
      const response = await request.get(`/api/v1/sessions/${sessionId}/logs`);
      expect(response.ok()).toBeTruthy();

      const data = await response.json();
      // Contract type `SessionLogsResponse { items, nextPage? }` — the same
      // `items`/`nextPage` pagination shape the spec mandates repo-wide
      // (API.md: "responses include `nextPage` and `total`"). The old `logs`
      // key came from the retired pre-M11 TypeScript mock.
      expect(data).toHaveProperty('items');
      expect(Array.isArray(data.items)).toBe(true);

      // Check log structure
      if (data.items.length > 0) {
        const log = data.items[0];
        expect(log).toHaveProperty('level');
        expect(log).toHaveProperty('message');
        expect(log).toHaveProperty('ts');
      }
    });

    test('GET /api/v1/sessions/:id/events establishes SSE stream', async ({ request, baseURL }) => {
      // First create a session
      const taskData = {
        prompt: 'Test SSE events',
        repo: {
          mode: 'git',
          url: 'https://github.com/test/repo.git',
          branch: 'main',
        },
        // `CreateTaskRequest` takes `agents` as an array with a `count`, and
        // `output` is required — see the request example under
        // `POST /api/v1/tasks` in specs/REST-Service/API.md.
        agents: [
          {
            type: 'claude-code',
            version: 'latest',
            count: 1,
          },
        ],
        runtime: {
          type: 'devcontainer',
        },
        output: {
          format: 'json',
          flavor: 'ah',
        },
      };

      const createResponse = await request.post('/api/v1/tasks', {
        headers: {
          'Content-Type': 'application/json',
        },
        data: taskData,
      });
      const createData = await createResponse.json();
      // A task may spawn several sessions; the per-session endpoints below act
      // on the first one. See the `session_ids` note under POST /api/v1/tasks.
      const sessionId = createData.session_ids[0];

      // Test SSE endpoint (basic connectivity test).
      //
      // Deliberately NOT `request.get()`: APIRequestContext buffers the whole
      // body before resolving, and this endpoint chains history onto an
      // infinite live tail that never closes — so it could only ever time out.
      // `fetch` resolves as soon as the response head arrives, which is all
      // these assertions need; abort afterwards to drop the open stream.
      const controller = new AbortController();
      try {
        const response = await fetch(`${baseURL}/api/v1/sessions/${sessionId}/events`, {
          signal: controller.signal,
        });

        expect(response.status).toBe(200);
        expect(response.headers.get('content-type')).toContain('text/event-stream');
        expect(response.headers.get('cache-control')).toBe('no-cache');
      } finally {
        controller.abort();
      }
    });
  });

  test.describe('Error Handling', () => {
    test('Invalid JSON returns 400 error', async ({ request }) => {
      const response = await request.post('/api/v1/tasks', {
        data: 'invalid json',
        headers: {
          'Content-Type': 'application/json',
        },
      });

      // Note: Express may handle this differently, but we test the pattern
      expect(response.status()).toBeGreaterThanOrEqual(400);
    });

    test('Missing required fields returns validation error', async ({ request }) => {
      const response = await request.post('/api/v1/tasks', {
        data: {},
      });

      expect(response.status()).toBeGreaterThanOrEqual(400);
    });
  });
});

// ---------------------------------------------------------------------------
// Inbox Prioritization M5: the mock server's `/api/v1/inbox` and the sessions'
// `cacheWarmth` validate against the Rust server's own OpenAPI document
// (`/api/v1/openapi.json`, generated from the contract types), so the WebUI's
// E2E tests run against the shape production serves.
// ---------------------------------------------------------------------------

type Schema = Record<string, any>;

/**
 * Validate `value` against an OpenAPI 3 schema, resolving `$ref`s in
 * `document`. Covers what the generated schemas use: `$ref`, `type` (one or a
 * list, `null` included), `enum`, `required`, `properties`, `items`,
 * `additionalProperties` (as a schema) and `allOf` / `oneOf` / `anyOf`.
 * Returns the problems found, each with the JSON path it was found at.
 */
function validate(value: unknown, schema: Schema, document: Schema, path = '$'): string[] {
  if (schema['$ref']) {
    const name = String(schema['$ref']).replace('#/components/schemas/', '');
    const target = document['components']?.['schemas']?.[name];
    if (!target) return [`${path}: unresolved ${schema['$ref']}`];
    return validate(value, target, document, path);
  }
  for (const part of schema['allOf'] ?? []) {
    const problems = validate(value, part, document, path);
    if (problems.length) return problems;
  }
  for (const key of ['oneOf', 'anyOf'] as const) {
    if (schema[key]) {
      const fits = (schema[key] as Schema[]).some(
        part => validate(value, part, document, path).length === 0,
      );
      if (!fits) return [`${path}: matches none of ${key}`];
    }
  }
  const types: string[] =
    schema['type'] === undefined
      ? []
      : Array.isArray(schema['type'])
        ? schema['type']
        : [schema['type']];
  if (value === null) {
    return types.length === 0 || types.includes('null') || schema['nullable']
      ? []
      : [`${path}: null is not ${types.join('|')}`];
  }
  const kind = Array.isArray(value) ? 'array' : Number.isInteger(value) ? 'integer' : typeof value;
  // `null` matches only a null (handled above), never another value.
  const typeFits = (type: string) => type === kind || (type === 'number' && kind === 'integer');
  if (types.length > 0 && !types.some(typeFits)) {
    return [`${path}: ${kind} is not ${types.join('|')}`];
  }
  if (schema['enum'] && !schema['enum'].includes(value)) {
    return [`${path}: ${JSON.stringify(value)} is not one of ${JSON.stringify(schema['enum'])}`];
  }
  const problems: string[] = [];
  if (Array.isArray(value) && schema['items']) {
    value.forEach((item, index) =>
      problems.push(...validate(item, schema['items'], document, `${path}[${index}]`)),
    );
  }
  if (kind === 'object') {
    const record = value as Record<string, unknown>;
    for (const required of schema['required'] ?? []) {
      if (!(required in record)) problems.push(`${path}: missing ${required}`);
    }
    for (const [key, child] of Object.entries(record)) {
      const property = schema['properties']?.[key];
      if (property) {
        problems.push(...validate(child, property, document, `${path}.${key}`));
      } else if (typeof schema['additionalProperties'] === 'object') {
        problems.push(
          ...validate(child, schema['additionalProperties'], document, `${path}.${key}`),
        );
      }
    }
  }
  return problems;
}

test.describe('Inbox API contract', () => {
  test('mock server inbox matches the server contract', async ({ request }) => {
    const mock = new MockServerClient();
    const context = mock.createTestContext('inbox-contract');
    const now = Date.now();
    await context.setSessionsState([
      {
        id: 'inbox-contract-warm',
        status: 'running',
        prompt: 'Contract: warm',
        priority: 'high',
        agent: {
          agent: { software: 'Opencode', version: 'latest' },
          model: 'claude-sonnet-4-5',
          count: 1,
          settings: {},
        },
      },
      { id: 'inbox-contract-question', status: 'stopped', prompt: 'Contract: question' },
    ]);
    await context.pushEvents('inbox-contract-warm', [
      {
        type: 'llm_request',
        model: 'claude-sonnet-4-5',
        messageCount: 3,
        responseSummary: 'done',
        hasToolCalls: false,
        usage: {
          source: 'proxy_response',
          inputTokens: 20,
          outputTokens: 400,
          cacheReadInputTokens: 0,
          cacheCreationInputTokens: 150_000,
        },
        isSessionTied: true,
        timestamp: now - 20_000,
        capture: { providerHost: 'api.anthropic.com' },
      },
      { type: 'session_awaiting_input', request: 'claude-stop-hook', timestamp: now - 15_000 },
    ]);
    await context.pushEvents('inbox-contract-question', [
      {
        type: 'agent_question',
        request: 'q-1',
        kind: 'free_form',
        prompt: 'Which branch?',
        options: [],
        timestamp: now - 60_000,
      },
      { type: 'session_awaiting_input', request: 'q-1', timestamp: now - 60_000 },
    ]);
    const query = new URLSearchParams(context.getQueryParams()).toString();

    const document = (await (await request.get('/api/v1/openapi.json')).json()) as Schema;
    const schemaOf = (name: string): Schema => {
      const schema = document['components']?.['schemas']?.[name];
      expect(schema, `the OpenAPI document defines ${name}`).toBeTruthy();
      return schema;
    };

    const inboxResponse = await request.get(`/api/v1/inbox?${query}`);
    expect(inboxResponse.ok()).toBeTruthy();
    const inbox = await inboxResponse.json();
    expect(validate(inbox, schemaOf('InboxResponse'), document)).toEqual([]);
    // Vacuity: both seeded items are there, one warm with a boost and one a
    // question, so the optional parts of the shape were validated too.
    const items = inbox.items as Array<Record<string, any>>;
    const warm = items.find(item => item.session.id === 'inbox-contract-warm');
    const question = items.find(item => item.session.id === 'inbox-contract-question');
    expect(warm?.cacheWarmth?.state).toBe('warm');
    expect(warm?.boost?.reasons).toContain('cache_warm');
    expect(question?.kind).toBe('blocked_question');
    expect(question?.question).toBe('Which branch?');
    // A malformed copy fails, so the validator is not vacuous.
    expect(
      validate(
        { ...inbox, items: [{ ...warm, kind: 'nap' }] },
        schemaOf('InboxResponse'),
        document,
      ),
    ).not.toEqual([]);
    // ... and so does a bad value inside an optional (nullable) object.
    expect(
      validate(
        { ...inbox, items: [{ ...warm, boost: { ...warm!.boost, reasons: ['nap'] } }] },
        schemaOf('InboxResponse'),
        document,
      ),
    ).not.toEqual([]);

    const sessions = await (await request.get(`/api/v1/sessions?${query}`)).json();
    const listed = (sessions.items as Array<Record<string, any>>).find(
      session => session.id === 'inbox-contract-warm',
    );
    expect(listed?.cacheWarmth).toBeTruthy();
    expect(validate(listed!.cacheWarmth, schemaOf('SessionCacheWarmth'), document)).toEqual([]);
  });
});
