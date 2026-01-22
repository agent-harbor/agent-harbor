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
// Terminal States
// =============================================================================
/**
 * Session status values that indicate the session has finished.
 *
 * When a status event with one of these values is received, the session
 * will not emit any more events.
 */
export const TERMINAL_SESSION_STATES = new Set(['completed', 'failed', 'cancelled', 'stopped']);
/**
 * Checks if a session status is terminal (session has finished).
 *
 * @param status - Session status to check
 * @returns true if the status indicates the session has finished
 */
export function isTerminalStatus(status) {
    return TERMINAL_SESSION_STATES.has(status);
}
//# sourceMappingURL=types.js.map