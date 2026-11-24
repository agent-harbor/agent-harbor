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
 * - `agent-harbor://task/<id>?tui=1` -> Navigate to task page and start the TUI
 *   follow view (TUI launch is future work; the app opens the task).
 * - `agent-harbor://task/<id>?ide=vscode|cursor|windsurf|ask[&session=<id>]` ->
 *   Open the session's workspace in an editor instead of the task page
 *   (AUL-AREQ3, `open-in-editor.ts`). The link names no host or folder: the
 *   `workspace`, `host`, `container` and `devcontainerWorkspace` that WebUIs
 *   send are ignored.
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
 *   tray's "Account limits" entry opens the app this way. This is the alias of
 *   `portal/account-limits` (Handling-AH-URL-Scheme.md decision L3).
 * - `agent-harbor://portal/<page>` -> Navigate to the portal page named by
 *   `<page>`, when it is in {@link PORTAL_PAGES} (AUL-AREQ1). Any other page,
 *   path, query, fragment or absolute route is refused with a structured reason.
 *
 * Every form accepts `?surface=app|tui` (AUL-AREQ2, decision L1). `app` (the
 * default) opens the Electron window. `tui` names the user's primary TUI
 * dashboard: with `tuiAvailable` the result's surface is `tui` and the caller
 * delivers it (`tui-delivery.ts`); without, the link opens in the app and the
 * result carries a {@link LinkNotice} so the caller can tell the user (the
 * fail-soft rule of Handling-AH-URL-Scheme.md, decision L4).
 *
 * @see https://www.electronjs.org/docs/latest/tutorial/launch-app-from-url-in-another-app
 */

import { isEditorRequest, type EditorRequest } from './open-in-editor';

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

/**
 * The shape of a portal page name: `agent-harbor://portal/<page>`. A page name
 * is only ever matched against this pattern and then looked up by exact match
 * in {@link PORTAL_PAGES}; the pattern alone never makes a route.
 */
export const PORTAL_PAGE_PATTERN = /^[a-z][a-z0-9-]{0,63}$/;

/** The WebUI route of the account limits dashboard. */
export const ACCOUNT_LIMITS_ROUTE = '/portal/account-limits';

// ============================================================================
// Portal page table
// ============================================================================

/**
 * One portal page a link may open (AUL-AREQ1).
 *
 * The table is the only source of portal routes: a link contributes a page
 * name that is looked up here and nothing else. Adding a page is a spec change
 * plus one row here plus its tests (Handling-AH-URL-Scheme.md, "Allow-list per
 * surface").
 */
export interface PortalPageEntry {
  /** The name in `agent-harbor://portal/<page>`. */
  readonly page: string;
  /** The WebUI route the app loads. Always `/portal/<page>`. */
  readonly route: string;
  /**
   * Whether the TUI dashboard shows this page. A `surface=tui` link for a page
   * it does not show, or with no primary dashboard, falls back to the app with
   * a notice. The limits page is in the TUI (AL43).
   */
  readonly tui: boolean;
}

/**
 * The portal pages a link may open. Pages not listed here are refused.
 */
export const PORTAL_PAGES: readonly PortalPageEntry[] = Object.freeze([
  { page: 'account-limits', route: ACCOUNT_LIMITS_ROUTE, tui: true },
]);

/** Lookup by exact page name. A Map, so names such as `constructor` never resolve. */
const PORTAL_PAGE_BY_NAME: ReadonlyMap<string, PortalPageEntry> = new Map(
  PORTAL_PAGES.map(entry => [entry.page, entry]),
);

/**
 * Whether a link's text names a portal page (`portal/…`) or the account-limits
 * alias. Used by the app to decide whether a refusal is worth telling the user
 * about. It matches the scheme and host only, and never a route.
 */
