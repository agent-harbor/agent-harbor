/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Protocol handler for `agent-harbor://` URL scheme.
 *
 * This module provides URL parsing, validation, and route generation for
 * deep links into the Agent Harbor WebUI. It implements the URL handling
 * specification from Handling-AH-URL-Scheme.md.
 *
 * Supported URL forms:
 * - `agent-harbor://task/<id>` -> Navigate to task page `/tasks/<id>`
 * - `agent-harbor://task/<id>?tui=1` -> Navigate to task page (TUI launch is future work)
 *
 * @see https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app
 */

// ============================================================================
// Constants
// ============================================================================

/**
 * The custom URL scheme registered for Agent Harbor deep links.
 */
export const PROTOCOL_SCHEME = 'agent-harbor';

/**
 * Regular expression for validating task IDs.
 *
 * Task IDs must be alphanumeric (including underscore and hyphen) and between
 * 6-128 characters in length. This supports ULID, UUID, and slug-style IDs.
 *
 * From spec: `<id>` MUST be `^[A-Za-z0-9_-]{6,128}$`
 */
export const TASK_ID_PATTERN = /^[A-Za-z0-9_-]{6,128}$/;

// ============================================================================
// Types
// ============================================================================

/**
 * Represents the type of parsed URL action.
 */
export type UrlActionType = 'task';

/**
 * Parsed representation of a task URL.
 */
export interface TaskUrlAction {
  type: 'task';
  taskId: string;
  /** Whether to also launch TUI follow view (future work) */
  launchTui: boolean;
}

/**
 * Union type for all supported URL actions.
 */
export type ParsedUrl = TaskUrlAction;

/**
 * Result of parsing an agent-harbor:// URL.
 */
export type ParseResult = { success: true; action: ParsedUrl } | { success: false; error: string };

// ============================================================================
// Validation Functions
// ============================================================================

/**
 * Validates whether a string is a valid task ID.
 *
 * Task IDs must:
 * - Be between 6-128 characters long
 * - Contain only alphanumeric characters, underscores, and hyphens
 *
 * This supports common ID formats like ULID, UUID (without hyphens), and slugs.
 *
 * @param taskId - The string to validate as a task ID
 * @returns true if the string is a valid task ID, false otherwise
 *
 * @example
 * isValidTaskId('abc123'); // true
 * isValidTaskId('01J9V5ABCD1234567890ABCD'); // true (ULID-style)
 * isValidTaskId('my-task_001'); // true
 * isValidTaskId('short'); // false (< 6 chars)
 * isValidTaskId('a'.repeat(129)); // false (> 128 chars)
 * isValidTaskId('invalid!id'); // false (contains special char)
 */
export function isValidTaskId(taskId: string): boolean {
  return TASK_ID_PATTERN.test(taskId);
}

// ============================================================================
// URL Parsing Functions
// ============================================================================

/**
 * Parses an agent-harbor:// URL and extracts the action to perform.
 *
 * This function validates the URL structure, scheme, and parameters according
 * to the specification in Handling-AH-URL-Scheme.md.
 *
 * @param url - The full URL string to parse (e.g., 'agent-harbor://task/abc123')
 * @returns A ParseResult indicating success with the parsed action, or failure with an error message
 *
 * @example
 * // Task URL
 * parseAgentHarborUrl('agent-harbor://task/abc123');
 * // { success: true, action: { type: 'task', taskId: 'abc123', launchTui: false } }
 *
 * // Task URL with TUI flag
 * parseAgentHarborUrl('agent-harbor://task/abc123?tui=1');
 * // { success: true, action: { type: 'task', taskId: 'abc123', launchTui: true } }
 *
 * // Invalid URL
 * parseAgentHarborUrl('https://example.com');
 * // { success: false, error: 'Invalid URL scheme: expected "agent-harbor", got "https"' }
 */
