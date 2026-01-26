/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Context, Effect, Layer, Stream, Chunk, Option } from 'effect';
import type { SessionEvent } from '~/lib/api';

/**
 * SSEManager service interface for managing Server-Sent Events connections.
 * Provides Effect Stream-based API for consuming SSE events with backpressure support.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export interface SSEManager {
  /**
   * Creates an Effect Stream of events for a session.
   * The stream will automatically manage the EventSource lifecycle.
   *
   * @param sessionId - The session to subscribe to
   * @returns Stream of SessionEvent objects
   */
  readonly subscribe: (sessionId: string) => Stream.Stream<SessionEvent, Error>;

  /**
   * Gets statistics about active connections (for debugging).
   *
   * @returns Effect that yields connection statistics
   */
  readonly getStats: () => Effect.Effect<{
    activeSessions: number;
    sessions: Array<{ sessionId: string; subscriberCount: number }>;
  }>;
}

/**
 * SSEManager service context tag for dependency injection.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export class SSEManager extends Context.Tag('SSEManager')<SSEManager, SSEManager>() {}

/**
 * Type for EventSource factory function.
 * Allows injecting custom EventSource implementations for testing.
 */
export type EventSourceFactory = (
  sessionId: string,
  onEvent: (event: SessionEvent) => void,
  onError: (error: Error) => void,
) => EventSource;

/**
 * Active connection tracker for managing EventSource instances.
 */
interface ConnectionInfo {
  eventSource: EventSource;
  subscriberCount: number;
}

/**
 * Default EventSource factory for production use.
 * Creates EventSource by calling the API client's subscribeToSessionEvents method.
 */
const defaultEventSourceFactory: EventSourceFactory = (sessionId, onEvent, onError) => {
  // Dynamic import to avoid circular dependencies
  // eslint-disable-next-line @typescript-eslint/no-require-imports
  const { apiClient } = require('~/lib/api') as typeof import('~/lib/api');

  // Use the existing apiClient.subscribeToSessionEvents method
  const eventSource = apiClient.subscribeToSessionEvents(sessionId, (event: SessionEvent) => {
    onEvent(event);
  });

  // Add error handler
  eventSource.onerror = (_event: Event) => {
    onError(new Error(`SSE connection error for session ${sessionId}`));
  };

  return eventSource;
};

/**
 * Creates an SSEManager implementation.
 * Each instance gets its own activeConnections map to avoid state sharing between tests.
 *
 * @param eventSourceFactory - Factory for creating EventSource instances
 * @returns SSEManager service implementation
 */
function createSSEManagerService(eventSourceFactory: EventSourceFactory) {
  // Create a fresh connections map for this instance
  const activeConnections = new Map<string, ConnectionInfo>();

  return {
    subscribe: (sessionId: string) =>
      Stream.async<SessionEvent, Error>((emit) => {
        // Reserved for future backpressure handling
        // const queue: SessionEvent[] = [];
        let closed = false;

        const onEvent = (event: SessionEvent) => {
          if (closed) return;

          // Use Effect.sync to emit the event as a chunk
          emit(Effect.succeed(Chunk.of(event)));
        };

        const onError = (error: Error) => {
          if (closed) return;
          emit(Effect.fail(Option.some(error)));
        };

        // Check if connection already exists
        let connection = activeConnections.get(sessionId);

        if (!connection) {
          // Create new EventSource
          const eventSource = eventSourceFactory(sessionId, onEvent, onError);

          connection = {
            eventSource,
            subscriberCount: 0,
          };

          activeConnections.set(sessionId, connection);
        }

        // Increment subscriber count
        connection.subscriberCount++;

        // Add event listener to existing EventSource
        const handleMessage = (event: MessageEvent) => {
          try {
            const sessionEvent = JSON.parse(event.data) as SessionEvent;
            onEvent(sessionEvent);
          } catch (err) {
            onError(new Error(`Failed to parse SSE event: ${err}`));
          }
        };

        connection.eventSource.addEventListener('message', handleMessage);

        // Return cleanup function
        return Effect.sync(() => {
          closed = true;

          const conn = activeConnections.get(sessionId);
          if (conn) {
            conn.eventSource.removeEventListener('message', handleMessage);
            conn.subscriberCount--;

            // Close EventSource if no more subscribers
            if (conn.subscriberCount === 0) {
              conn.eventSource.close();
              activeConnections.delete(sessionId);
            }
          }
        });
      }),

    getStats: () =>
      Effect.sync(() => ({
        activeSessions: activeConnections.size,
        sessions: Array.from(activeConnections.entries()).map(([sessionId, info]) => ({
          sessionId,
          subscriberCount: info.subscriberCount,
        })),
      })),
  };
}

