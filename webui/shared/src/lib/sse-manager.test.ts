/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import { createSessionSubscriptionManager } from './sse-manager';
import type { RestApiClient, SessionEvent } from '../api';

function createApiClient() {
  const sources: Array<{ close: ReturnType<typeof vi.fn> }> = [];
  const callbacks: Array<(event: SessionEvent) => void> = [];
  const subscribeToSessionEvents = vi.fn(
    (_sessionId: string, callback: (event: SessionEvent) => void) => {
      const source = { close: vi.fn() };
      sources.push(source);
      callbacks.push(callback);
      return source as unknown as EventSource;
    },
  );

  return {
    apiClient: { subscribeToSessionEvents } as Pick<RestApiClient, 'subscribeToSessionEvents'>,
    sources,
    callbacks,
    subscribeToSessionEvents,
  };
}

describe('createSessionSubscriptionManager', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it('reuses an EventSource when a session card remounts during the close grace window', () => {
    vi.useFakeTimers();
    const { apiClient, sources, subscribeToSessionEvents } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, { closeGraceMs: 50 });

    const firstUnsubscribe = manager.subscribeToSession('session-1', vi.fn());
    firstUnsubscribe();

    expect(subscribeToSessionEvents).toHaveBeenCalledTimes(1);
    expect(sources[0]!.close).not.toHaveBeenCalled();

    const secondUnsubscribe = manager.subscribeToSession('session-1', vi.fn());
    vi.advanceTimersByTime(50);

    expect(subscribeToSessionEvents).toHaveBeenCalledTimes(1);
    expect(sources[0]!.close).not.toHaveBeenCalled();
    expect(manager.getConnectionStats()).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-1', subscriberCount: 1 }],
    });

    secondUnsubscribe();
    vi.advanceTimersByTime(49);
    expect(sources[0]!.close).not.toHaveBeenCalled();

    vi.advanceTimersByTime(1);
    expect(sources[0]!.close).toHaveBeenCalledTimes(1);
    expect(manager.getConnectionStats()).toEqual({ activeSessions: 0, sessions: [] });
  });

  it('can close immediately when the grace window is disabled', () => {
    const { apiClient, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, { closeGraceMs: 0 });

    const unsubscribe = manager.subscribeToSession('session-1', vi.fn());
    unsubscribe();

    expect(sources[0]!.close).toHaveBeenCalledTimes(1);
    expect(manager.getConnectionStats()).toEqual({ activeSessions: 0, sessions: [] });
  });

  it('replays shared-connection events to a subscriber that mounts later', () => {
    const { apiClient, callbacks } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, { closeGraceMs: 0 });
    const firstSubscriber = vi.fn();
    const lateSubscriber = vi.fn();
    const event = { type: 'thinking', thought: 'ready' } as SessionEvent;

    const unsubscribeFirst = manager.subscribeToSession('session-1', firstSubscriber);
    callbacks[0]!(event);
    const unsubscribeLate = manager.subscribeToSession('session-1', lateSubscriber);

    expect(firstSubscriber).toHaveBeenCalledWith(event);
    expect(lateSubscriber).toHaveBeenCalledWith(event);

    unsubscribeLate();
    unsubscribeFirst();
  });

  it('logs subscription bookkeeping only when a logger is supplied', () => {
    const { apiClient } = createApiClient();
    const logger = { log: vi.fn() };
    const manager = createSessionSubscriptionManager(apiClient, logger, { closeGraceMs: 0 });

    const unsubscribe = manager.subscribeToSession('session-1', vi.fn());
    unsubscribe();

    expect(logger.log).toHaveBeenCalledWith('[SSEManager] Subscribe request for session session-1');
    expect(logger.log).toHaveBeenCalledWith(
      '[SSEManager] Creating NEW EventSource for session session-1',
    );
    expect(logger.log).toHaveBeenCalledWith(
      '[SSEManager] Unsubscribe request for session session-1',
    );
  });
});
