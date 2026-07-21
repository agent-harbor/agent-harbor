/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { RestApiClient, SessionEvent } from '../api.js';

export type EventCallback = (event: SessionEvent) => void;

export interface SessionEventSubscriptionOptions {
  /** Replay the manager's bounded recent-event window before live delivery. */
  replayRecentEvents?: boolean;
}

export type SessionEventSubscriber = (
  sessionId: string,
  callback: EventCallback,
  options?: SessionEventSubscriptionOptions,
) => () => void;

export interface SseLogger {
  log: (...args: unknown[]) => void;
}

export interface ConnectionStats {
  activeSessions: number;
  sessions: Array<{ sessionId: string; subscriberCount: number }>;
}

export interface SessionSubscriptionManager {
  subscribeToSession: SessionEventSubscriber;
  getConnectionStats: () => ConnectionStats;
}

export interface SessionSubscriptionManagerOptions {
  closeGraceMs?: number;
  /**
   * Number of recent events retained for subscribers that explicitly request
   * replay when joining an existing session connection. Set to zero to disable
   * replay globally.
   */
  replayBufferSize?: number;
}

interface CallbackSubscription {
  callback: EventCallback;
  replaying: boolean;
  queuedEvents: SessionEvent[];
}

interface SubscriptionInfo {
  eventSource: EventSource | undefined;
  callbacks: Map<EventCallback, CallbackSubscription>;
  replayBuffer: SessionEvent[];
  sourceEventQueue: SessionEvent[];
  dispatchingSourceEvents: boolean;
  closeTimer: ReturnType<typeof setTimeout> | undefined;
}

const DEFAULT_REPLAY_BUFFER_SIZE = 256;

/**
 * Creates a de-duplicating browser EventSource subscription manager around a
 * host-provided REST client. The SolidStart app passes its configured client;
 * editor webviews can pass a bridge that implements subscribeToSessionEvents.
 */
