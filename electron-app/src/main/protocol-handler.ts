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
 * - `agent-harbor://task/<id>` -> Navigate to task page `/tasks/<id>`. `<id>` is
 *   either a coding-task id or a chat-history session id
 *   (`<provider>:<profile>:<thread>`, e.g. `gemini:alice@example.com:e169e6ce`),
 *   which the WebUI task page also serves. The id may be percent-encoded.
 * - `agent-harbor://task/<id>?tui=1` -> Navigate to task page (TUI launch is future work)
 * - `agent-harbor://task/<id>?feedback=<feedback_id>` -> Navigate to the task
 *   page with that feedback request open (`/tasks/<id>?feedback=<feedback_id>`),
 *   the route a feedback delivery link names. The Tier-1 tray opens its
 *   feedback announcements this way so they land in the app.
 * - `agent-harbor://shared/<session_id>?st=<token>` -> Navigate to the scoped
 *   read-only shared-session viewer `/shared/<session_id>?st=<token>` — the same
 *   view the web permalink `<origin>/s/<session_id>?st=<token>` resolves to
 *   (Session-Sharing M10, `Session-Sharing.md` §"Relationship to Branch/Snapshot
 *   Sharing"). This is the deep-link form of a **session** share (the live run +
 *   its conversation), distinct from a `agent-harbor://fs/branch/...` **code /
 *   branch** share which materializes filesystem state.
 * - `agent-harbor://account-limits` -> Navigate to the account limits dashboard
 *   `/portal/account-limits` (Account-Limits-Dashboard AL21). The Tier-1
 *   tray's "Account limits" entry opens the app this way.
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

/**
 * Regular expression for chat-history session ids.
 *
 * The chat-history backfill stores browser-chat conversations under
 * `<provider>:<profile>:<thread>` (see `ah chat-history backfill`), and the WebUI
 * `/tasks/<id>` page serves them next to coding tasks:
 * - `<provider>`: a lowercase service slug (`chatgpt`, `gemini`, ...);
 * - `<profile>`: an agent browser profile name, which follows the
 *   `agent-browser-profiles` rule `^[a-z0-9][a-z0-9-_@.]{0,62}$` (email-named
 *   profiles such as `alice@example.com` are allowed);
 * - `<thread>`: the service's own conversation id (UUID, hex, slug).
 *
 * Every character class is an explicit allow-list: no slash, backslash, `%`,
 * `?`, `#`, whitespace or control characters can appear, and
 * {@link isValidChatSessionId} additionally rejects `..` so a decoded id can
 * never act as a path traversal.
 */
export const CHAT_SESSION_ID_PATTERN =
  /^[a-z0-9][a-z0-9_-]{0,31}:[a-z0-9][a-z0-9_@.-]{0,62}:[A-Za-z0-9_-]{1,128}$/;

/** Feedback request ids carried by `?feedback=` (opaque, URL-safe). */
export const FEEDBACK_ID_PATTERN = /^[A-Za-z0-9_.:-]{1,128}$/;

// ============================================================================
// Types
// ============================================================================

/**
 * Represents the type of parsed URL action.
 */
export type UrlActionType = 'task' | 'shared' | 'account-limits';

/**
 * Parsed representation of a task URL.
 */
export interface TaskUrlAction {
  type: 'task';
  taskId: string;
  /** Whether to also launch TUI follow view (future work) */
  launchTui: boolean;
  /** The feedback request to open on the task page, when given. */
  feedbackId?: string;
}

/**
 * Parsed representation of a shared-session deep link
 * (`agent-harbor://shared/<session_id>?st=<token>`).
 *
 * Resolves to the scoped read-only viewer route `/shared/<session_id>`, carrying
 * the opaque capability token (`st`) and any owner/scope hints the viewer shell
 * reads. This is the deep-link form of the web permalink
 * `<origin>/s/<session_id>?st=<token>` (Session-Sharing M6/M10).
 */
export interface SharedSessionUrlAction {
  type: 'shared';
  sessionId: string;
  /** The opaque capability token (`st=`) that authorizes the scoped view. */
  token?: string;
  /** Optional owner-name hint the viewer banner reads. */
  owner?: string;
  /** Optional share-scope hint the viewer banner reads. */
  scope?: string;
}

/**
 * Parsed representation of `agent-harbor://account-limits`, the account
 * limits dashboard (`specs/Account-Limits-Dashboard.md` § Electron app).
 */
export interface AccountLimitsUrlAction {
  type: 'account-limits';
}

/** The WebUI route of the account limits dashboard. */
export const ACCOUNT_LIMITS_ROUTE = '/portal/account-limits';

/**
 * Union type for all supported URL actions.
 */
export type ParsedUrl = TaskUrlAction | SharedSessionUrlAction | AccountLimitsUrlAction;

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

/**
 * Validates whether a string is a chat-history session id
 * (`<provider>:<profile>:<thread>`, see {@link CHAT_SESSION_ID_PATTERN}).
 *
 * @example
 * isValidChatSessionId('gemini:alice@example.com:e169e6cebfe8b395'); // true
 * isValidChatSessionId('chatgpt:default:6720c1a4-7b1e-8000-a9d5-0c2f6c8e1b2a'); // true
 * isValidChatSessionId('gemini:..:abc'); // false (traversal)
 * isValidChatSessionId('gemini:a/b:abc'); // false (slash)
 */
export function isValidChatSessionId(id: string): boolean {
  return CHAT_SESSION_ID_PATTERN.test(id) && !id.includes('..');
}

/**
 * Validates an id accepted by `agent-harbor://task/<id>`: a coding-task id
 * ({@link isValidTaskId}) or a chat-history session id
 * ({@link isValidChatSessionId}). The id must already be percent-decoded.
 */
