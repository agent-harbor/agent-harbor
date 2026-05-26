/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SSE (Server-Sent Events) client for real-time session event streaming.
 *
 * Provides an event emitter pattern for subscribing to session events
 * from the Agent Harbor REST API. Supports automatic reconnection with
 * exponential backoff.
 *
 * @see https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events
 */

import { EventSource, type EventSourceInit } from 'eventsource';
import type {
  ConnectionEventHandler,
  SessionEvent,
  SessionEventHandler,
  SSEClientOptions,
  SSEEventType,
} from './types.js';

// =============================================================================
// SSE Client
// =============================================================================

/**
 * SSE client for subscribing to session events.
 *
 * Uses the EventSource API to connect to the SSE endpoint and
 * provides an event emitter pattern for handling events.
 *
 * Features:
 * - Automatic reconnection with exponential backoff
 * - Custom headers support for authentication
 * - Event handler registration with unsubscribe functions
 * - Connection state tracking
 *
 * @example
 * ```typescript
 * import { SSEClient } from '@agent-harbor/sse-client';
 *
 * const client = new SSEClient('http://localhost:8080/api/v1/sessions/abc123/events');
 *
 * client.onEvent((event) => {
 *   console.log('Received event:', event);
 * });
 *
 * client.onOpen(() => {
 *   console.log('Connected to SSE');
 * });
 *
 * client.onClose(() => {
 *   console.log('SSE connection closed');
 * });
 *
 * client.connect();
 *
 * // Later...
 * client.close();
 * ```
 */
export class SSEClient {
  private eventSource: EventSource | null = null;
  private readonly url: string;
  private readonly options: Required<SSEClientOptions>;

  private eventHandlers: SessionEventHandler[] = [];
  private openHandlers: ConnectionEventHandler[] = [];
  private closeHandlers: ConnectionEventHandler[] = [];
  private errorHandlers: ConnectionEventHandler[] = [];

  private reconnectAttempts = 0;
  private reconnectTimeout: ReturnType<typeof setTimeout> | null = null;
  private isClosing = false;

  /**
   * Creates a new SSE client.
   *
   * @param url - SSE endpoint URL (e.g., 'http://localhost:8080/api/v1/sessions/abc/events')
   * @param options - Client options
   */
  constructor(url: string, options: SSEClientOptions = {}) {
    this.url = url;
    this.options = {
      headers: options.headers ?? {},
      autoReconnect: options.autoReconnect ?? true,
      reconnectDelayMs: options.reconnectDelayMs ?? 3000,
      maxReconnectAttempts: options.maxReconnectAttempts ?? 10,
    };
  }

  /**
   * Gets the URL this client connects to.
   */
  getUrl(): string {
    return this.url;
  }

  /**
   * Connects to the SSE endpoint.
   *
   * If already connected, this is a no-op.
   */
  connect(): void {
    if (this.eventSource) {
      return;
    }

    this.isClosing = false;
    this.createEventSource();
  }

  /**
   * Closes the SSE connection.
   *
   * Cancels any pending reconnection attempts and notifies close handlers.
   */
  close(): void {
    this.isClosing = true;

    if (this.reconnectTimeout) {
      clearTimeout(this.reconnectTimeout);
      this.reconnectTimeout = null;
    }

    if (this.eventSource) {
      this.eventSource.close();
      this.eventSource = null;
    }

    this.notifyClose();
  }

  /**
   * Returns whether the client is currently connected.
   */
  get isConnected(): boolean {
    return this.eventSource?.readyState === EventSource.OPEN;
  }

  /**
   * Returns whether the client is currently connecting.
   */
  get isConnecting(): boolean {
    return this.eventSource?.readyState === EventSource.CONNECTING;
  }

  /**
   * Returns whether the client is closed.
   */
  get isClosed(): boolean {
    return this.eventSource === null || this.eventSource.readyState === EventSource.CLOSED;
  }