export function createSessionSubscriptionManager(
  apiClient: Pick<RestApiClient, 'subscribeToSessionEvents'>,
  logger?: SseLogger,
  options: SessionSubscriptionManagerOptions = {},
): SessionSubscriptionManager {
  const activeConnections = new Map<string, SubscriptionInfo>();
  const closeGraceMs = options.closeGraceMs ?? 250;
  const configuredReplayBufferSize = options.replayBufferSize;
  const replayBufferSize =
    configuredReplayBufferSize === undefined || !Number.isFinite(configuredReplayBufferSize)
      ? DEFAULT_REPLAY_BUFFER_SIZE
      : Math.max(0, Math.floor(configuredReplayBufferSize));

  const closeIfStillUnused = (sessionId: string, subscription: SubscriptionInfo) => {
    const current = activeConnections.get(sessionId);
    if (current !== subscription || current.callbacks.size > 0) {
      return;
    }
    logger?.log(`[SSEManager] No more subscribers for session ${sessionId} - closing EventSource`);
    // Delete the generation before closing. A final event queued by close()
    // must not leak into a replacement connection for the same session.
    activeConnections.delete(sessionId);
    const eventSource = current.eventSource;
    current.eventSource = undefined;
    current.replayBuffer.length = 0;
    current.sourceEventQueue.length = 0;
    eventSource?.close();
  };

  const scheduleCloseIfUnused = (sessionId: string, subscription: SubscriptionInfo) => {
    if (subscription.callbacks.size > 0 || subscription.closeTimer !== undefined) {
      return;
    }

    if (closeGraceMs <= 0) {
      closeIfStillUnused(sessionId, subscription);
    } else {
      subscription.closeTimer = setTimeout(
        () => closeIfStillUnused(sessionId, subscription),
        closeGraceMs,
      );
    }
  };

  const recordReplayEvent = (subscription: SubscriptionInfo, event: SessionEvent) => {
    if (replayBufferSize <= 0) return;

    subscription.replayBuffer.push(event);
    const overflow = subscription.replayBuffer.length - replayBufferSize;
    if (overflow > 0) {
      subscription.replayBuffer.splice(0, overflow);
    }
  };

  const dispatchSourceEvent = (
    sessionId: string,
    subscription: SubscriptionInfo,
    event: SessionEvent,
  ) => {
    recordReplayEvent(subscription, event);

    let firstError: unknown;
    let callbackFailed = false;
    // Snapshot the callback states so a subscriber added re-entrantly receives
    // this event from replay, but not a second time from Map iteration.
    for (const callbackSubscription of [...subscription.callbacks.values()]) {
      // An earlier callback in this snapshot can synchronously unsubscribe and
      // remount another callback with a new state object. Never invoke the
      // detached generation after its replacement has already replayed.
      if (subscription.callbacks.get(callbackSubscription.callback) !== callbackSubscription) {
        continue;
      }
      if (callbackSubscription.replaying) {
        callbackSubscription.queuedEvents.push(event);
        continue;
      }

      try {
        callbackSubscription.callback(event);
      } catch (error) {
        // One consumer must not prevent the other consumers sharing this
        // EventSource from observing the same event. Detach the failed
        // consumer so it cannot poison every later event on the connection.
        if (subscription.callbacks.get(callbackSubscription.callback) === callbackSubscription) {
          subscription.callbacks.delete(callbackSubscription.callback);
        }
        callbackSubscription.queuedEvents.length = 0;
        try {
          scheduleCloseIfUnused(sessionId, subscription);
        } catch {
          // The connection is detached before close(), so retain the callback
          // error as the actionable failure even if the host close handle errs.
        }
        if (!callbackFailed) {
          firstError = error;
          callbackFailed = true;
        }
      }
    }

    if (callbackFailed) throw firstError;
  };

  const drainSourceEvents = (sessionId: string, subscription: SubscriptionInfo) => {
    // Host bridges are allowed to emit synchronously from their subscribe
    // method. Wait until its close handle is owned before invoking user code.
    if (subscription.eventSource === undefined || subscription.dispatchingSourceEvents) return;

    subscription.dispatchingSourceEvents = true;
    let firstError: unknown;
    let callbackFailed = false;
    try {
      while (
        activeConnections.get(sessionId) === subscription &&
        subscription.sourceEventQueue.length > 0
      ) {
        const event = subscription.sourceEventQueue.shift()!;
        try {
          dispatchSourceEvent(sessionId, subscription, event);
        } catch (error) {
          // Continue draining in wire order so healthy subscribers are not
          // starved by another subscriber's failure.
          if (!callbackFailed) {
            firstError = error;
            callbackFailed = true;
          }
        }
      }
    } finally {
      subscription.dispatchingSourceEvents = false;
    }

    if (callbackFailed) throw firstError;
  };

  const enqueueSourceEvent = (
    sessionId: string,
    subscription: SubscriptionInfo,
    event: SessionEvent,
  ) => {
    // EventSource callbacks can outlive close(). Match the captured generation
    // rather than looking up a new connection by session ID and broadcasting
    // an old source's event into it.
    if (activeConnections.get(sessionId) !== subscription) return;
    subscription.sourceEventQueue.push(event);
    drainSourceEvents(sessionId, subscription);
  };

  const discardFailedSubscription = (sessionId: string, subscription: SubscriptionInfo) => {
    if (activeConnections.get(sessionId) === subscription) {
      activeConnections.delete(sessionId);
    }
    if (subscription.closeTimer !== undefined) {
      clearTimeout(subscription.closeTimer);
      subscription.closeTimer = undefined;
    }
    const eventSource = subscription.eventSource;
    subscription.eventSource = undefined;
    subscription.callbacks.clear();
    subscription.replayBuffer.length = 0;
    subscription.sourceEventQueue.length = 0;
    try {
      eventSource?.close();
    } catch {
      // Preserve the callback/subscription error that made setup fail. The
      // generation has already been detached, so a close error cannot leak it.
    }
  };

  const replayToCallback = (
    sessionId: string,
    subscription: SubscriptionInfo,
    callbackSubscription: CallbackSubscription,
  ) => {
    const replay = [...subscription.replayBuffer];
    try {
      replay.forEach(event => callbackSubscription.callback(event));
      // A replay callback can synchronously cause a new source event. Keep it
      // queued behind the replay snapshot, including further re-entrant events
      // appended while this loop drains.
      while (callbackSubscription.queuedEvents.length > 0) {
        callbackSubscription.callback(callbackSubscription.queuedEvents.shift()!);
      }
      callbackSubscription.replaying = false;
    } catch (error) {
      callbackSubscription.replaying = false;
      callbackSubscription.queuedEvents.length = 0;
      if (subscription.callbacks.get(callbackSubscription.callback) === callbackSubscription) {
        subscription.callbacks.delete(callbackSubscription.callback);
      }
      try {
        scheduleCloseIfUnused(sessionId, subscription);
      } catch {
        // Preserve the callback failure after close detached the generation.
      }
      throw error;
    }
  };

  const subscribeToSession: SessionEventSubscriber = (sessionId, callback, subscriberOptions) => {
    logger?.log(`[SSEManager] Subscribe request for session ${sessionId}`);

    let subscription = activeConnections.get(sessionId);

    if (!subscription) {
      logger?.log(`[SSEManager] Creating NEW EventSource for session ${sessionId}`);
      const createdSubscription: SubscriptionInfo = {
        eventSource: undefined,
        callbacks: new Map([[callback, { callback, replaying: false, queuedEvents: [] }]]),
        replayBuffer: [],
        sourceEventQueue: [],
        dispatchingSourceEvents: false,
        closeTimer: undefined,
      };
      subscription = createdSubscription;

      // Register the connection and its first callback before asking the host
      // to subscribe. Bridge implementations may synchronously replay their
      // current state from subscribeToSessionEvents().
      activeConnections.set(sessionId, createdSubscription);
      try {
        const eventSource = apiClient.subscribeToSessionEvents(sessionId, event =>
          enqueueSourceEvent(sessionId, createdSubscription, event),
        );
        createdSubscription.eventSource = eventSource;
        if (activeConnections.get(sessionId) !== createdSubscription) {
          throw new Error(`SSE connection for session ${sessionId} lost ownership during setup`);
        }
        drainSourceEvents(sessionId, createdSubscription);
      } catch (error) {
        discardFailedSubscription(sessionId, createdSubscription);
        throw error;
      }
    } else {
      if (subscription.closeTimer !== undefined) {
        clearTimeout(subscription.closeTimer);
        subscription.closeTimer = undefined;
      }
      logger?.log(`[SSEManager] Reusing existing EventSource for session ${sessionId}`);

      if (!subscription.callbacks.has(callback)) {
        const replayRecentEvents = subscriberOptions?.replayRecentEvents === true;
        const callbackSubscription = {
          callback,
          replaying: replayRecentEvents,
          queuedEvents: [],
        };
        subscription.callbacks.set(callback, callbackSubscription);
        if (replayRecentEvents) {
          replayToCallback(sessionId, subscription, callbackSubscription);
        }
      }
    }

    logger?.log(
      `[SSEManager] Session ${sessionId} now has ${subscription.callbacks.size} subscribers`,
    );

    return () => {
      logger?.log(`[SSEManager] Unsubscribe request for session ${sessionId}`);
      const sub = activeConnections.get(sessionId);
      if (sub !== subscription) return;

      const callbackSubscription = sub.callbacks.get(callback);
      sub.callbacks.delete(callback);
      if (callbackSubscription) callbackSubscription.queuedEvents.length = 0;
      logger?.log(`[SSEManager] Session ${sessionId} now has ${sub.callbacks.size} subscribers`);
      scheduleCloseIfUnused(sessionId, sub);
    };
  };

  return {
    subscribeToSession,
    getConnectionStats: () => ({
      activeSessions: activeConnections.size,
      sessions: Array.from(activeConnections.keys()).map(sessionId => ({
        sessionId,
        subscriberCount: activeConnections.get(sessionId)?.callbacks.size || 0,
      })),
    }),
  };
}

export function createSessionSubscriber(
  apiClient: Pick<RestApiClient, 'subscribeToSessionEvents'>,
  logger?: SseLogger,
): SessionEventSubscriber {
  return createSessionSubscriptionManager(apiClient, logger).subscribeToSession;
}
