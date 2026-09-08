/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * @agent-harbor/sse-client - Shared SSE client for Agent Harbor.
 *
 * This package provides a robust SSE (Server-Sent Events) client for
 * subscribing to real-time session events from the Agent Harbor API.
 *
 * Features:
 * - Automatic reconnection with exponential backoff
 * - Custom headers for authentication
 * - Event handler pattern with cleanup functions
 * - Utility functions for common use cases
 *
 * @example
 * ```typescript
 * import { SSEClient, createSSEClient, waitForSessionCompletion } from '@agent-harbor/sse-client';
 *
 * // Basic usage
 * const client = createSSEClient('http://localhost:8080/api/v1/sessions/abc/events');
 * client.onEvent(event => console.log(event));
 * client.connect();
 *
 * // Wait for completion
 * const status = await waitForSessionCompletion(eventsUrl, 300000);
 * ```
 *
 * @packageDocumentation
 */

// Re-export client class and factory functions
export {
  SSEClient,
  createSSEClient,
  waitForSessionCompletion,
  collectSessionEvents,
  collectSessionEventsFromClient,
  SessionEventCollectionTimeoutError,
  type SessionEventCollectionClient,
} from './client.js';

// Re-export all types
export type {
  // Event type constants
  SSEEventType,
  // Event types
  BaseSessionEvent,
  StatusEvent,
  LogEvent,
  ProgressEvent,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionEvent,
  // Handler types
  SessionEventHandler,
  ConnectionEventHandler,
  // Options
  SSEClientOptions,
} from './types.js';

// Re-export utility constants and functions
export { TERMINAL_SESSION_STATES, isTerminalStatus } from './types.js';
