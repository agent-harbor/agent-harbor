/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SSE (Server-Sent Events) client for real-time session event streaming.
 *
 * Provides an event emitter pattern for subscribing to session events
 * from the Agent Harbor REST API.
 *
 * @see https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events
 */

import { EventSource, type EventSourceInit } from 'eventsource';
import type { SessionEvent } from './client.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Event types that can be subscribed to.
 */
export type SSEEventType =
  | 'status'
  | 'log'
  | 'progress'
  | 'thinking'
  | 'tool_execution'
  | 'file_edit'
  | 'error'
  | 'open'
  | 'close';

/**
 * Handler function for session events.
 */
export type SessionEventHandler = (event: SessionEvent) => void;

/**
 * Handler function for connection events.
 */
export type ConnectionEventHandler = (event?: Error) => void;

/**
 * Options for the SSE client.
 */
export interface SSEClientOptions {
  /**
   * Headers to include in the SSE connection request.
   */
  headers?: Record<string, string>;

  /**
   * Whether to automatically reconnect on connection loss.
   * @default true
   */
  autoReconnect?: boolean;

  /**
   * Delay in milliseconds before attempting to reconnect.
   * @default 3000
   */
  reconnectDelayMs?: number;

  /**
   * Maximum number of reconnection attempts.
   * @default 10
   */
  maxReconnectAttempts?: number;
}

// =============================================================================
// SSE Client
// =============================================================================

/**
 * SSE client for subscribing to session events.
 *
 * Uses the EventSource API to connect to the SSE endpoint and
 * provides an event emitter pattern for handling events.
 *
 * @example
 * ```typescript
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
   * @param url - SSE endpoint URL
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
   * Cancels any pending reconnection attempts.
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
   * Creates and configures the EventSource connection.
   */
  private createEventSource(): void {
    // The eventsource package accepts options as second parameter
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

      // Construct a SessionEvent with the type field
      const sessionEvent: SessionEvent = {
        ...data,
        type: eventType as SessionEvent['type'],
      } as SessionEvent;

      this.notifyEvent(sessionEvent);
    } catch (error) {
      // Log parse errors but don't crash
      console.error('Failed to parse SSE event:', error, 'Raw data:', event.data);
    }
  }

  /**
   * Schedules a reconnection attempt.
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

/**
 * Creates an SSE client for a session.
 *
 * @param eventsUrl - SSE events endpoint URL
 * @param options - Client options
 * @returns Configured SSE client
 */
export function createSSEClient(eventsUrl: string, options?: SSEClientOptions): SSEClient {
  return new SSEClient(eventsUrl, options);
}

/**
 * Waits for a session to complete by monitoring SSE events.
 *
 * Returns when the session reaches a terminal state (completed, failed, cancelled, stopped).
 *
 * @param eventsUrl - SSE events endpoint URL
 * @param timeoutMs - Optional timeout in milliseconds
 * @returns Promise that resolves with the final status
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
 * Useful for recording session transcripts.
 *
 * @param eventsUrl - SSE events endpoint URL
 * @param timeoutMs - Optional timeout in milliseconds
 * @returns Promise that resolves with all collected events
 */
export async function collectSessionEvents(
  eventsUrl: string,
  timeoutMs?: number,
): Promise<SessionEvent[]> {
  const events: SessionEvent[] = [];

  return new Promise((resolve, reject) => {
    const client = createSSEClient(eventsUrl, { autoReconnect: true });
    let timeoutHandle: ReturnType<typeof setTimeout> | null = null;

    const cleanup = () => {
      if (timeoutHandle) {
        clearTimeout(timeoutHandle);
      }
      client.close();
    };

    if (timeoutMs) {
      timeoutHandle = setTimeout(() => {
        cleanup();
        reject(new Error(`Event collection timed out after ${timeoutMs}ms`));
      }, timeoutMs);
    }

    const terminalStates = new Set(['completed', 'failed', 'cancelled', 'stopped']);

    client.onEvent(event => {
      events.push(event);

      if (event.type === 'status') {
        const statusEvent = event;
        if (terminalStates.has(statusEvent.status)) {
          cleanup();
          resolve(events);
        }
      }
    });

    client.onError((error: Error | undefined) => {
      console.error('SSE error while collecting events:', error);
    });

    client.connect();
  });
}
