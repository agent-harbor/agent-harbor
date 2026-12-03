/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The session-lifecycle feed the left sidebar follows (OBS-M16): one
 * connection to `GET /api/v1/session-lifecycle/events` fanned out to its
 * listeners, resumed from its cursor, retried with backoff while the server
 * cannot serve it, and shared by the browser's tabs (one owns the connection
 * and relays it over a BroadcastChannel). Fake timers; the connection, the
 * lock manager and the channel are the test's.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type {
  SessionLifecycleEvent,
  SessionLifecycleFailure,
  SessionLifecycleHandlers,
} from '@agent-harbor/rest-client';

import type { CrossTabChannel, CrossTabLocks } from '../cross-tab-owner';
import {
  LIFECYCLE_RETRY,
  createSessionLifecycleFeed,
  type LifecycleFeedListener,
  type SessionLifecycleFeedOptions,
} from '../session-lifecycle-feed';

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

/** The server end: every connection the feed opens, which the test drives. */
function server() {
  const connections: {
    after: string | undefined;
    handlers: SessionLifecycleHandlers;
    closed: boolean;
  }[] = [];
  const connect: SessionLifecycleFeedOptions['connect'] = (handlers, options) => {
    const connection = { after: options.after, handlers, closed: false };
    connections.push(connection);
    return {
      close: () => (connection.closed = true),
      cursor: () => options.after,
    };
  };
  const last = () => connections.at(-1)!;
  return {
    connect,
    connections,
    last,
    resync: (cursor = 'ep-0') => last().handlers.onResync({ cursor, reason: 'no_cursor' }),
    caughtUp: (cursor: string) => last().handlers.onCaughtUp?.({ cursor, replayed: 0 }),
    frame: (event: Partial<SessionLifecycleEvent> & { sessionId: string }, cursor: string) =>
      last().handlers.onLifecycle(
        { kind: 'session_status_changed', status: 'running', at: '', ...event },
        cursor,
      ),
    fail: (failure: SessionLifecycleFailure) => {
      last().closed = true;
      last().handlers.onError(failure);
    },
  };
}

function recorder() {
  const seen: string[] = [];
  const listener: LifecycleFeedListener = {
    lifecycle: event => seen.push(`${event.kind} ${event.sessionId}`),
    resync: () => seen.push('resync'),
    state: up => seen.push(up ? 'up' : 'down'),
  };
  return { seen, listener };
}

