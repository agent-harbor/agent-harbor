/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { RestApiClient, SessionEvent } from '../api.js';

export type EventCallback = (event: SessionEvent) => void;
export type SessionEventSubscriber = (sessionId: string, callback: EventCallback) => () => void;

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
}

interface SubscriptionInfo {
  eventSource: EventSource;
  callbacks: Set<EventCallback>;
  replay: SessionEvent[];
  closeTimer: ReturnType<typeof setTimeout> | undefined;
}

const MAX_REPLAY_EVENTS = 256;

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

  const subscribeToSession: SessionEventSubscriber = (sessionId, callback) => {
    logger?.log(`[SSEManager] Subscribe request for session ${sessionId}`);

    let subscription = activeConnections.get(sessionId);

    if (!subscription) {
      logger?.log(`[SSEManager] Creating NEW EventSource for session ${sessionId}`);
      const eventSource = apiClient.subscribeToSessionEvents(sessionId, event => {
        const sub = activeConnections.get(sessionId);
        if (sub) {
          sub.replay.push(event);
          if (sub.replay.length > MAX_REPLAY_EVENTS) {
            sub.replay.splice(0, sub.replay.length - MAX_REPLAY_EVENTS);
          }
          sub.callbacks.forEach(cb => cb(event));
        }
      });

      subscription = {
        eventSource,
        callbacks: new Set(),
        replay: [],
        closeTimer: undefined,
      };

      activeConnections.set(sessionId, subscription);
    } else {
      if (subscription.closeTimer !== undefined) {
        clearTimeout(subscription.closeTimer);
        subscription.closeTimer = undefined;
      }
      logger?.log(`[SSEManager] Reusing existing EventSource for session ${sessionId}`);
    }

    subscription.callbacks.add(callback);
    // Multiple consumers share one EventSource. A consumer mounted after the
    // connection's history replay must still observe the events that arrived
    // before it joined (for example, activity link spans when a route-level
    // terminal subscriber opens the stream first).
    for (const event of subscription.replay) {
      callback(event);
    }
    logger?.log(
      `[SSEManager] Session ${sessionId} now has ${subscription.callbacks.size} subscribers`,
    );

    return () => {
      logger?.log(`[SSEManager] Unsubscribe request for session ${sessionId}`);
      const sub = activeConnections.get(sessionId);
      if (!sub) return;

      sub.callbacks.delete(callback);
      logger?.log(`[SSEManager] Session ${sessionId} now has ${sub.callbacks.size} subscribers`);

      if (sub.callbacks.size === 0) {
        if (sub.closeTimer !== undefined) {
          return;
        }

        const closeIfStillUnused = () => {
          const current = activeConnections.get(sessionId);
          if (current !== sub || current.callbacks.size > 0) {
            return;
          }
          logger?.log(
            `[SSEManager] No more subscribers for session ${sessionId} - closing EventSource`,
          );
          current.eventSource.close();
          activeConnections.delete(sessionId);
        };

        if (closeGraceMs <= 0) {
          closeIfStillUnused();
        } else {
          sub.closeTimer = setTimeout(closeIfStillUnused, closeGraceMs);
        }
      }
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
