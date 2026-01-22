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
import type { ConnectionEventHandler, SessionEvent, SessionEventHandler, SSEClientOptions } from './types.js';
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
export declare class SSEClient {
    private eventSource;
    private readonly url;
    private readonly options;
    private eventHandlers;
    private openHandlers;
    private closeHandlers;
    private errorHandlers;
    private reconnectAttempts;
    private reconnectTimeout;
    private isClosing;
    /**
     * Creates a new SSE client.
     *
     * @param url - SSE endpoint URL (e.g., 'http://localhost:8080/api/v1/sessions/abc/events')
     * @param options - Client options
     */
    constructor(url: string, options?: SSEClientOptions);
    /**
     * Gets the URL this client connects to.
     */
    getUrl(): string;
    /**
     * Connects to the SSE endpoint.
     *
     * If already connected, this is a no-op.
     */
    connect(): void;
    /**
     * Closes the SSE connection.
     *
     * Cancels any pending reconnection attempts and notifies close handlers.
     */
    close(): void;
    /**
     * Returns whether the client is currently connected.
     */
    get isConnected(): boolean;
    /**
     * Returns whether the client is currently connecting.
     */
    get isConnecting(): boolean;
    /**
     * Returns whether the client is closed.
     */
    get isClosed(): boolean;
    /**
     * Registers a handler for session events.
     *
     * @param handler - Event handler function
     * @returns Function to unregister the handler
     */
    onEvent(handler: SessionEventHandler): () => void;
    /**
     * Registers a handler for connection open events.
     *
     * Called when the SSE connection is established.
     *
     * @param handler - Connection handler function
     * @returns Function to unregister the handler
     */
    onOpen(handler: ConnectionEventHandler): () => void;
    /**
     * Registers a handler for connection close events.
     *
     * Called when the SSE connection is closed (either intentionally or due to error).
     *
     * @param handler - Connection handler function
     * @returns Function to unregister the handler
     */
    onClose(handler: ConnectionEventHandler): () => void;
    /**
     * Registers a handler for connection error events.
     *
     * Called when an SSE connection error occurs. Note that transient errors
     * may not close the connection if auto-reconnect is enabled.
     *
     * @param handler - Error handler function
     * @returns Function to unregister the handler
     */
    onError(handler: ConnectionEventHandler): () => void;
    /**
     * Removes all event handlers.
     *
     * Useful for cleanup when the client will be reused.
     */
    removeAllHandlers(): void;
    /**
     * Creates and configures the EventSource connection.
     */
    private createEventSource;
    /**
     * Handles an incoming SSE event.
     *
     * @param eventType - Type of the event
     * @param event - Raw MessageEvent from EventSource
     */
    private handleEvent;
    /**
     * Schedules a reconnection attempt with exponential backoff.
     */
    private scheduleReconnect;
    /**
     * Notifies all event handlers of a new event.
     */
    private notifyEvent;
    /**
     * Notifies all open handlers.
     */
    private notifyOpen;
    /**
     * Notifies all close handlers.
     */
    private notifyClose;
    /**
     * Notifies all error handlers.
     */
    private notifyError;
}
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
export declare function createSSEClient(eventsUrl: string, options?: SSEClientOptions): SSEClient;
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
export declare function waitForSessionCompletion(eventsUrl: string, timeoutMs?: number): Promise<string>;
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
export declare function collectSessionEvents(eventsUrl: string, timeoutMs?: number): Promise<SessionEvent[]>;
//# sourceMappingURL=client.d.ts.map