describe('the lifecycle feed in one tab', () => {
  it('opens one connection for its listeners and passes frames on in order', () => {
    const s = server();
    const feed = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false });
    const a = recorder();
    feed(a.listener);
    expect(s.connections).toHaveLength(1);
    expect(s.last().after).toBeUndefined();
    s.resync('ep-4');
    s.frame({ sessionId: 's1', kind: 'session_created' }, 'ep-5');
    expect(a.seen).toEqual(['up', 'resync', 'session_created s1']);

    // A listener that joins a running stream rebuilds from the list at once.
    const b = recorder();
    feed(b.listener);
    expect(b.seen).toEqual(['up', 'resync']);
    expect(s.connections).toHaveLength(1);
  });

  it('reconnects a dropped stream from its cursor without saying it was down', async () => {
    const s = server();
    const feed = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false });
    const a = recorder();
    feed(a.listener);
    s.resync('ep-4');
    s.frame({ sessionId: 's1' }, 'ep-5');
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.steadyMs);
    s.fail({ kind: 'closed' });
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.closedMs);
    expect(s.connections).toHaveLength(2);
    expect(s.last().after).toBe('ep-5');
    s.frame({ sessionId: 's1', kind: 'session_completed', status: 'completed' }, 'ep-6');
    s.caughtUp('ep-6');
    expect(a.seen).toEqual(['up', 'resync', 'session_status_changed s1', 'session_completed s1']);
  });

  it('says it is down while the server keeps no journal (501) and retries with a growing delay', async () => {
    const s = server();
    const feed = createSessionLifecycleFeed({
      connect: s.connect,
      isHidden: () => false,
      random: () => 0.5,
    });
    const a = recorder();
    feed(a.listener);
    s.fail({ kind: 'unavailable', status: 501 });
    expect(a.seen).toEqual(['down']);
    const at: number[] = [];
    const start = Date.now();
    for (let i = 0; i < 3; i++) {
      const before = s.connections.length;
      while (s.connections.length === before) await vi.advanceTimersByTimeAsync(1_000);
      at.push(Date.now() - start);
      s.fail({ kind: 'unavailable', status: 501 });
    }
    const first = LIFECYCLE_RETRY.unavailableMs;
    expect(at).toEqual([first, first * 3, first * 7]);
    // Down once: a failed retry does not say it again.
    expect(a.seen).toEqual(['down']);

    // The server serves it again: the listeners stop polling, and rebuild if told to.
    await vi.advanceTimersByTimeAsync(first * 8);
    s.resync('ep-1');
    expect(a.seen).toEqual(['down', 'up', 'resync']);
  });

  it('backs off a network failure from a short delay to a ceiling', async () => {
    const s = server();
    const feed = createSessionLifecycleFeed({
      connect: s.connect,
      isHidden: () => false,
      random: () => 0.5,
    });
    feed(recorder().listener);
    const delays: number[] = [];
    let last = Date.now();
    for (let i = 0; i < 8; i++) {
      s.fail({ kind: 'network' });
      const before = s.connections.length;
      while (s.connections.length === before) await vi.advanceTimersByTimeAsync(500);
      delays.push(Date.now() - last);
      last = Date.now();
    }
    expect(delays).toEqual([2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000, 60_000]);
  });

  it('gives up on a connection that sends no frame', async () => {
    const s = server();
    const feed = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false });
    const a = recorder();
    feed(a.listener);
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.firstFrameMs);
    expect(s.connections[0]!.closed).toBe(true);
    expect(a.seen).toEqual(['down']);
  });

  it('stays connected while hidden, and catches up from its cursor once shown after a drop', async () => {
    const s = server();
    let hidden = false;
    const visibility = new Set<() => void>();
    const feed = createSessionLifecycleFeed({
      connect: s.connect,
      isHidden: () => hidden,
      onVisibilityChange: callback => {
        visibility.add(callback);
        return () => visibility.delete(callback);
      },
    });
    const a = recorder();
    feed(a.listener);
    s.resync('ep-1');
    hidden = true;
    visibility.forEach(cb => cb());
    s.frame({ sessionId: 's1' }, 'ep-2');
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.steadyMs);
    s.fail({ kind: 'closed' });
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    // No reconnect while hidden.
    expect(s.connections).toHaveLength(1);
    hidden = false;
    visibility.forEach(cb => cb());
    expect(s.connections).toHaveLength(2);
    expect(s.last().after).toBe('ep-2');
  });

  it('closes the connection a while after its last listener leaves', async () => {
    const s = server();
    const feed = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false });
    const leave = feed(recorder().listener);
    s.resync();
    leave();
    // A page that remounts its sidebar finds it still open.
    const again = feed(recorder().listener);
    again();
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.lingerMs);
    expect(s.connections).toHaveLength(1);
    expect(s.connections[0]!.closed).toBe(true);
  });
});

/** A browser's lock manager and channels, shared by the "tabs" of one test. */
function browser() {
  const queue: { grant: () => void; signal?: AbortSignal; name: string }[] = [];
  let held: string | undefined;
  const next = () => {
    if (held !== undefined) return;
    const waiter = queue.shift();
    if (!waiter) return;
    held = waiter.name;
    waiter.grant();
  };
  const locks: CrossTabLocks = {
    request(name, options, callback) {
      return new Promise((resolve, reject) => {
        const waiter = {
          name,
          ...(options.signal ? { signal: options.signal } : {}),
          grant: () => {
            void callback().then(() => {
              held = undefined;
              resolve(undefined);
              next();
            });
          },
        };
        options.signal?.addEventListener('abort', () => {
          const i = queue.indexOf(waiter);
          if (i >= 0) queue.splice(i, 1);
          reject(new DOMException('aborted', 'AbortError'));
        });
        queue.push(waiter);
        next();
      });
    },
  };
  const channels = new Set<CrossTabChannel>();
  const channel = (): CrossTabChannel => {
    const ch: CrossTabChannel = {
      onmessage: null,
      postMessage(message) {
        // Like a BroadcastChannel: every other channel of the name, asynchronously.
        const data = structuredClone(message);
        for (const other of channels)
          if (other !== ch) queueMicrotask(() => other.onmessage?.({ data } as MessageEvent));
      },
      close: () => channels.delete(ch),
    };
    channels.add(ch);
    return ch;
  };
  return { crossTab: { locks, channel } };
}