  /**
   * Registers a handler for session events.
   *
   * @param handler - Event handler function
   * @returns Function to unregister the handler
   */
  onEvent(handler: SessionEventHandler): () => void {
    this.eventHandlers.push(handler);
    return () => {
      const index = this.eventHandlers.indexOf(handler);
      if (index >= 0) {
        this.eventHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Registers a handler for connection open events.
   *
   * Called when the SSE connection is established.
   *
   * @param handler - Connection handler function
   * @returns Function to unregister the handler
   */
  onOpen(handler: ConnectionEventHandler): () => void {
    this.openHandlers.push(handler);
    return () => {
      const index = this.openHandlers.indexOf(handler);
      if (index >= 0) {
        this.openHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Registers a handler for connection close events.
   *
   * Called when the SSE connection is closed (either intentionally or due to error).
   *
   * @param handler - Connection handler function
   * @returns Function to unregister the handler
   */
  onClose(handler: ConnectionEventHandler): () => void {
    this.closeHandlers.push(handler);
    return () => {
      const index = this.closeHandlers.indexOf(handler);
      if (index >= 0) {
        this.closeHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Registers a handler for connection error events.
   *
   * Called when an SSE connection error occurs. Note that transient errors
   * may not close the connection if auto-reconnect is enabled.
   *
   * @param handler - Error handler function
   * @returns Function to unregister the handler
   */
  onError(handler: ConnectionEventHandler): () => void {
    this.errorHandlers.push(handler);
    return () => {
      const index = this.errorHandlers.indexOf(handler);
      if (index >= 0) {
        this.errorHandlers.splice(index, 1);
      }
    };
  }

  /**
   * Removes all event handlers.
   *
   * Useful for cleanup when the client will be reused.
   */
  removeAllHandlers(): void {
    this.eventHandlers = [];
    this.openHandlers = [];
    this.closeHandlers = [];
    this.errorHandlers = [];
  }

  // ===========================================================================
  // Private Methods
  // ===========================================================================

  /**
   * Creates and configures the EventSource connection.
   */
  private createEventSource(): void {
    // The eventsource package accepts options as second parameter
    // Use custom fetch to inject headers
    const eventSourceInit: EventSourceInit = {
      fetch: (input, init) =>
        fetch(input, {
          ...init,
          headers: {
            ...init?.headers,
            ...this.options.headers,
          },
        }),
    };

    this.eventSource = new EventSource(this.url, eventSourceInit);

    // Handle connection open
    this.eventSource.onopen = () => {
      this.reconnectAttempts = 0;
      this.notifyOpen();
    };

    // Handle connection errors
    this.eventSource.onerror = error => {
      const err = error instanceof Error ? error : new Error('SSE connection error');
      this.notifyError(err);

      // Handle reconnection
      if (!this.isClosing && this.options.autoReconnect) {
        this.scheduleReconnect();
      }
    };

    // Register event listeners for all event types
    // The server sends events with specific type names
    const eventTypes: SSEEventType[] = [
      'status',
      'log',
      'progress',
      'thinking',
      'tool_execution',
      'file_edit',
      'editor-window-focus',
      'session',
    ];

    for (const eventType of eventTypes) {
      this.eventSource.addEventListener(eventType, (event: MessageEvent<string>) => {
        this.handleEvent(eventType, event);
      });
    }

    // Fallback handler for generic 'message' events
    this.eventSource.onmessage = (event: MessageEvent<string>) => {
      this.handleEvent('status', event);
    };
  }

  /**
   * Handles an incoming SSE event.
   *
   * @param eventType - Type of the event
   * @param event - Raw MessageEvent from EventSource
   */
  private handleEvent(eventType: string, event: MessageEvent<string>): void {
    try {
      const data = JSON.parse(event.data) as Record<string, unknown>;

      // Use the type from the JSON payload if present (the server includes it),
      // otherwise fall back to the SSE event name.
      const payloadType = data['type'];
      const resolvedType = (
        typeof payloadType === 'string' ? payloadType : eventType
      ) as SessionEvent['type'];

      // Construct a SessionEvent with the type field
      const sessionEvent: SessionEvent = {
        ...data,
        type: resolvedType,
      } as SessionEvent;

      this.notifyEvent(sessionEvent);
    } catch (error) {
      // Log parse errors but don't crash
      console.error('Failed to parse SSE event:', error, 'Raw data:', event.data);
    }
  }

  /**
   * Schedules a reconnection attempt with exponential backoff.
   */
  private scheduleReconnect(): void {
    if (this.reconnectTimeout) {
      return;
    }

    this.reconnectAttempts++;

    if (this.reconnectAttempts > this.options.maxReconnectAttempts) {
      const error = new Error(
        `SSE reconnection failed after ${this.options.maxReconnectAttempts} attempts`,
      );
      this.notifyError(error);
      this.close();
      return;
    }

    // Exponential backoff with jitter
    const baseDelay = this.options.reconnectDelayMs;
    const exponentialDelay = baseDelay * Math.pow(2, this.reconnectAttempts - 1);
    const jitter = Math.random() * 1000;
    const delay = Math.min(exponentialDelay + jitter, 30000); // Cap at 30 seconds

    this.reconnectTimeout = setTimeout(() => {
      this.reconnectTimeout = null;
      if (this.eventSource) {
        this.eventSource.close();
        this.eventSource = null;
      }
      this.createEventSource();
    }, delay);
  }

  /**
   * Notifies all event handlers of a new event.
   */
  private notifyEvent(event: SessionEvent): void {
    for (const handler of this.eventHandlers) {
      try {
        handler(event);
      } catch (error) {
        console.error('Error in SSE event handler:', error);
      }
    }
  }

  /**
   * Notifies all open handlers.
   */
  private notifyOpen(): void {
    for (const handler of this.openHandlers) {
      try {
        handler();
      } catch (error) {
        console.error('Error in SSE open handler:', error);
      }
    }
  }

  /**
   * Notifies all close handlers.
   */
  private notifyClose(): void {
    for (const handler of this.closeHandlers) {
      try {
        handler();
      } catch (error) {
        console.error('Error in SSE close handler:', error);
      }
    }
  }

  /**
   * Notifies all error handlers.
   */
  private notifyError(error: Error): void {
    for (const handler of this.errorHandlers) {
      try {
        handler(error);
      } catch (handlerError) {
        console.error('Error in SSE error handler:', handlerError);
      }
    }
  }
}

// =============================================================================
// Factory Functions
// =============================================================================

/**
 * Creates an SSE client for a session events URL.
 *
 * @param eventsUrl - SSE events endpoint URL
 * @param options - Client options
 * @returns Configured SSE client
 *
 * @example
 * ```typescript
 * const client = createSSEClient('http://localhost:8080/api/v1/sessions/abc/events');
 * client.onEvent(event => console.log(event));
 * client.connect();
 * ```
 */
export function createSSEClient(eventsUrl: string, options?: SSEClientOptions): SSEClient {
  return new SSEClient(eventsUrl, options);
}

// =============================================================================
// Utility Functions
// =============================================================================

/**
 * Waits for a session to complete by monitoring SSE events.
 *
 * Returns when the session reaches a terminal state (completed, failed, cancelled, stopped).
 *
 * @param eventsUrl - SSE events endpoint URL
 * @param timeoutMs - Optional timeout in milliseconds
 * @returns Promise that resolves with the final status
 * @throws Error if timeout is exceeded
 *
 * @example
 * ```typescript
 * const finalStatus = await waitForSessionCompletion(
 *   'http://localhost:8080/api/v1/sessions/abc/events',
 *   300000 // 5 minute timeout
 * );
 * console.log('Session finished with status:', finalStatus);
 * ```
 */
export async function waitForSessionCompletion(
  eventsUrl: string,
  timeoutMs?: number,
): Promise<string> {
  return new Promise((resolve, reject) => {
    const client = createSSEClient(eventsUrl, { autoReconnect: true });
    let timeoutHandle: ReturnType<typeof setTimeout> | null = null;

    const cleanup = () => {
      if (timeoutHandle) {
        clearTimeout(timeoutHandle);
      }
      client.close();
    };

    // Set up timeout if specified
    if (timeoutMs) {
      timeoutHandle = setTimeout(() => {
        cleanup();
        reject(new Error(`Session completion timed out after ${timeoutMs}ms`));
      }, timeoutMs);
    }

    // Terminal session states
    const terminalStates = new Set(['completed', 'failed', 'cancelled', 'stopped']);

    client.onEvent(event => {
      if (event.type === 'status') {
        const statusEvent = event;
        if (terminalStates.has(statusEvent.status)) {
          cleanup();
          resolve(statusEvent.status);
        }
      }
    });

    client.onError((error: Error | undefined) => {
      // Don't reject on transient errors - the client will reconnect
      console.error('SSE error while waiting for completion:', error);
    });

    client.connect();
  });
}

/**
 * Collects all events from a session until it completes.
 *
 * Useful for recording session transcripts or debugging.
 *
 * @param eventsUrl - SSE events endpoint URL
 * @param timeoutMs - Optional timeout in milliseconds
 * @returns Promise that resolves with all collected events
 * @throws Error if timeout is exceeded
 *
 * @example
 * ```typescript
 * const events = await collectSessionEvents(
 *   'http://localhost:8080/api/v1/sessions/abc/events',
 *   300000
 * );
 * console.log('Collected', events.length, 'events');
 * ```
 */
export async function collectSessionEvents(
  eventsUrl: string,
  timeoutMs?: number,
): Promise<SessionEvent[]> {
  const events: SessionEvent[] = [];

  return new Promise((resolve, reject) => {
    const client = createSSEClient(eventsUrl, { autoReconnect: true });
    let timeoutHandle: ReturnType<typeof setTimeout> | null = null;
    let settled = false;

    const cleanup = () => {
      if (timeoutHandle) {
        clearTimeout(timeoutHandle);
        timeoutHandle = null;
      }
      client.close();
    };

    const resolveOnce = (value: SessionEvent[]) => {
      if (settled) {
        return;
      }
      settled = true;
      cleanup();
      resolve(value);
    };

    const rejectOnce = (error: Error) => {
      if (settled) {
        return;
      }
      settled = true;
      cleanup();
      reject(error);
    };

    if (timeoutMs) {
      timeoutHandle = setTimeout(() => {
        rejectOnce(new Error(`Event collection timed out after ${timeoutMs}ms`));
      }, timeoutMs);
    }

    const terminalStates = new Set(['completed', 'failed', 'cancelled', 'stopped']);

    client.onEvent(event => {
      events.push(event);

      if (event.type === 'status') {
        const statusEvent = event;
        if (terminalStates.has(statusEvent.status)) {
          resolveOnce(events);
        }
      }
    });

    client.onError((error: Error | undefined) => {
      if (client.isClosed) {
        rejectOnce(error ?? new Error('SSE connection error while collecting events'));
      }
    });

    client.connect();
  });
}
