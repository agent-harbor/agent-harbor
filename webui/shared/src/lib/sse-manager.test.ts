/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { resolve } from 'node:path';

import { afterEach, describe, expect, it, vi } from 'vitest';

import { createSessionSubscriptionManager } from './sse-manager';
import type { RestApiClient, SessionEvent } from '../api';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

function appendTestLog(path: string, lines: string[]): void {
  appendFileSync(path, `\n${lines.join('\n')}\n`);
}

function createLogEvent(message: string, second: number): SessionEvent {
  return {
    type: 'log',
    sessionId: 'session-replay',
    level: 'info',
    message,
    ts: `2026-07-16T11:24:${String(second).padStart(2, '0')}.000Z`,
  };
}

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
    callbacks,
    sources,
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

  it('replays shared-connection events to a later subscriber that opts in', () => {
    const logPath = writeTestLog(
      'sse-manager-default-window-opt-in-replay',
      [
        'ordering=first subscriber receives one event before another consumer subscribes',
        'subscriber_options=replayRecentEvents=true',
        'expected=the later consumer receives the retained event exactly once',
      ].join('\n'),
    );
    const { apiClient, callbacks } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, { closeGraceMs: 0 });
    const firstSubscriber = vi.fn();
    const lateSubscriber = vi.fn();
    const event = { type: 'thinking', thought: 'ready' } as SessionEvent;

    const unsubscribeFirst = manager.subscribeToSession('session-1', firstSubscriber);
    callbacks[0]!(event);
    const unsubscribeLate = manager.subscribeToSession('session-1', lateSubscriber, {
      replayRecentEvents: true,
    });
    appendTestLog(logPath, [
      `first_events=${JSON.stringify(firstSubscriber.mock.calls)}`,
      `late_events=${JSON.stringify(lateSubscriber.mock.calls)}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(firstSubscriber, `log: ${logPath}`).toHaveBeenCalledWith(event);
    expect(lateSubscriber, `log: ${logPath}`).toHaveBeenCalledWith(event);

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

  it('delivers an event replayed synchronously while opening the first connection', () => {
    const event = {
      type: 'link_spans',
      source: 0,
      spans: [],
      timestamp: 1784201088196,
    } satisfies SessionEvent;
    const callback = vi.fn();
    const source = { close: vi.fn() };
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, sourceCallback: (nextEvent: SessionEvent) => void) => {
        sourceCallback(event);
        return source as unknown as EventSource;
      },
    );
    const logPath = writeTestLog(
      'sse-manager-synchronous-first-subscriber',
      [
        'ordering=host emits before subscribeToSessionEvents returns',
        `event=${JSON.stringify(event)}`,
        'expected=first callback receives the synchronous event exactly once',
      ].join('\n'),
    );
    const manager = createSessionSubscriptionManager(
      { subscribeToSessionEvents } as Pick<RestApiClient, 'subscribeToSessionEvents'>,
      undefined,
      { closeGraceMs: 0 },
    );

    const unsubscribe = manager.subscribeToSession('session-sync', callback);
    appendTestLog(logPath, [
      `source_subscriptions=${subscribeToSessionEvents.mock.calls.length}`,
      `callback_events=${JSON.stringify(callback.mock.calls.map(([nextEvent]) => nextEvent))}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(callback, `log: ${logPath}`).toHaveBeenCalledOnce();
    expect(callback, `log: ${logPath}`).toHaveBeenCalledWith(event);
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-sync', subscriberCount: 1 }],
    });

    unsubscribe();
    expect(source.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it('does not replay buffered events to a later subscriber by default', () => {
    const logPath = writeTestLog(
      'sse-manager-late-subscriber-live-only',
      [
        'ordering=route subscriber receives one event before another consumer subscribes',
        'subscriber_options=default',
        'expected=later consumer receives only events emitted after it subscribes',
      ].join('\n'),
    );
    const { apiClient, callbacks, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, {
      closeGraceMs: 0,
      replayBufferSize: 2,
    });
    const routeCallback = vi.fn();
    const liveOnlyCallback = vi.fn();
    const bufferedEvent = createLogEvent('before-subscribe', 18);
    const liveEvent = createLogEvent('after-subscribe', 19);

    const unsubscribeRoute = manager.subscribeToSession('session-replay', routeCallback);
    callbacks[0]!(bufferedEvent);
    const unsubscribeLiveOnly = manager.subscribeToSession('session-replay', liveOnlyCallback);
    callbacks[0]!(liveEvent);
    const routeEvents = routeCallback.mock.calls.map(([event]) => event as SessionEvent);
    const liveOnlyEvents = liveOnlyCallback.mock.calls.map(([event]) => event as SessionEvent);
    appendTestLog(logPath, [
      `route_events=${JSON.stringify(routeEvents)}`,
      `live_only_events=${JSON.stringify(liveOnlyEvents)}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(routeEvents, `log: ${logPath}`).toEqual([bufferedEvent, liveEvent]);
    expect(liveOnlyEvents, `log: ${logPath}`).toEqual([liveEvent]);
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-replay', subscriberCount: 2 }],
    });

    unsubscribeLiveOnly();
    unsubscribeRoute();
    expect(sources[0]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it('replays the bounded recent event window in order when a subscriber opts in', () => {
    const logPath = writeTestLog(
      'sse-manager-late-subscriber-replay',
      [
        'ordering=route subscriber receives three events before timeline subscribes',
        'replay_buffer_size=2',
        'expected=timeline receives the two newest events in original order',
      ].join('\n'),
    );
    const { apiClient, callbacks, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, {
      closeGraceMs: 0,
      replayBufferSize: 2,
    });
    const routeCallback = vi.fn();
    const timelineCallback = vi.fn();
    const events = ['first', 'second', 'third'].map((message, index) =>
      createLogEvent(message, 20 + index),
    );

    const unsubscribeRoute = manager.subscribeToSession('session-replay', routeCallback);
    events.forEach(event => callbacks[0]!(event));
    const unsubscribeTimeline = manager.subscribeToSession('session-replay', timelineCallback, {
      replayRecentEvents: true,
    });
    const routeEvents = routeCallback.mock.calls.map(([event]) => event as SessionEvent);
    const timelineEvents = timelineCallback.mock.calls.map(([event]) => event as SessionEvent);
    appendTestLog(logPath, [
      `route_events=${JSON.stringify(routeEvents)}`,
      `timeline_events=${JSON.stringify(timelineEvents)}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(routeEvents, `log: ${logPath}`).toEqual(events);
    expect(timelineEvents, `log: ${logPath}`).toEqual(events.slice(1));
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-replay', subscriberCount: 2 }],
    });

    unsubscribeTimeline();
    unsubscribeRoute();
    expect(sources[0]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it('ignores events emitted by a closed connection generation after the session reopens', () => {
    const logPath = writeTestLog(
      'sse-manager-closed-generation-isolation',
      [
        'ordering=close source one, reopen the same session, then invoke source one callback',
        'expected=the stale event cannot reach source two subscribers or its replay window',
      ].join('\n'),
    );
    const { apiClient, callbacks, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, { closeGraceMs: 0 });
    const firstCallback = vi.fn();
    const secondCallback = vi.fn();
    const staleEvent = createLogEvent('stale-generation', 30);
    const currentEvent = createLogEvent('current-generation', 31);

    const unsubscribeFirst = manager.subscribeToSession('session-replay', firstCallback);
    unsubscribeFirst();
    const unsubscribeSecond = manager.subscribeToSession('session-replay', secondCallback);
    callbacks[0]!(staleEvent);
    callbacks[1]!(currentEvent);
    const secondEvents = secondCallback.mock.calls.map(([event]) => event as SessionEvent);
    appendTestLog(logPath, [
      `source_count=${sources.length}`,
      `first_source_closed=${sources[0]!.close.mock.calls.length}`,
      `second_events=${JSON.stringify(secondEvents)}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(sources[0]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
    expect(firstCallback, `log: ${logPath}`).not.toHaveBeenCalled();
    expect(secondEvents, `log: ${logPath}`).toEqual([currentEvent]);
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-replay', subscriberCount: 1 }],
    });

    unsubscribeSecond();
    expect(sources[1]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it('queues re-entrant live events behind a late subscriber replay', () => {
    const logPath = writeTestLog(
      'sse-manager-reentrant-replay-order',
      [
        'replay_events=e1,e2',
        'reentrant_live_event=e3 emitted while late subscriber handles e1',
        'expected=both subscribers observe e1,e2,e3 in wire order',
      ].join('\n'),
    );
    const { apiClient, callbacks, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, {
      closeGraceMs: 0,
      replayBufferSize: 4,
    });
    const events = [createLogEvent('e1', 40), createLogEvent('e2', 41), createLogEvent('e3', 42)];
    const routeCallback = vi.fn();
    const timelineEvents: SessionEvent[] = [];
    const timelineCallback = vi.fn((event: SessionEvent) => {
      timelineEvents.push(event);
      if (event === events[0]) callbacks[0]!(events[2]!);
    });

    const unsubscribeRoute = manager.subscribeToSession('session-replay', routeCallback);
    callbacks[0]!(events[0]!);
    callbacks[0]!(events[1]!);
    const unsubscribeTimeline = manager.subscribeToSession('session-replay', timelineCallback, {
      replayRecentEvents: true,
    });
    const routeEvents = routeCallback.mock.calls.map(([event]) => event as SessionEvent);
    appendTestLog(logPath, [
      `route_events=${JSON.stringify(routeEvents)}`,
      `timeline_events=${JSON.stringify(timelineEvents)}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(routeEvents, `log: ${logPath}`).toEqual(events);
    expect(timelineEvents, `log: ${logPath}`).toEqual(events);

    unsubscribeTimeline();
    unsubscribeRoute();
    expect(sources[0]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it('skips a detached callback snapshot after an earlier subscriber remounts it', () => {
    const logPath = writeTestLog(
      'sse-manager-reentrant-callback-remount',
      [
        'ordering=controller handles e1, removes target, then remounts the same target callback',
        'replacement=target replays e1 before the original dispatch snapshot resumes',
        'expected=detached callback state is skipped and replacement observes e1,e2 exactly once',
      ].join('\n'),
    );
    const { apiClient, callbacks, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, {
      closeGraceMs: 0,
      replayBufferSize: 4,
    });
    const events = [createLogEvent('remount-e1', 43), createLogEvent('remount-e2', 44)];
    const targetEvents: SessionEvent[] = [];
    const targetCallback = vi.fn((event: SessionEvent) => targetEvents.push(event));
    let unsubscribeTarget = () => undefined;
    let remountCount = 0;
    const controllerCallback = vi.fn((event: SessionEvent) => {
      if (event !== events[0] || remountCount > 0) return;
      remountCount += 1;
      unsubscribeTarget();
      unsubscribeTarget = manager.subscribeToSession('session-replay', targetCallback, {
        replayRecentEvents: true,
      });
    });

    const unsubscribeController = manager.subscribeToSession('session-replay', controllerCallback);
    unsubscribeTarget = manager.subscribeToSession('session-replay', targetCallback);
    callbacks[0]!(events[0]!);
    callbacks[0]!(events[1]!);
    appendTestLog(logPath, [
      `remount_count=${remountCount}`,
      `target_events=${JSON.stringify(targetEvents)}`,
      `target_callback_calls=${targetCallback.mock.calls.length}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(remountCount, `log: ${logPath}`).toBe(1);
    expect(targetEvents, `log: ${logPath}`).toEqual(events);
    expect(targetCallback, `log: ${logPath}`).toHaveBeenCalledTimes(2);
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-replay', subscriberCount: 2 }],
    });

    unsubscribeTarget();
    unsubscribeController();
    expect(sources[0]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });

  it('owns the synchronous source before callbacks run and cleans up callback failures', () => {
    const logPath = writeTestLog(
      'sse-manager-synchronous-callback-failure-cleanup',
      [
        'ordering=host emits two events before returning its EventSource handle',
        'failure=first subscriber throws on the first event and is detached',
        'expected=healthy subscriber receives both events and the owned source is closed',
      ].join('\n'),
    );
    const source = { close: vi.fn() };
    const events = [createLogEvent('sync-e1', 50), createLogEvent('sync-e2', 51)];
    const healthyCallback = vi.fn();
    const callbackConstructionStates: boolean[] = [];
    let constructingSource = true;
    let manager: ReturnType<typeof createSessionSubscriptionManager>;
    let unsubscribeHealthy: (() => void) | undefined;
    const throwingCallback = vi.fn((event: SessionEvent) => {
      callbackConstructionStates.push(constructingSource);
      throw new Error(`callback failed for ${(event as { message?: string }).message}`);
    });
    const subscribeToSessionEvents = vi.fn(
      (_sessionId: string, sourceCallback: (event: SessionEvent) => void) => {
        unsubscribeHealthy = manager.subscribeToSession('session-replay', healthyCallback);
        sourceCallback(events[0]!);
        sourceCallback(events[1]!);
        constructingSource = false;
        return source as unknown as EventSource;
      },
    );
    manager = createSessionSubscriptionManager(
      { subscribeToSessionEvents } as Pick<RestApiClient, 'subscribeToSessionEvents'>,
      undefined,
      { closeGraceMs: 0 },
    );

    expect(
      () => manager.subscribeToSession('session-replay', throwingCallback),
      `log: ${logPath}`,
    ).toThrow('callback failed for sync-e1');
    const healthyEvents = healthyCallback.mock.calls.map(([event]) => event as SessionEvent);
    appendTestLog(logPath, [
      `callback_construction_states=${JSON.stringify(callbackConstructionStates)}`,
      `throwing_callback_calls=${throwingCallback.mock.calls.length}`,
      `healthy_events=${JSON.stringify(healthyEvents)}`,
      `source_close_calls=${source.close.mock.calls.length}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(callbackConstructionStates, `log: ${logPath}`).toEqual([false]);
    expect(throwingCallback, `log: ${logPath}`).toHaveBeenCalledOnce();
    expect(healthyEvents, `log: ${logPath}`).toEqual(events);
    expect(source.close, `log: ${logPath}`).toHaveBeenCalledOnce();
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 0,
      sessions: [],
    });

    unsubscribeHealthy?.();
  });

  it('closes a source returned after its connection generation lost ownership', () => {
    const logPath = writeTestLog(
      'sse-manager-reentrant-orphan-cleanup',
      [
        'ordering=host removes the opening generation before returning its source',
        'expected=outer subscription rejects and closes the otherwise orphaned source',
      ].join('\n'),
    );
    const source = { close: vi.fn() };
    const callback = vi.fn();
    let manager: ReturnType<typeof createSessionSubscriptionManager>;
    const subscribeToSessionEvents = vi.fn(() => {
      const removeOpeningCallback = manager.subscribeToSession('session-replay', callback);
      removeOpeningCallback();
      return source as unknown as EventSource;
    });
    manager = createSessionSubscriptionManager(
      { subscribeToSessionEvents } as Pick<RestApiClient, 'subscribeToSessionEvents'>,
      undefined,
      { closeGraceMs: 0 },
    );

    expect(() => manager.subscribeToSession('session-replay', callback), `log: ${logPath}`).toThrow(
      'lost ownership during setup',
    );
    appendTestLog(logPath, [
      `source_close_calls=${source.close.mock.calls.length}`,
      `callback_calls=${callback.mock.calls.length}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(source.close, `log: ${logPath}`).toHaveBeenCalledOnce();
    expect(callback, `log: ${logPath}`).not.toHaveBeenCalled();
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 0,
      sessions: [],
    });
  });

  it('detaches a failing live callback after delivering the event to healthy subscribers', () => {
    const logPath = writeTestLog(
      'sse-manager-live-callback-failure-isolation',
      [
        'first_event=one callback throws while a healthy callback shares the source',
        'second_event=source emits again',
        'expected=first source call preserves the error and later events reach only healthy callback',
      ].join('\n'),
    );
    const { apiClient, callbacks, sources } = createApiClient();
    const manager = createSessionSubscriptionManager(apiClient, undefined, { closeGraceMs: 0 });
    const events = [createLogEvent('poison-e1', 52), createLogEvent('healthy-e2', 53)];
    const failingCallback = vi.fn((event: SessionEvent) => {
      throw new Error(`live callback failed for ${(event as { message?: string }).message}`);
    });
    const healthyCallback = vi.fn();

    manager.subscribeToSession('session-replay', failingCallback);
    const unsubscribeHealthy = manager.subscribeToSession('session-replay', healthyCallback);
    expect(() => callbacks[0]!(events[0]!), `log: ${logPath}`).toThrow(
      'live callback failed for poison-e1',
    );
    expect(() => callbacks[0]!(events[1]!), `log: ${logPath}`).not.toThrow();
    const healthyEvents = healthyCallback.mock.calls.map(([event]) => event as SessionEvent);
    appendTestLog(logPath, [
      `failing_callback_calls=${failingCallback.mock.calls.length}`,
      `healthy_events=${JSON.stringify(healthyEvents)}`,
      `connection_stats=${JSON.stringify(manager.getConnectionStats())}`,
    ]);

    expect(failingCallback, `log: ${logPath}`).toHaveBeenCalledOnce();
    expect(healthyEvents, `log: ${logPath}`).toEqual(events);
    expect(manager.getConnectionStats(), `log: ${logPath}`).toEqual({
      activeSessions: 1,
      sessions: [{ sessionId: 'session-replay', subscriberCount: 1 }],
    });

    unsubscribeHealthy();
    expect(sources[0]!.close, `log: ${logPath}`).toHaveBeenCalledOnce();
  });
});