describe('the lifecycle feed across tabs', () => {
  it('opens one connection for all tabs, relays it, and moves to another tab when the owner closes', async () => {
    const s = server();
    const b = browser();
    const tab1 = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false, ...b });
    const tab2 = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false, ...b });
    const one = recorder();
    const two = recorder();
    const leave1 = tab1(one.listener);
    await vi.advanceTimersByTimeAsync(0);
    tab2(two.listener);
    await vi.advanceTimersByTimeAsync(0);
    expect(s.connections).toHaveLength(1);

    s.resync('ep-1');
    s.frame({ sessionId: 's1', kind: 'session_created' }, 'ep-2');
    await vi.advanceTimersByTimeAsync(0);
    expect(one.seen).toEqual(['up', 'resync', 'session_created s1']);
    expect(two.seen).toEqual(['up', 'resync', 'session_created s1']);

    // The owner tab goes away: the other one connects, from the cursor it was relayed.
    leave1();
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.lingerMs);
    expect(s.connections[0]!.closed).toBe(true);
    expect(s.connections).toHaveLength(2);
    expect(s.last().after).toBe('ep-2');
    s.frame({ sessionId: 's1', kind: 'session_completed', status: 'completed' }, 'ep-3');
    s.caughtUp('ep-3');
    await vi.advanceTimersByTimeAsync(0);
    expect(two.seen).toEqual(['up', 'resync', 'session_created s1', 'session_completed s1']);
  });

  it('a tab that joins later is told the stream is up and rebuilds once', async () => {
    const s = server();
    const b = browser();
    const tab1 = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false, ...b });
    tab1(recorder().listener);
    await vi.advanceTimersByTimeAsync(0);
    s.resync('ep-1');
    const tab2 = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false, ...b });
    const two = recorder();
    tab2(two.listener);
    await vi.advanceTimersByTimeAsync(0);
    expect(two.seen).toEqual(['up', 'resync']);
    expect(s.connections).toHaveLength(1);
  });

  it('relays down, and a hidden owner reconnects a drop while another tab is visible', async () => {
    const s = server();
    const b = browser();
    let ownerHidden = false;
    const ownerVisibility = new Set<() => void>();
    const tab1 = createSessionLifecycleFeed({
      connect: s.connect,
      isHidden: () => ownerHidden,
      onVisibilityChange: cb => (ownerVisibility.add(cb), () => ownerVisibility.delete(cb)),
      ...b,
    });
    const tab2 = createSessionLifecycleFeed({ connect: s.connect, isHidden: () => false, ...b });
    tab1(recorder().listener);
    await vi.advanceTimersByTimeAsync(0);
    const two = recorder();
    tab2(two.listener);
    await vi.advanceTimersByTimeAsync(0);
    s.resync('ep-1');
    ownerHidden = true;
    ownerVisibility.forEach(cb => cb());
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.steadyMs);
    s.fail({ kind: 'closed' });
    await vi.advanceTimersByTimeAsync(LIFECYCLE_RETRY.closedMs);
    expect(s.connections).toHaveLength(2);
    s.fail({ kind: 'unavailable', status: 501 });
    await vi.advanceTimersByTimeAsync(0);
    expect(two.seen).toEqual(['up', 'resync', 'down']);
  });
});
