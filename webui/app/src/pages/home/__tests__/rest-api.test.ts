/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's live API reads the server's routes and, for a route the
 * server does not have yet (404, 405, 501), the fixture, saying which reads
 * are fixtures so the page can show it. Any other failure is an error, not a
 * reason to show made-up data.
 */

import { describe, expect, it } from 'vitest';

import { createRestHomeApi } from '../rest-api';
import { createFixtureHomeApi } from '../fixture-api';
import { HomeProblemError } from '../types';

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

describe('createRestHomeApi', () => {
  it('reads conversations from the server when it has the route', async () => {
    const calls: string[] = [];
    const api = createRestHomeApi({
      fetch: async input => {
        calls.push(String(input));
        return json(200, {
          items: [{ id: 'srv', title: 'From the server', state: 'active' }],
          hideSettledAfterSecs: 259200,
        });
      },
      fallback: createFixtureHomeApi({ replyDelayMs: 0 }),
    });
    const items = await api.listConversations();
    expect(items.map(c => c.id)).toEqual(['srv']);
    expect(calls[0]).toBe('/api/v1/manager/conversations');
    expect(api.mocked()).toEqual([]);
  });

  it('falls back to the fixture for a missing route and says so', async () => {
    const api = createRestHomeApi({
      fetch: async () => json(404, { error: 'not found' }),
      fallback: createFixtureHomeApi({ replyDelayMs: 0 }),
    });
    const items = await api.listConversations();
    expect(items.length).toBeGreaterThan(0);
    expect(api.mocked()).toEqual(['conversations']);
  });

  it('reports a server error instead of showing the fixture', async () => {
    const api = createRestHomeApi({
      fetch: async () => json(500, { error: 'boom' }),
      fallback: createFixtureHomeApi({ replyDelayMs: 0 }),
    });
    await expect(api.listConversations()).rejects.toThrow(/500/);
    expect(api.mocked()).toEqual([]);
  });

  it('keeps writing to the fixture once a resource fell back', async () => {
    const fallback = createFixtureHomeApi({ replyDelayMs: 0 });
    const api = createRestHomeApi({ fetch: async () => json(404, {}), fallback });
    await api.listConversations();
    const started = await api.startConversation({ message: 'hello' });
    expect((await fallback.getConversation(started.id)).turns[0]!.text).toBe('hello');
  });

  it('treats a 404 on one conversation as that record missing, not the route', async () => {
    const api = createRestHomeApi({
      fetch: async input =>
        String(input).endsWith('/manager/conversations')
          ? json(200, { items: [], hideSettledAfterSecs: 1 })
          : json(404, { error: 'no such conversation' }),
      fallback: createFixtureHomeApi({ replyDelayMs: 0 }),
    });
    await api.listConversations();
    await expect(api.getConversation('gone')).rejects.toThrow(/404/);
    expect(api.mocked()).toEqual([]);
  });

  it('decides on the fixture from the list route, also when a write comes first', async () => {
    const calls: string[] = [];
    const fallback = createFixtureHomeApi({ replyDelayMs: 0 });
    const api = createRestHomeApi({
      fetch: async (input, init) => {
        calls.push(`${init?.method ?? 'GET'} ${String(input)}`);
        return json(404, {});
      },
      fallback,
    });
    const started = await api.startConversation({ message: 'first' });
    expect(calls).toEqual(['GET /api/v1/manager/conversations']);
    expect(api.mocked()).toEqual(['conversations']);
    expect((await fallback.getConversation(started.id)).turns[0]!.text).toBe('first');
  });

  it('posts an operator turn to /turns and reads the problem of a refused settle', async () => {
    const calls: string[] = [];
    const api = createRestHomeApi({
      fetch: async (input, init) => {
        const url = String(input);
        calls.push(`${init?.method ?? 'GET'} ${url} ${init?.body ?? ''}`.trim());
        if (url.endsWith('/manager/conversations'))
          return json(200, { items: [], hideSettledAfterSecs: 1 });
        if (url.endsWith('/turns'))
          return json(201, {
            seq: 4,
            author: 'operator',
            text: 'hi',
            at: 'x',
            forkSessionId: null,
          });
        return new Response(
          JSON.stringify({
            type: 'conversation-has-waiting',
            detail: 'proposed AREQs wait',
            proposedAreqs: ['proposal:x'],
          }),
          { status: 409, headers: { 'content-type': 'application/problem+json' } },
        );
      },
      fallback: createFixtureHomeApi({ replyDelayMs: 0 }),
    });
    expect((await api.postTurn('conv:1', 'hi')).seq).toBe(4);
    expect(calls).toContain('POST /api/v1/manager/conversations/conv%3A1/turns {"text":"hi"}');
    const refused = await api.settleConversation('conv:1').catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(HomeProblemError);
    expect((refused as HomeProblemError).status).toBe(409);
    expect((refused as HomeProblemError).problem?.['proposedAreqs']).toEqual(['proposal:x']);
  });
});
