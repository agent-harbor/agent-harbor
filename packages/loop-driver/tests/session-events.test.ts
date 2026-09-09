/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  collectSessionEventsFromClient,
  SessionEventCollectionTimeoutError,
  type ConnectionEventHandler,
  type SessionEvent,
  type SessionEventCollectionClient,
  type SessionEventHandler,
} from '@agent-harbor/sse-client';
import {
  classifyDirectChildExit,
  collectSessionEventsWithStatusFallback,
  createDirectChildSupervision,
  scheduleSessionDeadline,
} from '../src/session-events.js';

class FakeEventClient implements SessionEventCollectionClient {
  private readonly eventHandlers = new Set<SessionEventHandler>();
  private readonly errorHandlers = new Set<ConnectionEventHandler>();
  private closed = false;

  connectCalls = 0;
  closeCalls = 0;

  get isClosed(): boolean {
    return this.closed;
  }

  get listenerCount(): number {
    return this.eventHandlers.size + this.errorHandlers.size;
  }

  onEvent(handler: SessionEventHandler): () => void {
    this.eventHandlers.add(handler);
    return () => this.eventHandlers.delete(handler);
  }

  onError(handler: ConnectionEventHandler): () => void {
    this.errorHandlers.add(handler);
    return () => this.errorHandlers.delete(handler);
  }

  connect(): void {
    this.connectCalls++;
  }

  close(): void {
    this.closed = true;
    this.closeCalls++;
  }

  emit(event: SessionEvent): void {
    for (const handler of [...this.eventHandlers]) handler(event);
  }

  fail(error: Error): void {
    this.closed = true;
    for (const handler of [...this.errorHandlers]) handler(error);
  }
}