/**
 * Live SSEManager Layer for production use.
 * Uses real EventSource connections via the API client.
 */
export const LiveSSEManager: Layer.Layer<SSEManager> = Layer.succeed(
  SSEManager,
  createSSEManagerService(defaultEventSourceFactory) as any,
);

/**
 * Creates a test SSEManager Layer with a mock EventSource factory.
 * Useful for testing without creating real SSE connections.
 *
 * @param eventSourceFactory - Mock EventSource factory
 * @returns Layer providing the test SSEManager service
 */
export function TestSSEManager(
  eventSourceFactory: EventSourceFactory,
): Layer.Layer<SSEManager> {
  return Layer.succeed(SSEManager, createSSEManagerService(eventSourceFactory) as any);
}

/**
 * Creates a mock EventSource factory for testing.
 * Returns a factory that can be controlled programmatically.
 *
 * @returns Object with factory and control methods
 */
export function createMockEventSourceFactory(): {
  factory: EventSourceFactory;
  emit: (sessionId: string, event: SessionEvent) => void;
  error: (sessionId: string, error: Error) => void;
  close: (sessionId: string) => void;
} {
  const handlers = new Map<
    string,
    {
      onEvent: (event: SessionEvent) => void;
      onError: (error: Error) => void;
    }
  >();

  const mockEventSources = new Map<string, EventSource>();
  const eventListeners = new Map<string, Array<(event: MessageEvent) => void>>();

  const factory: EventSourceFactory = (sessionId, onEvent, onError) => {
    handlers.set(sessionId, { onEvent, onError });

    // Initialize listeners array for this session if it doesn't exist
    if (!eventListeners.has(sessionId)) {
      eventListeners.set(sessionId, []);
    }

    const mockEventSource = {
      close: () => {
        handlers.delete(sessionId);
        mockEventSources.delete(sessionId);
        eventListeners.delete(sessionId);
      },
      addEventListener: (type: string, listener: any) => {
        if (type === 'message') {
          const listeners = eventListeners.get(sessionId);
          if (listeners) {
            listeners.push(listener as (event: MessageEvent) => void);
          }
        }
      },
      removeEventListener: (type: string, listener: any) => {
        if (type === 'message') {
          const listeners = eventListeners.get(sessionId);
          if (listeners) {
            const index = listeners.indexOf(listener as (event: MessageEvent) => void);
            if (index !== -1) {
              listeners.splice(index, 1);
            }
          }
        }
      },
      readyState: 1,
      url: '',
      withCredentials: false,
      onopen: null,
      onmessage: null,
      onerror: null,
      dispatchEvent: () => true,
      CONNECTING: 0,
      OPEN: 1,
      CLOSED: 2,
    } as EventSource;

    mockEventSources.set(sessionId, mockEventSource);

    return mockEventSource;
  };

  return {
    factory,
    emit: (sessionId: string, event: SessionEvent) => {
      // Emit to all event listeners via the standard EventSource message event mechanism
      // This ensures all subscribers (both first and subsequent) receive events the same way
      const listeners = eventListeners.get(sessionId);
      if (listeners) {
        const messageEvent = {
          data: JSON.stringify(event),
          type: 'message',
        } as MessageEvent;

        for (const listener of listeners) {
          listener(messageEvent);
        }
      }
    },
    error: (sessionId: string, error: Error) => {
      // Trigger the onerror handler on the EventSource
      const eventSource = mockEventSources.get(sessionId);
      if (eventSource && eventSource.onerror) {
        // Call onerror with a fake ErrorEvent
        eventSource.onerror({} as Event);
      }

      // Also call the original handler for backwards compatibility
      const handler = handlers.get(sessionId);
      if (handler) {
        handler.onError(error);
      }
    },
    close: (sessionId: string) => {
      const eventSource = mockEventSources.get(sessionId);
      if (eventSource) {
        eventSource.close();
      }
    },
  };
}