export function isValidTaskRouteId(id: string): boolean {
  return isValidTaskId(id) || isValidChatSessionId(id);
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

    case 'shared':
      return parseSharedSessionUrl(parsedUrl);

    case 'account-limits':
      // The dashboard takes no arguments; a path would be a typo or another
      // command's, so it is refused rather than ignored.
      if (parsedUrl.pathname.replace(/\/+$/, '') !== '') {
        return { success: false, error: 'Account limits URL must not include a path' };
      }
      // Nor a query or a fragment: the link opens the dashboard and nothing
      // else, so a crafted link cannot pass it parameters or mark an account.
      if (parsedUrl.search !== '' || parsedUrl.hash !== '' || /[?#]/.test(trimmedUrl)) {
        return { success: false, error: 'Account limits URL must not include a query' };
      }
      return { success: true, action: { type: 'account-limits' } };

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
  const rawTaskId = pathname.replace(/^\/+/, '').replace(/\/+$/, '');

  // Validate task ID is present
  if (!rawTaskId) {
    return { success: false, error: 'Task URL must include a task ID: agent-harbor://task/<id>' };
  }

  // Check for extra path segments (reject 'task/abc123/extra'). This runs on
  // the still-encoded path so a literal `/` is a segment separator; an encoded
  // `%2F` is caught by the allow-list after decoding.
  if (rawTaskId.includes('/')) {
    return { success: false, error: 'Task URL must not include extra path segments' };
  }

  // Chat-history ids contain `:` and `@`, which link producers usually
  // percent-encode (`gemini%3Aalice%40example.com%3A...`). Decode exactly once;
  // a malformed escape is rejected rather than passed through.
  let taskId: string;
  try {
    taskId = decodeURIComponent(rawTaskId);
  } catch {
    return { success: false, error: `Invalid task ID "${rawTaskId}": malformed percent-encoding` };
  }

  // Validate the decoded id against the strict allow-lists.
  if (!isValidTaskRouteId(taskId)) {
    return {
      success: false,
      error:
        `Invalid task ID "${taskId}": must be 6-128 alphanumeric characters (including _ and -) ` +
        'or a chat session id <provider>:<profile>:<thread>',
    };
  }

  // Parse query parameters
  const tuiParam = parsedUrl.searchParams.get('tui');
  const launchTui = tuiParam === '1' || tuiParam === 'true';

  const feedbackId = parsedUrl.searchParams.get('feedback');
  if (feedbackId !== null && !FEEDBACK_ID_PATTERN.test(feedbackId)) {
    return {
      success: false,
      error: `Invalid feedback ID "${feedbackId}": must be 1-128 URL-safe characters`,
    };
  }

  return {
    success: true,
    action: {
      type: 'task',
      taskId,
      launchTui,
      ...(feedbackId !== null ? { feedbackId } : {}),
    },
  };
}

/**
 * Parses a shared-session URL (agent-harbor://shared/<session_id>?st=<token>).
 *
 * The session id follows the same `^[A-Za-z0-9_-]{6,128}$` shape as a task id.
 * The `st` capability token and optional `owner`/`scope` hints are carried
 * through to the viewer route unchanged (the token is opaque to the handler and
 * MUST NOT be validated as a task id).
 *
 * @param parsedUrl - The pre-parsed URL object
 * @returns A ParseResult for the shared-session action
 */
function parseSharedSessionUrl(parsedUrl: URL): ParseResult {
  const pathname = parsedUrl.pathname;
  const sessionId = pathname.replace(/^\/+/, '').replace(/\/+$/, '');

  if (!sessionId) {
    return {
      success: false,
      error: 'Shared-session URL must include a session ID: agent-harbor://shared/<id>?st=<token>',
    };
  }

  if (sessionId.includes('/')) {
    return { success: false, error: 'Shared-session URL must not include extra path segments' };
  }

  if (!isValidTaskId(sessionId)) {
    return {
      success: false,
      error: `Invalid session ID "${sessionId}": must be 6-128 alphanumeric characters (including _ and -)`,
    };
  }

  const token = parsedUrl.searchParams.get('st');
  const owner = parsedUrl.searchParams.get('owner');
  const scope = parsedUrl.searchParams.get('scope');

  return {
    success: true,
    action: {
      type: 'shared',
      sessionId,
      ...(token != null && token !== '' ? { token } : {}),
      ...(owner != null && owner !== '' ? { owner } : {}),
      ...(scope != null && scope !== '' ? { scope } : {}),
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
  if (action.type === 'task') {
    // Re-encode the (decoded, validated) id as one path segment: a no-op for
    // coding-task ids, and `:`/`@` -> `%3A`/`%40` for chat-session ids, which
    // matches how the WebUI itself links to `/tasks/<id>`.
    const taskPath = `/tasks/${encodeURIComponent(action.taskId)}`;
    if (action.feedbackId) {
      return `${taskPath}?feedback=${encodeURIComponent(action.feedbackId)}`;
    }
    return taskPath;
  }

  if (action.type === 'shared') {
    // Resolve to the same scoped viewer the web permalink `<origin>/s/<id>?st=`
    // routes to. The token and owner/scope hints are preserved as query params.
    const params = new URLSearchParams();
    if (action.token != null && action.token !== '') params.set('st', action.token);
    if (action.owner != null && action.owner !== '') params.set('owner', action.owner);
    if (action.scope != null && action.scope !== '') params.set('scope', action.scope);
    const query = params.toString();
    return `/shared/${action.sessionId}${query ? `?${query}` : ''}`;
  }

  if (action.type === 'account-limits') {
    return ACCOUNT_LIMITS_ROUTE;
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
