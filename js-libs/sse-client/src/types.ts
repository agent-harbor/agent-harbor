/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Type definitions for the SSE client.
 *
 * These types define the events and handlers used for Server-Sent Events
 * streaming from the Agent Harbor API.
 *
 * @see https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events
 */

// =============================================================================
// Event Types
// =============================================================================

/**
 * All SSE event types that can be received from the server.
 *
 * These event types are sent as the SSE event name and are used to
 * discriminate between different event payloads.
 */
export type SSEEventType =
  | 'status'
  | 'log'
  | 'progress'
  | 'thinking'
  | 'tool_execution'
  | 'file_edit'
  | 'editor-window-focus'
  | 'session'
  | 'error'
  | 'open'
  | 'close';

/**
 * Base interface for all session events.
 */
export interface BaseSessionEvent {
  /** Event type discriminator */
  type: string;
  /** Session ID this event belongs to */
  sessionId: string;
  /** ISO 8601 timestamp */
  ts: string;
}

/**
 * Event indicating a session status change.
 */
export interface StatusEvent extends BaseSessionEvent {
  type: 'status';
  /** New status value */
  status: string;
}

/**
 * Log message event from the session.
 */
export interface LogEvent extends BaseSessionEvent {
  type: 'log';
  /** Log level (info, warn, error, debug) */
  level: string;
  /** Log message content */
  message: string;
}

/**
 * Progress update event.
 */
export interface ProgressEvent extends BaseSessionEvent {
  type: 'progress';
  /** Progress percentage (0-100) */
  progress: number;
  /** Current stage description */
  stage: string;
}

/**
 * Agent thinking/reasoning event.
 */
export interface ThinkingEvent extends BaseSessionEvent {
  type: 'thinking';
  /** The agent's thought or reasoning */
  thought: string;
}

/**
 * Tool execution event.
 *
 * Emitted when the agent executes a tool (file read, bash command, etc.).
 */
export interface ToolExecutionEvent extends BaseSessionEvent {
  type: 'tool_execution';
  /** Name of the tool being executed */
  tool_name: string;
  /** Arguments passed to the tool */
  tool_args: Record<string, unknown>;
  /** Output from the tool (if completed) */
  tool_output?: string;
  /** Status of tool execution */
  tool_status?: string;
  /** Last line of output (for streaming) */
  last_line?: string;
}

/**
 * File edit event.
 *
 * Emitted when the agent modifies a file.
 */
export interface FileEditEvent extends BaseSessionEvent {
  type: 'file_edit';
  /** Path to the edited file */
  file_path: string;
  /** Number of lines added */
  lines_added?: number;
  /** Number of lines removed */
  lines_removed?: number;
  /** Preview of the diff */
  diff_preview?: string;
}

/**
 * Discriminated union for all session event types.
 */
export type SessionEvent =
  | StatusEvent
  | LogEvent
  | ProgressEvent
  | ThinkingEvent
  | ToolExecutionEvent
  | FileEditEvent;

// =============================================================================
// Handler Types
// =============================================================================

/**
 * Handler function for session events.
 */
export type SessionEventHandler = (event: SessionEvent) => void;

/**
 * Handler function for connection events (open, close, error).
 */
export type ConnectionEventHandler = (event?: Error) => void;

// =============================================================================
// Client Options
// =============================================================================

/**
 * Options for configuring the SSE client.
 */
export interface SSEClientOptions {
  /**
   * Headers to include in the SSE connection request.
   *
   * Useful for authentication.
   */
  headers?: Record<string, string>;

  /**
   * Whether to automatically reconnect on connection loss.
   *
   * @default true
   */
  autoReconnect?: boolean;

  /**
   * Delay in milliseconds before attempting to reconnect.
   *
   * Used as the base delay for exponential backoff.
   *
   * @default 3000
   */
  reconnectDelayMs?: number;

  /**
   * Maximum number of reconnection attempts.
   *
   * After this many attempts, the client will stop trying and emit an error.
   *
   * @default 10
   */
  maxReconnectAttempts?: number;
}

// =============================================================================
// Terminal States
// =============================================================================

/**
 * Session status values that indicate the session has finished.
 *
 * When a status event with one of these values is received, the session
 * will not emit any more events.
 */
// `finished` (the work ended, resources still held) and `reclaimed` (resources
// released) are terminal too. They are the resource-axis half of the session
// taxonomy added in M3 of
// `milestones/2026-10-01-agentic-ux-improvements.milestones.org`, and they must be
// on every terminal list: a waiter that does not know them keeps waiting on a
// session that will never change again. Mirrors
// `SessionStatus::is_terminal` in `crates/ah-rest-api-contract/src/types.rs`.
// It is also the web UI's one definition of an ended session (no live agent:
// its terminal can only be watched, and plays as the recording). There is no
// `canceled`: the server spells the status `cancelled` (`rename_all =
// "lowercase"` on `Cancelled`) and never sends the other spelling.
export const TERMINAL_SESSION_STATES = new Set([
  'completed',
  'failed',
  'cancelled',
  'stopped',
  'interrupted',
  'finished',
  'reclaimed',
]);

/**
 * Checks if a session status is terminal (session has finished).
 *
 * @param status - Session status to check
 * @returns true if the status indicates the session has finished
 */
export function isTerminalStatus(status: string): boolean {
  return TERMINAL_SESSION_STATES.has(status);
}