export function parseAgentHarborUrl(url: string): ParseResult {
  // Handle empty or invalid input
  if (!url || typeof url !== 'string') {
    return { success: false, error: 'URL is required and must be a string' };
  }

  // Trim whitespace
  const trimmedUrl = url.trim();
  if (!trimmedUrl) {
    return { success: false, error: 'URL cannot be empty' };
  }

  // Parse the URL
  let parsedUrl: URL;
  try {
    parsedUrl = new URL(trimmedUrl);
  } catch {
    return { success: false, error: `Invalid URL format: ${trimmedUrl}` };
  }

  // Validate the scheme (protocol in URL API includes the colon)
  const scheme = parsedUrl.protocol.replace(/:$/, '');
  if (scheme !== PROTOCOL_SCHEME) {
    return {
      success: false,
      error: `Invalid URL scheme: expected "${PROTOCOL_SCHEME}", got "${scheme}"`,
    };
  }

  // The hostname in agent-harbor://task/abc123 is 'task'
  // The pathname would be '/abc123'
  const host = parsedUrl.hostname;

  // Reject URLs with explicit ports or authentication
  if (parsedUrl.port) {
    return { success: false, error: 'URL must not include a port' };
  }
  if (parsedUrl.username || parsedUrl.password) {
    return { success: false, error: 'URL must not include authentication credentials' };
  }

  // Route based on the host (command type)
  switch (host) {
    case 'task':
      return parseTaskUrl(parsedUrl);

    case 'create':
      // 'create' URLs are not supported in this milestone
      return { success: false, error: 'The "create" URL type is not yet supported' };

    default:
      return { success: false, error: `Unknown URL command: "${host}"` };
  }
}

/**
 * Parses a task URL (agent-harbor://task/<id>).
 *
 * @param parsedUrl - The pre-parsed URL object
 * @returns A ParseResult for the task action
 */
function parseTaskUrl(parsedUrl: URL): ParseResult {
  // Extract task ID from pathname (e.g., '/abc123' -> 'abc123')
  // The pathname includes the leading slash
  const pathname = parsedUrl.pathname;

  // Remove leading slash and any trailing slashes
  const taskId = pathname.replace(/^\/+/, '').replace(/\/+$/, '');

  // Validate task ID is present
  if (!taskId) {
    return { success: false, error: 'Task URL must include a task ID: agent-harbor://task/<id>' };
  }

  // Check for extra path segments (reject 'task/abc123/extra')
  if (taskId.includes('/')) {
    return { success: false, error: 'Task URL must not include extra path segments' };
  }

  // Validate task ID format
  if (!isValidTaskId(taskId)) {
    return {
      success: false,
      error: `Invalid task ID "${taskId}": must be 6-128 alphanumeric characters (including _ and -)`,
    };
  }

  // Parse query parameters
  const tuiParam = parsedUrl.searchParams.get('tui');
  const launchTui = tuiParam === '1' || tuiParam === 'true';

  return {
    success: true,
    action: {
      type: 'task',
      taskId,
      launchTui,
    },
  };
}

// ============================================================================
// Route Generation Functions
// ============================================================================

/**
 * Converts a parsed URL action to a WebUI route path.
 *
 * This function takes a successfully parsed URL action and returns the
 * corresponding WebUI route that should be navigated to.
 *
 * @param action - The parsed URL action from parseAgentHarborUrl
 * @returns The WebUI route path (e.g., '/tasks/abc123')
 *
 * @example
 * const result = parseAgentHarborUrl('agent-harbor://task/abc123');
 * if (result.success) {
 *   const route = getWebuiRoute(result.action);
 *   // route === '/tasks/abc123'
 * }
 */
export function getWebuiRoute(action: ParsedUrl): string {
  // Currently only 'task' type is supported. When adding new action types,
  // use a switch statement with exhaustive checking.
  if (action.type === 'task') {
    return `/tasks/${action.taskId}`;
  }

  // This should be unreachable with current types, but provides a safety net
  // if new action types are added without updating this function.
  throw new Error(`Unknown action type: ${(action as { type: string }).type}`);
}

/**
 * Convenience function that parses a URL and returns the WebUI route directly.
 *
 * This combines parseAgentHarborUrl and getWebuiRoute for simple use cases
 * where you just need the route.
 *
 * @param url - The agent-harbor:// URL to parse
 * @returns The WebUI route path if parsing succeeds, or null if it fails
 *
 * @example
 * const route = getRouteFromUrl('agent-harbor://task/abc123');
 * // route === '/tasks/abc123'
 *
 * const invalidRoute = getRouteFromUrl('invalid://url');
 * // invalidRoute === null
 */
export function getRouteFromUrl(url: string): string | null {
  const result = parseAgentHarborUrl(url);
  if (!result.success) {
    return null;
  }
  return getWebuiRoute(result.action);
}
