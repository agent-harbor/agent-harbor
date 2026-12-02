/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The session lifecycle feed's subscription
 * (`GET /api/v1/session-lifecycle/events`, specs/REST-Service/API.md
 * § Session Lifecycle Feed): typed frames, the resume cursor, and the
 * failures a follower falls back on (501: no journal; a refusal; a dropped
 * connection).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ApiClient } from '../src/client.js';
import type {
  SessionLifecycleEvent,
  SessionLifecycleFailure,
  SessionLifecycleHandlers,
} from '../src/types.js';

type Listener = (event: MessageEvent<string>) => void;

/** A browser EventSource the test drives. */
class FakeEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: FakeEventSource[] = [];

  readonly url: string;
  readonly withCredentials: boolean;
  readyState = FakeEventSource.CONNECTING;
  onopen: ((event: Event) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  private readonly listeners = new Map<string, Listener[]>();

  constructor(url: string, init?: EventSourceInit) {
    this.url = url;
    this.withCredentials = init?.withCredentials ?? false;
    FakeEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: Listener) {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }

  close() {
    this.readyState = FakeEventSource.CLOSED;
  }

  open() {
    this.readyState = FakeEventSource.OPEN;
    this.onopen?.(new Event('open'));
  }

  frame(type: string, data: unknown, id = '') {
    const event = new MessageEvent<string>(type, {
      data: typeof data === 'string' ? data : JSON.stringify(data),
      lastEventId: id,
    });
    for (const listener of this.listeners.get(type) ?? []) listener(event);
  }

  /** The browser's error: `CLOSED` when it gave up (a non-2xx answer), else it would retry. */
  fail(closed: boolean) {
    // A closed EventSource reports nothing more.
    if (this.readyState === FakeEventSource.CLOSED && !closed) return;
    this.readyState = closed ? FakeEventSource.CLOSED : FakeEventSource.CONNECTING;
    this.onerror?.(new Event('error'));
  }
}

const original = globalThis.EventSource;
beforeEach(() => {
  FakeEventSource.instances = [];
  globalThis.EventSource = FakeEventSource as unknown as typeof EventSource;
});
afterEach(() => {
  if (original) globalThis.EventSource = original;
  else Reflect.deleteProperty(globalThis, 'EventSource');
});

function handlers() {
  const seen: string[] = [];
  const events: SessionLifecycleEvent[] = [];
  const failures: SessionLifecycleFailure[] = [];
  const h: SessionLifecycleHandlers = {
    onOpen: () => seen.push('open'),
    onLifecycle: (event, cursor) => {
      events.push(event);
      seen.push(`lifecycle ${event.kind} ${cursor}`);
    },
    onResync: frame => seen.push(`resync ${frame.reason} ${frame.cursor}`),
    onCaughtUp: frame => seen.push(`caught_up ${frame.replayed} ${frame.cursor}`),
    onError: failure => {
      failures.push(failure);
      seen.push(`error ${failure.kind}`);
    },
  };
  return { h, seen, events, failures };
}

const created: SessionLifecycleEvent = {
  kind: 'session_created',
  sessionId: 's1',
  status: 'queued',
  agent: 'claude',
  createdAt: '2026-12-01T10:00:00Z',
  updatedAt: '2026-12-01T10:00:00Z',
  originFrontEnd: 'webui',
  title: 'Fix the sidebar',
  at: '2026-12-01T10:00:00Z',
};

const flush = () => new Promise(resolve => setTimeout(resolve, 0));

