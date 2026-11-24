/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's live API reads the server's routes and nothing else: a route
 * the server does not serve (404, 405, 501 on a list route) is an error the
 * page shows, never a reason to show fixture data; so is any other failure.
 */

import { describe, expect, it } from 'vitest';

import { createRestHomeApi } from '../rest-api';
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
      listSessions: async () => [],
    });
    const items = await api.listConversations();
    expect(items.map(c => c.id)).toEqual(['srv']);
    expect(calls[0]).toBe('/api/v1/manager/conversations');
  });

  it('reports a route the server does not serve as an error, not fixture data', async () => {
    for (const status of [404, 405, 501]) {
      const api = createRestHomeApi({
        fetch: async () => json(status, { error: 'not served' }),
        listSessions: async () => [],
      });
      const refused = await api.listConversations().catch((e: unknown) => e);
      expect(refused).toBeInstanceOf(HomeProblemError);
      expect((refused as HomeProblemError).status).toBe(status);
      expect((refused as Error).message).toContain('/api/v1/manager/conversations');
      await expect(api.listInitiatives()).rejects.toThrow(/does not serve/);
    }
  });

  it('reports a server error', async () => {
    const api = createRestHomeApi({
      fetch: async () => json(500, { error: 'boom' }),
      listSessions: async () => [],
    });
    await expect(api.listConversations()).rejects.toThrow(/500/);
  });

  it('sends a write to the server even when its list route is not served', async () => {
    const calls: string[] = [];
    const api = createRestHomeApi({
      fetch: async (input, init) => {
        calls.push(`${init?.method ?? 'GET'} ${String(input)}`);
        return json(404, {});
      },
      listSessions: async () => [],
    });
    await expect(api.startConversation({ message: 'hello' })).rejects.toThrow(/404/);
    expect(calls).toEqual(['POST /api/v1/manager/conversations']);
  });

  it('treats a 404 on one conversation as that record missing, not the route', async () => {
    const api = createRestHomeApi({
      fetch: async input =>
        String(input).endsWith('/manager/conversations')
          ? json(200, { items: [], hideSettledAfterSecs: 1 })
          : json(404, { error: 'no such conversation' }),
      listSessions: async () => [],
    });
    await api.listConversations();
    await expect(api.getConversation('gone')).rejects.toThrow(/404/);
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
      listSessions: async () => [],
    });
    expect((await api.postTurn('conv:1', 'hi')).seq).toBe(4);
    expect(calls).toContain('POST /api/v1/manager/conversations/conv%3A1/turns {"text":"hi"}');
    const refused = await api.settleConversation('conv:1').catch((e: unknown) => e);
    expect(refused).toBeInstanceOf(HomeProblemError);
    expect((refused as HomeProblemError).status).toBe(409);
    expect((refused as HomeProblemError).problem?.['proposedAreqs']).toEqual(['proposal:x']);
  });
});