export function isPortalLink(url: string): boolean {
  return /^agent-harbor:\/\/(?:portal|account-limits)(?=[/?#]|$)/i.test(url.trim());
}

// ============================================================================
// Types
// ============================================================================

/**
 * Represents the type of parsed URL action.
 */
export type UrlActionType = 'task' | 'shared' | 'account-limits' | 'portal';

/**
 * Parsed representation of a task URL.
 */
export interface TaskUrlAction {
  type: 'task';
  taskId: string;
  /** Whether to also launch a TUI follow view (`tui=1`; not implemented). */
  launchTui: boolean;
  /** The feedback request to open on the task page, when given. */
  feedbackId?: string;
  /**
   * Set when the link asks for the session's workspace in an editor
   * (`ide=`), which replaces the task page (AUL-AREQ3).
   */
  editor?: { ide: EditorRequest; sessionId: string };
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
 * This is the alias of `portal/account-limits`, and keeps its own action shape
 * so that existing callers see no change.
 */
export interface AccountLimitsUrlAction {
  type: 'account-limits';
}

/**
 * Parsed representation of `agent-harbor://portal/<page>`. The page is a name
 * from {@link PORTAL_PAGES}; {@link getWebuiRoute} maps it to its route.
 */
export interface PortalUrlAction {
  type: 'portal';
  page: string;
}

/**
 * Union type for all supported URL actions.
 */
export type ParsedUrl =
  | TaskUrlAction
  | SharedSessionUrlAction
  | AccountLimitsUrlAction
  | PortalUrlAction;

/** The surface a link opens in: the Electron app, or the TUI dashboard. */
export type LinkSurface = 'app' | 'tui';

/**
 * Why a link was refused. A caller can tell the user from the code; the
 * `error` text is for the log and names what was wrong.
 */
export type LinkRefusalCode =
  /** Not a well-formed `agent-harbor://` link: scheme, port, credentials, or unparseable. */
  | 'malformed'
  /** The host is not a command this handler knows (including `fs`, which this app does not handle). */
  | 'unknown-command'
  /** A known command that is not supported in this version (`create`). */
  | 'unsupported-command'
  /** A task or shared link with no id. */
  | 'missing-id'
  /** An id that fails its allow-list after decoding. */
  | 'invalid-id'
  /** A path segment after the target that the form does not take. */
  | 'extra-segments'
  /** A query parameter other than the ones the form takes, or an empty query. */
  | 'query-not-allowed'
  /** A `#fragment`. */
  | 'fragment-not-allowed'
  /** An empty, dot, encoded or absolute segment, or a backslash, space or control character. */
  | 'redirect-shape'
  /** A portal page name that is well formed but not in {@link PORTAL_PAGES}. */
  | 'unknown-page'
  /** A portal page name that does not match {@link PORTAL_PAGE_PATTERN}. */
  | 'malformed-page'
  /** A `surface` value other than `app` or `tui`, or a repeated `surface`. */
  | 'invalid-surface'
  /** `surface=tui` together with `tui=1`. */
  | 'surface-contradiction'
  /** An `ide` value other than `vscode`, `cursor`, `windsurf` or `ask`. */
  | 'invalid-editor';

/**
 * A fail-soft notice: the link opens, but not where it asked. Never dropped:
 * the app shows `message` to the user.
 */
export interface LinkNotice {
  code: 'tui-unavailable';
  requested: 'tui';
  opened: 'app';
  message: string;
}

/** Result of a successful parse. */
export interface ParseSuccess {
  success: true;
  action: ParsedUrl;
  /** The surface the link is opened in. */
  surface: LinkSurface;
  /** Set when the link asked for another surface and was opened in `surface` instead. */
  notice?: LinkNotice;
}

/** Result of a refused link. Nothing is opened. */
export interface ParseFailure {
  success: false;
  code: LinkRefusalCode;
  error: string;
}

/** Result of parsing an agent-harbor:// URL. */
export type ParseResult = ParseSuccess | ParseFailure;

/** Options for {@link parseAgentHarborUrl}. */
export interface ParseOptions {
  /**
   * The surface used when a link does not name one (decision L2, the
   * `url-handler.default-surface` setting). Defaults to `app`.
   */
  defaultSurface?: LinkSurface;
  /**
   * Whether a primary TUI dashboard is running for this user (AUL-AREQ2, M11).
   * The caller asks the daemon's dashboard registry; the parser does not reach
   * the daemon itself. Defaults to `false`, so a `tui` request falls back to
   * the app with a notice until the caller says a dashboard is primary.
   */
  tuiAvailable?: boolean;
}

/**
 * The surface choice a link is resolved with: the default surface and whether
 * the TUI can show a target. Passed to each form's parser.
 */
interface SurfaceChoice {
  defaultSurface: LinkSurface;
  tuiAvailable: boolean;
}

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

/** Notice text for a TUI request that falls back to the app, for a portal page. */
const PORTAL_TUI_FALLBACK_MESSAGE = 'That page is only in the app for now; it was opened there.';

/** Notice text for a TUI request that falls back to the app, for a task or a shared session. */
const SESSION_TUI_FALLBACK_MESSAGE =
  'The TUI dashboard is not available in this version; the link was opened in the app.';

/**
 * Parses an agent-harbor:// URL and extracts the action to perform.
 *
 * This function validates the URL structure, scheme, and parameters according
 * to the specification in Handling-AH-URL-Scheme.md.
 *
 * @param url - The full URL string to parse (e.g., 'agent-harbor://task/abc123')
 * @param options - Surface defaults; see {@link ParseOptions}
 * @returns A ParseResult: success with the action and the surface it opens in,
 *   or a refusal with a {@link LinkRefusalCode}
 *
 * @example
 * // Task URL
 * parseAgentHarborUrl('agent-harbor://task/abc123');
 * // { success: true, action: { type: 'task', taskId: 'abc123', launchTui: false }, surface: 'app' }
 *
 * // A portal page
 * parseAgentHarborUrl('agent-harbor://portal/account-limits');
 * // { success: true, action: { type: 'portal', page: 'account-limits' }, surface: 'app' }
 *
 * // Invalid URL
 * parseAgentHarborUrl('https://example.com');
 * // { success: false, code: 'malformed', error: 'Invalid URL scheme: expected "agent-harbor", got "https"' }
 */
export function parseAgentHarborUrl(url: string, options: ParseOptions = {}): ParseResult {
  const surfaces: SurfaceChoice = {
    defaultSurface: options.defaultSurface ?? 'app',
    tuiAvailable: options.tuiAvailable ?? false,
  };

  // Handle empty or invalid input
  if (!url || typeof url !== 'string') {
    return refuse('malformed', 'URL is required and must be a string');
  }

  // Trim whitespace
  const trimmedUrl = url.trim();
  if (!trimmedUrl) {
    return refuse('malformed', 'URL cannot be empty');
  }

  // Parse the URL
  let parsedUrl: URL;
  try {
    parsedUrl = new URL(trimmedUrl);
  } catch {
    return refuse('malformed', `Invalid URL format: ${trimmedUrl}`);
  }

  // Validate the scheme (protocol in URL API includes the colon)
  const scheme = parsedUrl.protocol.replace(/:$/, '');
  if (scheme !== PROTOCOL_SCHEME) {
    return refuse(
      'malformed',
      `Invalid URL scheme: expected "${PROTOCOL_SCHEME}", got "${scheme}"`,
    );
  }

  // The hostname in agent-harbor://task/abc123 is 'task'
  // The pathname would be '/abc123'
  const host = parsedUrl.hostname;

  // Reject URLs with explicit ports or authentication
  if (parsedUrl.port) {
    return refuse('malformed', 'URL must not include a port');
  }
  if (parsedUrl.username || parsedUrl.password) {
    return refuse('malformed', 'URL must not include authentication credentials');
  }

  // The text after the host, exactly as the link wrote it. The portal forms
  // read it raw, before the URL parser normalises dot segments away.
  const afterHost = trimmedUrl.slice(trimmedUrl.indexOf('//') + 2 + host.length);

  // Route based on the host (command type)
  switch (host) {
    case 'task':
      return parseTaskUrl(parsedUrl, surfaces);

    case 'shared':
      return parseSharedSessionUrl(parsedUrl, surfaces);

    case 'portal':
      return parsePortalLink(afterHost, null, surfaces);

    case 'account-limits':
      // The alias of portal/account-limits (decision L3): the same rules, with
      // the page fixed, and the action shape of AL21.
      return parsePortalLink(afterHost, 'account-limits', surfaces);

    case 'create':
      // 'create' URLs are not supported in this milestone
      return refuse('unsupported-command', 'The "create" URL type is not yet supported');

    default:
      return refuse('unknown-command', `Unknown URL command: "${host}"`);
  }
}

/** Builds a refusal. */
function refuse(code: LinkRefusalCode, error: string): ParseFailure {
  return { success: false, code, error };
}

/**
 * Builds a success whose surface has been resolved.
 *
 * @param action - The parsed action
 * @param resolved - The surface the link opens in, with a notice when it fell back
 */
function accept(action: ParsedUrl, resolved: ResolvedSurface): ParseSuccess {
  return {
    success: true,
    action,
    surface: resolved.surface,
    ...(resolved.notice ? { notice: resolved.notice } : {}),
  };
}

/** The surface a link opens in, and the notice when it did not get the one it asked for. */
interface ResolvedSurface {
  surface: LinkSurface;
  notice?: LinkNotice;
}

/**
 * Resolves the surface of a link (AUL-AREQ2, decisions L2 and L4).
 *
 * A `tui` request opens in the TUI only when `tuiAvailable` says a primary
 * dashboard can show the target; otherwise it opens in the app with a notice.
 * The notice is never dropped: the caller shows it. No other surface is ever
 * opened, and no URL is opened. The Rust mirror of this decision is
 * `ah_link_surface::decide`; both read one fixture table.
 *
 * @param requested - The `surface` the link names, when it names one
 * @param defaultSurface - The surface used when the link names none
 * @param tuiAvailable - Whether the TUI can show this target
 * @param fallbackMessage - The notice text for a `tui` request that falls back
 */
function resolveSurface(
  requested: LinkSurface | undefined,
  defaultSurface: LinkSurface,
  tuiAvailable: boolean,
  fallbackMessage: string,
): ResolvedSurface {
  const wanted = requested ?? defaultSurface;
  if (wanted === 'app') {
    return { surface: 'app' };
  }
  if (tuiAvailable) {
    return { surface: 'tui' };
  }
  return {
    surface: 'app',
    notice: {
      code: 'tui-unavailable',
      requested: 'tui',
      opened: 'app',
      message: fallbackMessage,
    },
  };
}

/**
 * Reads the `surface` parameter of a link.
 *
 * Only `app` and `tui` are accepted, each exactly once. An absent parameter is
 * not an error; it means the default surface.
 *
 * @param params - The link's query parameters
 * @returns the requested surface, `undefined` when none was named, or a refusal
 */
function readSurfaceParam(
  params: URLSearchParams,
): { success: true; surface: LinkSurface | undefined } | ParseFailure {
  const values = params.getAll('surface');
  if (values.length === 0) {
    return { success: true, surface: undefined };
  }
  if (values.length > 1) {
    return refuse('invalid-surface', 'The surface parameter must not be repeated');
  }
  const value = values[0];
  if (value === 'app' || value === 'tui') {
    return { success: true, surface: value };
  }
  return refuse('invalid-surface', `Unknown surface "${value}": expected "app" or "tui"`);
}

/**
 * Whether the text holds a space, a control character or any other whitespace.
 * Written per character so no control-character regular expression is needed.
 */
function containsControlOrSpace(text: string): boolean {
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (code <= 0x20 || code === 0x7f || /\s/.test(ch)) {
      return true;
    }
  }
  return false;
}

/**
 * Decodes one path segment exactly once.
 *
 * @returns the decoded text, or `null` when the escapes are malformed
 */
function decodeSegment(segment: string): string | null {
  try {
    return decodeURIComponent(segment);
  } catch {
    return null;
  }
}

/**
 * Parses a portal link, `agent-harbor://portal/<page>`, or the account-limits
 * alias, from the text after its host.
 *
 * The checks run on the raw text, before the URL parser normalises it: a
 * `..` in the link is refused as such, not quietly resolved to another path.
 * A link may contain no path beyond its page (one trailing slash aside), no
 * query other than `surface`, and no fragment. The page is looked up in
 * {@link PORTAL_PAGES} by exact match; the route comes from that table.
 *
 * @param afterHost - The link's text after `agent-harbor://<host>`
 * @param fixedPage - The page the form names itself (the alias), or `null` when
 *   the link names the page
 * @param surfaces - The default surface and whether the TUI can show the page
 */
function parsePortalLink(
  afterHost: string,
  fixedPage: string | null,
  surfaces: SurfaceChoice,
): ParseResult {
  // Backslashes, whitespace and control characters have no place in a portal
  // link. The URL parser would silently strip some of them.
  if (afterHost.includes('\\') || containsControlOrSpace(afterHost)) {
    return refuse(
      'redirect-shape',
      'A portal link must not contain backslashes, whitespace or control characters',
    );
  }

  if (afterHost.includes('#')) {
    return refuse('fragment-not-allowed', 'A portal link must not include a fragment');
  }

  const queryAt = afterHost.indexOf('?');
  const pathPart = queryAt === -1 ? afterHost : afterHost.slice(0, queryAt);
  const query = queryAt === -1 ? null : afterHost.slice(queryAt + 1);

  // `pathPart` is '' or starts with '/'. One trailing slash is allowed.
  let body = pathPart.startsWith('/') ? pathPart.slice(1) : pathPart;
  if (body.endsWith('/')) {
    body = body.slice(0, -1);
  }
  const segments = body === '' ? [] : body.split('/');

  // Dot segments, empty segments and undecodable escapes are refused before
  // anything else, because each is a shape that could point at another route.
  for (const segment of segments) {
    if (segment === '') {
      return refuse('redirect-shape', 'A portal link must not contain an empty path segment');
    }
    const decoded = decodeSegment(segment);
    if (decoded === null) {
      return refuse('malformed-page', 'A portal page name has malformed percent-encoding');
    }
    if (decoded === '.' || decoded === '..') {
      return refuse('redirect-shape', 'A portal link must not contain dot segments');
    }
  }

  let page: string;
  if (fixedPage === null) {
    if (segments.length === 0) {
      return refuse(
        'malformed-page',
        'A portal link must name a page: agent-harbor://portal/<page>',
      );
    }
    if (segments.length > 1) {
      return refuse('extra-segments', 'A portal link must name one page and nothing after it');
    }
    const decoded = decodeSegment(segments[0]) ?? '';
    if (!PORTAL_PAGE_PATTERN.test(decoded)) {
      // A name that carries a separator, a scheme, a host or a control
      // character after decoding is a redirect attempt; anything else is simply
      // not a page name.
      if (/[/\\:@?#]/.test(decoded) || containsControlOrSpace(decoded)) {
        return refuse(
          'redirect-shape',
          'A portal page name must not contain a URL, a path or a host',
        );
      }
      return refuse('malformed-page', `"${decoded}" is not a valid portal page name`);
    }
    page = decoded;
  } else {
    if (segments.length > 0) {
      return refuse('extra-segments', `The ${fixedPage} link must not include a path`);
    }
    page = fixedPage;
  }

  const entry = PORTAL_PAGE_BY_NAME.get(page);
  if (!entry) {
    return refuse('unknown-page', `"${page}" is not a portal page`);
  }

  let requested: LinkSurface | undefined;
  if (query !== null) {
    if (query === '' || query.split('&').some(pair => pair === '')) {
      return refuse('query-not-allowed', 'A portal link must not carry an empty query');
    }
    const params = new URLSearchParams(query);
    for (const key of Array.from(new Set(params.keys()))) {
      if (key !== 'surface') {
        return refuse(
          'query-not-allowed',
          `A portal link accepts only the surface parameter, not "${key}"`,
        );
      }
    }
    const surface = readSurfaceParam(params);
    if (!surface.success) {
      return surface;
    }
    requested = surface.surface;
  }

  const action: ParsedUrl =
    fixedPage === 'account-limits'
      ? { type: 'account-limits' }
      : { type: 'portal', page: entry.page };
  return accept(
    action,
    resolveSurface(
      requested,
      surfaces.defaultSurface,
      surfaces.tuiAvailable && entry.tui,
      PORTAL_TUI_FALLBACK_MESSAGE,
    ),
  );
}

/**
 * Parses a task URL (agent-harbor://task/<id>).
 *
 * @param parsedUrl - The pre-parsed URL object
 * @param surfaces - The default surface and whether the TUI can show the task
 * @returns A ParseResult for the task action
 */
function parseTaskUrl(parsedUrl: URL, surfaces: SurfaceChoice): ParseResult {
  // Extract task ID from pathname (e.g., '/abc123' -> 'abc123')
  // The pathname includes the leading slash
  const pathname = parsedUrl.pathname;

  // Remove leading slash and any trailing slashes
  const rawTaskId = pathname.replace(/^\/+/, '').replace(/\/+$/, '');

  // Validate task ID is present
  if (!rawTaskId) {
    return refuse('missing-id', 'Task URL must include a task ID: agent-harbor://task/<id>');
  }

  // Check for extra path segments (reject 'task/abc123/extra'). This runs on
  // the still-encoded path so a literal `/` is a segment separator; an encoded
  // `%2F` is caught by the allow-list after decoding.
  if (rawTaskId.includes('/')) {
    return refuse('extra-segments', 'Task URL must not include extra path segments');
  }

  // Chat-history ids contain `:` and `@`, which link producers usually
  // percent-encode (`gemini%3Aalice%40example.com%3A...`). Decode exactly once;
  // a malformed escape is rejected rather than passed through.
  let taskId: string;
  try {
    taskId = decodeURIComponent(rawTaskId);
  } catch {
    return refuse('malformed', `Invalid task ID "${rawTaskId}": malformed percent-encoding`);
  }

  // Validate the decoded id against the strict allow-lists.
  if (!isValidTaskRouteId(taskId)) {
    return refuse(
      'invalid-id',
      `Invalid task ID "${taskId}": must be 6-128 alphanumeric characters (including _ and -) ` +
        'or a chat session id <provider>:<profile>:<thread>',
    );
  }

  // Parse query parameters
  const tuiParam = parsedUrl.searchParams.get('tui');
  const launchTui = tuiParam === '1' || tuiParam === 'true';

  const feedbackId = parsedUrl.searchParams.get('feedback');
  if (feedbackId !== null && !FEEDBACK_ID_PATTERN.test(feedbackId)) {
    return refuse(
      'invalid-id',
      `Invalid feedback ID "${feedbackId}": must be 1-128 URL-safe characters`,
    );
  }

  let editor: TaskUrlAction['editor'];
  const ideParam = parsedUrl.searchParams.get('ide');
  if (ideParam !== null) {
    if (!isEditorRequest(ideParam)) {
      return refuse(
        'invalid-editor',
        `Unknown editor "${ideParam}": expected vscode, cursor, windsurf or ask`,
      );
    }
    // `session` names the session when the route id is its task; it is
    // validated like the id and otherwise ignored.
    const sessionParam = parsedUrl.searchParams.get('session');
    const sessionId =
      sessionParam !== null && isValidTaskRouteId(sessionParam) ? sessionParam : taskId;
    editor = { ide: ideParam, sessionId };
  }

  const surface = readSurfaceParam(parsedUrl.searchParams);
  if (!surface.success) {
    return surface;
  }
  // tui=1 keeps its meaning: the app opens the task and starts the follow view.
  // Asking for the dashboard as well is a contradiction, so it is refused.
  if (launchTui && surface.surface === 'tui') {
    return refuse(
      'surface-contradiction',
      'surface=tui contradicts tui=1: tui=1 opens the app, surface=tui opens the dashboard',
    );
  }

  const action: TaskUrlAction = {
    type: 'task',
    taskId,
    launchTui,
    ...(feedbackId !== null ? { feedbackId } : {}),
    ...(editor ? { editor } : {}),
  };
  return accept(
    action,
    launchTui
      ? { surface: 'app' }
      : resolveSurface(
          surface.surface,
          surfaces.defaultSurface,
          surfaces.tuiAvailable,
          SESSION_TUI_FALLBACK_MESSAGE,
        ),
  );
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
 * @param surfaces - The default surface and whether the TUI can show the session
 * @returns A ParseResult for the shared-session action
 */
function parseSharedSessionUrl(parsedUrl: URL, surfaces: SurfaceChoice): ParseResult {
  const pathname = parsedUrl.pathname;
  const sessionId = pathname.replace(/^\/+/, '').replace(/\/+$/, '');

  if (!sessionId) {
    return refuse(
      'missing-id',
      'Shared-session URL must include a session ID: agent-harbor://shared/<id>?st=<token>',
    );
  }

  if (sessionId.includes('/')) {
    return refuse('extra-segments', 'Shared-session URL must not include extra path segments');
  }

  if (!isValidTaskId(sessionId)) {
    return refuse(
      'invalid-id',
      `Invalid session ID "${sessionId}": must be 6-128 alphanumeric characters (including _ and -)`,
    );
  }

  const token = parsedUrl.searchParams.get('st');
  const owner = parsedUrl.searchParams.get('owner');
  const scope = parsedUrl.searchParams.get('scope');

  const surface = readSurfaceParam(parsedUrl.searchParams);
  if (!surface.success) {
    return surface;
  }

  const action: SharedSessionUrlAction = {
    type: 'shared',
    sessionId,
    ...(token != null && token !== '' ? { token } : {}),
    ...(owner != null && owner !== '' ? { owner } : {}),
    ...(scope != null && scope !== '' ? { scope } : {}),
  };
  return accept(
    action,
    resolveSurface(
      surface.surface,
      surfaces.defaultSurface,
      surfaces.tuiAvailable,
      SESSION_TUI_FALLBACK_MESSAGE,
    ),
  );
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
 * @throws Error when a portal action names a page that is not in {@link PORTAL_PAGES}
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

  if (action.type === 'portal') {
    // The route comes from the table only. A page that is not in the table
    // has no route, and this refuses rather than building one from its name.
    const entry = PORTAL_PAGE_BY_NAME.get(action.page);
    if (!entry) {
      throw new Error(`Not a portal page: ${action.page}`);
    }
    return entry.route;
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