describe('subscribeSessionLifecycle', () => {
  it('opens the feed with credentials and passes a resume cursor as ?after=', () => {
    const client = new ApiClient({ baseUrl: 'https://hub.example/api/v1', fetch: vi.fn() });
    client.subscribeSessionLifecycle(handlers().h);
    client.subscribeSessionLifecycle(handlers().h, { after: 'ep1-42' });
    const [first, second] = FakeEventSource.instances;
    expect(first!.url).toBe('https://hub.example/api/v1/session-lifecycle/events');
    expect(first!.withCredentials).toBe(true);
    expect(second!.url).toBe('https://hub.example/api/v1/session-lifecycle/events?after=ep1-42');
  });

  it('reports the typed frames in order and keeps the cursor of the last one applied', () => {
    const client = new ApiClient({ baseUrl: '/api/v1', fetch: vi.fn() });
    const { h, seen, events } = handlers();
    const sub = client.subscribeSessionLifecycle(h);
    const source = FakeEventSource.instances[0]!;
    expect(sub.cursor()).toBeUndefined();

    source.open();
    source.frame('resync', { cursor: 'ep1-7', reason: 'no_cursor' });
    expect(sub.cursor()).toBe('ep1-7');
    source.frame('lifecycle', created, 'ep1-8');
    source.frame(
      'lifecycle',
      { ...created, kind: 'session_completed', status: 'completed', previousStatus: 'running' },
      'ep1-9',
    );
    // A frame that does not parse is skipped; the cursor stays.
    source.frame('lifecycle', '{not json', 'ep1-10');
    source.frame('caught_up', { cursor: 'ep1-9', replayed: 0 });

    expect(seen).toEqual([
      'open',
      'resync no_cursor ep1-7',
      'lifecycle session_created ep1-8',
      'lifecycle session_completed ep1-9',
      'caught_up 0 ep1-9',
    ]);
    expect(events[0]).toEqual(created);
    expect(sub.cursor()).toBe('ep1-9');
  });

  it('starts from the cursor it was given', () => {
    const client = new ApiClient({ baseUrl: '/api/v1', fetch: vi.fn() });
    const sub = client.subscribeSessionLifecycle(handlers().h, { after: 'ep1-3' });
    expect(sub.cursor()).toBe('ep1-3');
  });

  it('says 501 when the server keeps no journal, from the status of the refused request', async () => {
    const fetch = vi.fn(
      async (_url: string, _init?: RequestInit) => new Response('no feed', { status: 501 }),
    );
    const client = new ApiClient({ baseUrl: '/api/v1', fetch });
    const { h, failures } = handlers();
    client.subscribeSessionLifecycle(h, { after: 'ep1-3' });
    const source = FakeEventSource.instances[0]!;
    // The browser does not reconnect after a non-2xx answer and does not say the status.
    source.fail(true);
    await flush();
    expect(failures).toEqual([{ kind: 'unavailable', status: 501 }]);
    // The status is read from one request to the same URL, with the same credentials.
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(fetch.mock.calls[0]![0]).toBe('/api/v1/session-lifecycle/events?after=ep1-3');
    expect(fetch.mock.calls[0]![1]).toMatchObject({ credentials: 'include' });
    expect(source.readyState).toBe(FakeEventSource.CLOSED);
  });

  it('says a refusal with its status', async () => {
    const fetch = vi.fn(async () => new Response('', { status: 401 }));
    const client = new ApiClient({ baseUrl: '/api/v1', fetch });
    const { h, failures } = handlers();
    client.subscribeSessionLifecycle(h);
    FakeEventSource.instances[0]!.fail(true);
    await flush();
    expect(failures).toEqual([{ kind: 'refused', status: 401 }]);
  });

  it('says a network failure when the status cannot be read', async () => {
    const fetch = vi.fn(async () => {
      throw new TypeError('Failed to fetch');
    });
    const client = new ApiClient({ baseUrl: '/api/v1', fetch });
    const { h, failures } = handlers();
    client.subscribeSessionLifecycle(h);
    FakeEventSource.instances[0]!.fail(true);
    await flush();
    expect(failures).toEqual([{ kind: 'network' }]);
  });

  it('closes a dropped stream and reports it once, so the caller resumes from the cursor', async () => {
    const fetch = vi.fn();
    const client = new ApiClient({ baseUrl: '/api/v1', fetch });
    const { h, seen } = handlers();
    const sub = client.subscribeSessionLifecycle(h);
    const source = FakeEventSource.instances[0]!;
    source.open();
    source.frame('lifecycle', created, 'ep1-8');
    // The browser would retry with the URL's stale `?after=`, which wins over
    // Last-Event-ID: the subscription closes instead and the caller reopens it.
    source.fail(false);
    source.fail(false);
    await flush();
    expect(seen).toEqual(['open', 'lifecycle session_created ep1-8', 'error closed']);
    expect(source.readyState).toBe(FakeEventSource.CLOSED);
    expect(fetch).not.toHaveBeenCalled();
    expect(sub.cursor()).toBe('ep1-8');
  });

  it('reports nothing after close', async () => {
    const fetch = vi.fn(async () => new Response('', { status: 501 }));
    const client = new ApiClient({ baseUrl: '/api/v1', fetch });
    const { h, seen } = handlers();
    const sub = client.subscribeSessionLifecycle(h);
    const source = FakeEventSource.instances[0]!;
    sub.close();
    expect(source.readyState).toBe(FakeEventSource.CLOSED);
    source.frame('lifecycle', created, 'ep1-8');
    source.fail(true);
    await flush();
    expect(seen).toEqual([]);
    expect(fetch).not.toHaveBeenCalled();
  });
});