function statusEvent(status: string): SessionEvent {
  return {
    type: 'status',
    status,
    sessionId: 'session-1',
    ts: new Date(0).toISOString(),
  };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('collectSessionEventsFromClient', () => {
  it('crosses the former ten-minute boundary without scheduling a timer when unbounded', async () => {
    vi.useFakeTimers();
    const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
    const client = new FakeEventClient();

    const collected = collectSessionEventsFromClient(client);

    expect(client.connectCalls).toBe(1);
    expect(setTimeoutSpy).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(600_001);
    expect(setTimeoutSpy).not.toHaveBeenCalled();

    client.emit(statusEvent('completed'));
    await expect(collected).resolves.toEqual([statusEvent('completed')]);
    expect(client.closeCalls).toBe(1);
    expect(client.listenerCount).toBe(0);
  });

  it('enforces an explicit deadline and releases its client listeners', async () => {
    vi.useFakeTimers();
    const client = new FakeEventClient();
    const collected = collectSessionEventsFromClient(client, 600_000);
    const rejection = expect(collected).rejects.toMatchObject({
      name: 'SessionEventCollectionTimeoutError',
      timeoutMs: 600_000,
    });

    await vi.advanceTimersByTimeAsync(600_000);
    await rejection;
    expect(client.closeCalls).toBe(1);
    expect(client.listenerCount).toBe(0);
  });

  it('lets terminal completion win before the deadline and clears later callbacks', async () => {
    vi.useFakeTimers();
    const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');
    const client = new FakeEventClient();
    const collected = collectSessionEventsFromClient(client, 600_000);

    await vi.advanceTimersByTimeAsync(599_999);
    client.emit(statusEvent('completed'));
    await expect(collected).resolves.toEqual([statusEvent('completed')]);
    expect(clearTimeoutSpy).toHaveBeenCalledTimes(1);
    expect(client.listenerCount).toBe(0);

    await vi.advanceTimersByTimeAsync(1);
    expect(client.closeCalls).toBe(1);
  });

  it('preserves a closed-stream error and clears an explicit deadline', async () => {
    vi.useFakeTimers();
    const clearTimeoutSpy = vi.spyOn(globalThis, 'clearTimeout');
    const client = new FakeEventClient();
    const failure = new Error('connection exhausted its reconnect budget');
    const collected = collectSessionEventsFromClient(client, 600_000);
    const rejection = expect(collected).rejects.toBe(failure);

    client.fail(failure);
    await rejection;
    expect(clearTimeoutSpy).toHaveBeenCalledTimes(1);
    expect(client.closeCalls).toBe(1);
    expect(client.listenerCount).toBe(0);
  });

  it('closes the event source and removes listeners on cancellation', async () => {
    const client = new FakeEventClient();
    const abort = new AbortController();
    const cancellation = new Error('operator cancelled the loop');
    const collected = collectSessionEventsFromClient(client, undefined, abort.signal);
    const rejection = expect(collected).rejects.toBe(cancellation);

    abort.abort(cancellation);

    await rejection;
    expect(client.closeCalls).toBe(1);
    expect(client.listenerCount).toBe(0);
  });

  it('rejects timeout values that the platform timer cannot represent safely', async () => {
    const client = new FakeEventClient();

    await expect(collectSessionEventsFromClient(client, 0)).rejects.toBeInstanceOf(RangeError);
    await expect(collectSessionEventsFromClient(client, 2_147_483_648)).rejects.toBeInstanceOf(
      RangeError,
    );
    expect(client.connectCalls).toBe(0);
  });

  it('removes an event listener returned after synchronous completion', async () => {
    const removeEvent = vi.fn();
    const close = vi.fn();
    const connect = vi.fn();
    const client: SessionEventCollectionClient = {
      isClosed: false,
      onEvent(handler) {
        handler(statusEvent('completed'));
        return removeEvent;
      },
      onError: vi.fn(() => vi.fn()),
      connect,
      close,
    };

    await expect(collectSessionEventsFromClient(client)).resolves.toEqual([
      statusEvent('completed'),
    ]);
    expect(removeEvent).toHaveBeenCalledOnce();
    expect(close).toHaveBeenCalledOnce();
    expect(connect).not.toHaveBeenCalled();
  });

  it('removes both listeners when registration reports a synchronous failure', async () => {
    const failure = new Error('registration observed a closed connection');
    const removeEvent = vi.fn();
    const removeError = vi.fn();
    const close = vi.fn();
    const client: SessionEventCollectionClient = {
      isClosed: true,
      onEvent: () => removeEvent,
      onError(handler) {
        handler(failure);
        return removeError;
      },
      connect: vi.fn(),
      close,
    };

    await expect(collectSessionEventsFromClient(client)).rejects.toBe(failure);
    expect(removeEvent).toHaveBeenCalledOnce();
    expect(removeError).toHaveBeenCalledOnce();
    expect(close).toHaveBeenCalledOnce();
    expect(client.connect).not.toHaveBeenCalled();
  });
});

describe('collectSessionEventsWithStatusFallback', () => {
  it('passes the unbounded representation through without consulting REST on completion', async () => {
    let receivedTimeout: number | undefined = 1;
    let restCalls = 0;
    const cancelSession = vi.fn();

    const result = await collectSessionEventsWithStatusFallback({
      eventsUrl: 'http://example.test/sessions/session-1/events',
      sessionId: 'session-1',
      timeoutMs: undefined,
      getSession: async () => {
        restCalls++;
        return { status: 'completed' };
      },
      cancelSession,
      collectEvents: async (_eventsUrl, timeoutMs) => {
        receivedTimeout = timeoutMs;
        return [statusEvent('completed')];
      },
    });

    expect(receivedTimeout).toBeUndefined();
    expect(restCalls).toBe(0);
    expect(cancelSession).not.toHaveBeenCalled();
    expect(result.finalStatus).toBe('completed');
  });

  it('uses durable completion when it races an explicit event deadline', async () => {
    const cancelSession = vi.fn();
    const result = await collectSessionEventsWithStatusFallback({
      eventsUrl: 'http://example.test/sessions/session-1/events',
      sessionId: 'session-1',
      timeoutMs: 10,
      getSession: async () => ({ status: 'completed' }),
      cancelSession,
      collectEvents: async () => {
        throw new SessionEventCollectionTimeoutError(10);
      },
    });

    expect(result).toEqual({ events: [], finalStatus: 'completed' });
    expect(cancelSession).not.toHaveBeenCalled();
  });

  it('uses a durable terminal failure when it races a transport error', async () => {
    const result = await collectSessionEventsWithStatusFallback({
      eventsUrl: 'http://example.test/sessions/session-1/events',
      sessionId: 'session-1',
      timeoutMs: undefined,
      getSession: async () => ({ status: 'failed' }),
      cancelSession: vi.fn(),
      collectEvents: async () => {
        throw new Error('SSE connection closed');
      },
    });

    expect(result).toEqual({ events: [], finalStatus: 'failed' });
  });

  it('preserves a transport failure while durable status remains active', async () => {
    const failure = new Error('SSE connection closed');
    const cancelSession = vi.fn();

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: undefined,
        getSession: async () => ({ status: 'running' }),
        cancelSession,
        collectEvents: async () => {
          throw failure;
        },
      }),
    ).rejects.toBe(failure);
    expect(cancelSession).not.toHaveBeenCalled();
  });

  it('preserves an explicit timeout when REST still reports an active session', async () => {
    const timeout = new SessionEventCollectionTimeoutError(10);
    const cancelSession = vi.fn();

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: 10,
        getSession: async () => ({ status: 'running' }),
        cancelSession,
        collectEvents: async () => {
          throw timeout;
        },
      }),
    ).rejects.toBe(timeout);
    expect(cancelSession).toHaveBeenCalledOnce();
    expect(cancelSession).toHaveBeenCalledWith('session-1');
  });

  it('preserves an explicit timeout when cancelling the active session also fails', async () => {
    const timeout = new SessionEventCollectionTimeoutError(10);

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: 10,
        getSession: async () => ({ status: 'running' }),
        cancelSession: async () => {
          throw new Error('cancel unavailable');
        },
        collectEvents: async () => {
          throw timeout;
        },
      }),
    ).rejects.toBe(timeout);
  });

  it('preserves the collection failure if REST reconciliation also fails', async () => {
    const collectionFailure = new Error('SSE connection closed');

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: undefined,
        getSession: async () => {
          throw new Error('REST unavailable');
        },
        cancelSession: vi.fn(),
        collectEvents: async () => {
          throw collectionFailure;
        },
      }),
    ).rejects.toBe(collectionFailure);
  });

  it('does not delay caller cancellation with REST reconciliation', async () => {
    const abort = new AbortController();
    const cancellation = new Error('loop cancelled');
    const getSession = vi.fn();
    const cancelSession = vi.fn();
    abort.abort(cancellation);

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: undefined,
        signal: abort.signal,
        getSession,
        cancelSession,
        collectEvents: async () => {
          throw cancellation;
        },
      }),
    ).rejects.toBe(cancellation);
    expect(getSession).not.toHaveBeenCalled();
    expect(cancelSession).not.toHaveBeenCalled();
  });

  it('does not cancel an unrecognized non-terminal status on deadline expiry', async () => {
    const timeout = new SessionEventCollectionTimeoutError(10);
    const cancelSession = vi.fn();

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: 10,
        getSession: async () => ({ status: 'future-state' }),
        cancelSession,
        collectEvents: async () => {
          throw timeout;
        },
      }),
    ).rejects.toBe(timeout);
    expect(cancelSession).not.toHaveBeenCalled();
  });
});

