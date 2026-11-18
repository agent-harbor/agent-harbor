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

const json = (status: number, body: unknown) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

describe('createRestHomeApi', () => {
  it('reads conversations from the server when it has the route', async () => {
    const calls: string[] = [];
    const api = createRestHomeApi({
      fetch: async input => {
        calls.push(String(input));
        return json(200, {
          items: [
            {
              id: 'srv',
              title: 'From the server',
              origin: 'operator',
              state: 'active',
              created_at: 'x',
              last_activity_at: 'x',
              unread: false,
              waiting_areqs: 0,
              waiting_feedback: 0,
            },
          ],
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
});