describe('scheduleSessionDeadline', () => {
  it('does not turn the unbounded direct-process case into an immediate timer', () => {
    const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
    const onTimeout = vi.fn();

    expect(scheduleSessionDeadline(undefined, onTimeout)).toBeNull();
    expect(setTimeoutSpy).not.toHaveBeenCalled();
    expect(onTimeout).not.toHaveBeenCalled();
  });

  it('schedules an explicitly requested direct-process deadline', async () => {
    vi.useFakeTimers();
    const onTimeout = vi.fn();

    const timer = scheduleSessionDeadline(600_000, onTimeout);
    expect(timer).not.toBeNull();
    await vi.advanceTimersByTimeAsync(600_000);
    expect(onTimeout).toHaveBeenCalledTimes(1);
  });

  it('rejects a direct-process deadline outside the platform timer range', () => {
    expect(() => scheduleSessionDeadline(0, vi.fn())).toThrow(RangeError);
    expect(() => scheduleSessionDeadline(2_147_483_648, vi.fn())).toThrow(RangeError);
  });
});

describe('direct child supervision', () => {
  it('keeps ordinary failure, explicit timeout, and outer cancellation distinct', () => {
    expect(
      classifyDirectChildExit({ code: 1, timedOut: false, aborted: false, stderr: 'bad input' }),
    ).toEqual({ success: false, finalStatus: 'failed (exit 1)', error: 'bad input' });
    expect(
      classifyDirectChildExit({ code: null, timedOut: true, aborted: false, stderr: '' }),
    ).toEqual({
      success: true,
      finalStatus: 'timeout (cap reached, work-in-progress preserved)',
    });
    expect(
      classifyDirectChildExit({ code: null, timedOut: false, aborted: true, stderr: 'SIGTERM' }),
    ).toEqual({ success: false, finalStatus: 'cancelled', error: 'Loop cancelled' });
  });

  it('does not schedule a deadline for an unbounded child', () => {
    const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
    const terminate = vi.fn();
    const supervision = createDirectChildSupervision({
      timeoutMs: undefined,
      terminate,
      onTimeout: vi.fn(),
    });

    supervision.start();
    supervision.cleanup();

    expect(setTimeoutSpy).not.toHaveBeenCalled();
    expect(terminate).not.toHaveBeenCalled();
    expect(supervision.timedOut).toBe(false);
    expect(supervision.aborted).toBe(false);
  });

  it('classifies only an explicit deadline as the resumable timeout cap', async () => {
    vi.useFakeTimers();
    const abort = new AbortController();
    const terminate = vi.fn();
    const onTimeout = vi.fn();
    const supervision = createDirectChildSupervision({
      timeoutMs: 600_000,
      signal: abort.signal,
      terminate,
      onTimeout,
    });

    supervision.start();
    await vi.advanceTimersByTimeAsync(600_000);
    abort.abort(new Error('outer cancellation arrived after the cap'));

    expect(supervision.timedOut).toBe(true);
    expect(supervision.aborted).toBe(false);
    expect(onTimeout).toHaveBeenCalledOnce();
    expect(terminate).toHaveBeenCalledOnce();
    supervision.cleanup();
  });

  it('aborts promptly without later reclassifying cancellation as timeout', async () => {
    vi.useFakeTimers();
    const abort = new AbortController();
    const terminate = vi.fn();
    const onTimeout = vi.fn();
    const removeEventListener = vi.spyOn(abort.signal, 'removeEventListener');
    const supervision = createDirectChildSupervision({
      timeoutMs: 600_000,
      signal: abort.signal,
      terminate,
      onTimeout,
    });

    supervision.start();
    abort.abort(new Error('outer loop cancelled'));
    await vi.advanceTimersByTimeAsync(600_000);
    supervision.cleanup();

    expect(supervision.aborted).toBe(true);
    expect(supervision.timedOut).toBe(false);
    expect(terminate).toHaveBeenCalledOnce();
    expect(onTimeout).not.toHaveBeenCalled();
    expect(removeEventListener).toHaveBeenCalledOnce();
  });

  it('honors a pre-aborted loop without allocating a child timer', () => {
    const abort = new AbortController();
    abort.abort(new Error('already cancelled'));
    const setTimeoutSpy = vi.spyOn(globalThis, 'setTimeout');
    const terminate = vi.fn();
    const supervision = createDirectChildSupervision({
      timeoutMs: 600_000,
      signal: abort.signal,
      terminate,
      onTimeout: vi.fn(),
    });

    supervision.start();

    expect(supervision.aborted).toBe(true);
    expect(supervision.timedOut).toBe(false);
    expect(terminate).toHaveBeenCalledOnce();
    expect(setTimeoutSpy).not.toHaveBeenCalled();
  });
});
