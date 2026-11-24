/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Error types for the Agent Harbor REST API client.
 *
 * Provides structured error handling for API operations.
 */

import type {
  AccountSwitchFailure,
  ContextBodyUnavailableReason,
  ContextBreakdownErrorCode,
  ContextBreakdownRefusal,
  SpendApprovalErrorCode,
  SpendNextApprover,
  SpendTopUpGap,
} from './types.js';

// =============================================================================
// API Error Types
// =============================================================================

/**
 * API error response structure.
 *
 * Follows RFC 7807 Problem Details for HTTP APIs.
 * @see https://datatracker.ietf.org/doc/html/rfc7807
 */
export interface ApiError {
  /** A URI reference identifying the problem type */
  type: string;
  /** Short, human-readable summary of the problem */
  title: string;
  /** HTTP status code */
  status: number;
  /** Human-readable explanation of the problem */
  detail: string;
  /** Field-specific validation errors */
  errors?: Record<string, string[]>;
}

/**
 * The context-breakdown refusal an error carries (REST-Service/API.md
 * § Context Breakdown, Errors): the HTTP status and, where the Problem+JSON
 * body has them, the `code` and its own fields (`reason` of a `410`,
 * `latestRequestId` of a `409`, `retryAfterSeconds` of a `429`). An error that
 * is not an `ApiClientError` (the request never got an answer) is status `0`.
 */
export function readContextBreakdownRefusal(error: unknown): ContextBreakdownRefusal {
  if (!(error instanceof ApiClientError)) return { status: 0 };
  // The body is parsed JSON, so its extra members are present at run time even
  // though `ApiError` does not name them; each is checked before it is trusted.
  const body = (error.apiError ?? {}) as unknown as Record<string, unknown>;
  const text = (key: string): string | undefined =>
    typeof body[key] === 'string' && body[key] !== '' ? (body[key] as string) : undefined;
  const refusal: ContextBreakdownRefusal = { status: error.status };
  const code = text('code');
  if (code !== undefined) refusal.code = code as ContextBreakdownErrorCode;
  const reason = text('reason');
  if (reason !== undefined) refusal.reason = reason as ContextBodyUnavailableReason;
  const latest = text('latestRequestId');
  if (latest !== undefined) refusal.latestRequestId = latest;
  const retry = body['retryAfterSeconds'];
  if (typeof retry === 'number' && Number.isFinite(retry)) refusal.retryAfterSeconds = retry;
  return refusal;
}

/**
 * The refusal or failure of `POST /api/v1/sessions/{id}/account-switch` an
 * error carries (REST-Service/API.md § Switch Session Account): the HTTP
 * status, the `409` body's `reason` (`pinned`, `no_alternate`,
 * `target_not_permitted`) and the body's `error` code (`unknown_strategy`,
 * `holder_unreachable`, ...). The refusal bodies are not Problem+JSON, so
 * the members are read from the parsed body, each checked before it is
 * trusted. An error that is not an `ApiClientError` (the request never got an
 * answer) is status `0`.
 */
export function readAccountSwitchFailure(error: unknown): AccountSwitchFailure {
  if (!(error instanceof ApiClientError)) return { status: 0 };
  const body = (error.apiError ?? {}) as unknown as Record<string, unknown>;
  const failure: AccountSwitchFailure = { status: error.status };
  const reason = body['reason'];
  if (reason === 'pinned' || reason === 'no_alternate' || reason === 'target_not_permitted') {
    failure.reason = reason;
  }
  const code = body['error'];
  if (typeof code === 'string' && code !== '') failure.code = code;
  return failure;
}

/**
 * A refused budget approval as the client reads it
 * (`POST /api/v1/sessions/{id}/approve-budget` and
 * `POST /api/v1/tasks/{taskId}/approve-budget`; specs/Spend-Circuit-Breakers.md
 * § "Authority Check and Audit Trail"): the HTTP status, and from the body
 * (`SpendApprovalErrorBody`) its `error` code, `detail`, the
 * `nextApprover` to ask and, for `spend_ancestor_top_up_required`, the
 * `topUpGaps` (each level that would trip again and its minimum top-up). An error that is
 * not an `ApiClientError` (the request never got an answer) is status `0`
 * with no code.
 */
export interface SpendApprovalRefusal {
  status: number;
  code?: SpendApprovalErrorCode;
  detail?: string;
  nextApprover?: SpendNextApprover;
  topUpGaps?: SpendTopUpGap[];
}

const TOP_UP_LEVELS: ReadonlySet<string> = new Set([
  'branch',
  'campaign',
  'role',
  'department',
  'org',
]);

/** The well-formed entries of a refusal's `topUpGaps`; the rest are dropped. */
function readTopUpGaps(value: unknown): SpendTopUpGap[] {
  if (!Array.isArray(value)) return [];
  const gaps: SpendTopUpGap[] = [];
  for (const entry of value) {
    if (!entry || typeof entry !== 'object') continue;
    const { level, unit, minimum } = entry as Record<string, unknown>;
    if (
      typeof level === 'string' &&
      TOP_UP_LEVELS.has(level) &&
      (unit === 'usd' || unit === 'tokens') &&
      typeof minimum === 'number' &&
      Number.isSafeInteger(minimum) &&
      minimum > 0
    ) {
      gaps.push({ level: level as SpendTopUpGap['level'], unit, minimum });
    }
  }
  return gaps;
}

/** Reads a budget approval's refusal from `error` ({@link SpendApprovalRefusal}). */
export function readSpendApprovalRefusal(error: unknown): SpendApprovalRefusal {
  if (!(error instanceof ApiClientError)) return { status: 0 };
  // The refusal body is `{ error, detail, nextApprover? }`, not Problem+JSON;
  // `fromResponse` keeps the parsed body, whose members are checked here
  // before they are trusted.
  const body = (error.apiError ?? {}) as unknown as Record<string, unknown>;
  const refusal: SpendApprovalRefusal = { status: error.status };
  const code = body['error'];
  if (typeof code === 'string' && code !== '') refusal.code = code;
  const detail = body['detail'];
  if (typeof detail === 'string' && detail !== '') refusal.detail = detail;
  const next = body['nextApprover'];
  if (next && typeof next === 'object') {
    const role = (next as Record<string, unknown>)['role'];
    const people = (next as Record<string, unknown>)['people'];
    if (typeof role === 'string') {
      refusal.nextApprover = {
        role,
        people: Array.isArray(people)
          ? people.filter((person): person is string => typeof person === 'string')
          : [],
      };
    }
  }
  const gaps = readTopUpGaps(body['topUpGaps']);
  if (gaps.length > 0) refusal.topUpGaps = gaps;
  return refusal;
}

/** How much of a non-JSON body is quoted back in the error detail. */
const BODY_SNIPPET_LIMIT = 120;

/** Reads a response's content type defensively (test doubles may omit headers). */
function readContentType(response: Response): string {
  try {
    return response.headers?.get('content-type') ?? '';
  } catch {
    return '';
  }
}

/**
 * Whether a response body looks like markup (HTML/XML) rather than JSON.
 *
 * Both the declared content type and the body itself are consulted: a CDN or
 * proxy fallback page frequently ships HTML with a generic or missing type.
 */
function looksLikeMarkup(contentType: string, bodyText: string): boolean {
  const type = contentType.toLowerCase();
  if (type.includes('html') || type.includes('xml')) {
    return true;
  }
  return bodyText.trimStart().startsWith('<');
}

/** Collapses a body to a single-line, length-bounded snippet for error text. */
function bodySnippet(bodyText: string): string {
  const flattened = bodyText.replace(/\s+/g, ' ').trim();
  if (flattened.length === 0) {
    return '';
  }
  return flattened.length > BODY_SNIPPET_LIMIT
    ? `${flattened.slice(0, BODY_SNIPPET_LIMIT)}…`
    : flattened;
}

/**
 * Builds an actionable detail string for a non-JSON API response.
 *
 * The wording names the deployment fault this almost always is, because the
 * raw symptom (a JSON parse failure, or a bare "Network Error") is opaque: the
 * request reached *something*, and that something was not the API.
 */
function describeNonJsonBody(response: Response, contentType: string, bodyText: string): string {
  const described = contentType || 'an unknown content type';
  const snippet = bodySnippet(bodyText);
  const where = response.url ? ` from ${response.url}` : '';
  return (
    `Expected a JSON API response${where} but received ${described} ` +
    `(HTTP ${response.status}). This usually means the request was answered by ` +
    `something in front of the API — an SPA fallback route, a CDN or proxy error ` +
    `page, or a sign-in redirect — rather than by the API itself.` +
    (snippet ? ` Body started with: ${snippet}` : '')
  );
}

/**
 * Whether an error reports that the API answered with a non-JSON body.
 *
 * Callers use this to distinguish "the deployment is serving the wrong thing at
 * this URL" from a genuine API-reported failure.
 */
export function isNonJsonResponseError(error: unknown): boolean {
  return error instanceof ApiClientError && error.apiError?.type === 'non-json-response';
}

/**
 * Custom error class for API errors.
 *
 * Wraps the API error response with additional context and provides
 * methods for error inspection.
 *
 * @example
 * ```typescript
 * try {
 *   await client.createTask(data);
 * } catch (error) {
 *   if (error instanceof ApiClientError) {
 *     console.error(`API Error: ${error.message}`);
 *     console.error(`Status: ${error.status}`);
 *     if (error.hasValidationErrors()) {
 *       console.error('Validation errors:', error.apiError?.errors);
 *     }
 *   }
 * }
 * ```
 */
export class ApiClientError extends Error {
  /** Error name for instanceof checks */
  override readonly name = 'ApiClientError';

  /**
   * Creates a new API client error.
   *
   * @param message - Human-readable error message
   * @param status - HTTP status code
   * @param apiError - Parsed API error response (if available)
   */
  constructor(
    message: string,
    public readonly status: number,
    public readonly apiError?: ApiError,
  ) {
    super(message);

    // Maintains proper stack trace for where error was thrown (V8 engines)
    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, ApiClientError);
    }
  }

  /**
   * Creates an ApiClientError from a failed fetch response.
   *
   * Attempts to parse the response body as JSON to extract error details.
   *
   * When the body is NOT JSON the error says so explicitly, naming the
   * content type and quoting the start of the body. A plain "Network Error"
   * for an HTML body hides the single most common deployment fault: something
   * in front of the API (an SPA fallback route, a CDN error page, a sign-in
   * redirect) answered instead of the API, so the caller was never talking to
   * the API at all. See {@link describeNonJsonBody}.
   *
   * @param response - The failed fetch Response object
   * @returns ApiClientError instance
   */
  static async fromResponse(response: Response): Promise<ApiClientError> {
    let apiError: ApiError | undefined;

    const contentType = readContentType(response);
    let bodyText = '';
    try {
      bodyText = await response.text();
    } catch {
      bodyText = '';
    }

    try {
      apiError = JSON.parse(bodyText) as ApiError;
    } catch {
      apiError = undefined;
    }

    if (apiError === null || typeof apiError !== 'object') {
      apiError = undefined;
    }

    if (!apiError) {
      // Response body is not JSON. Say what the server actually sent instead
      // of collapsing every non-JSON failure into "Network Error".
      apiError = looksLikeMarkup(contentType, bodyText)
        ? {
            type: 'non-json-response',
            title: 'Unexpected non-JSON response',
            status: response.status,
            detail: describeNonJsonBody(response, contentType, bodyText),
          }
        : {
            type: 'unknown',
            title: 'Network Error',
            status: response.status,
            detail: response.statusText,
          };
    }

    const message = apiError.detail
      ? `${apiError.title}: ${apiError.detail}`
      : (apiError.title ?? `HTTP ${response.status}`);

    return new ApiClientError(message, response.status, apiError);
  }

  /**
   * Creates an error for an otherwise-successful response whose body is not the
   * JSON the endpoint is contracted to return.
   *
   * Without this the failure surfaces as a bare `SyntaxError: Unexpected token
   * '<'` from `JSON.parse`, which says nothing about the request that produced
   * it. {@link isNonJsonResponseError} identifies the resulting error.
   */
  static fromNonJsonBody(response: Response, bodyText: string): ApiClientError {
    const apiError: ApiError = {
      type: 'non-json-response',
      title: 'Unexpected non-JSON response',
      status: response.status,
      detail: describeNonJsonBody(response, readContentType(response), bodyText),
    };
    return new ApiClientError(`${apiError.title}: ${apiError.detail}`, response.status, apiError);
  }

  /**
   * Returns whether this error is due to a client-side issue (4xx status).
   */
  isClientError(): boolean {
    return this.status >= 400 && this.status < 500;
  }

  /**
   * Returns whether this error is due to a server-side issue (5xx status).
   */
  isServerError(): boolean {
    return this.status >= 500;
  }

  /**
   * Returns whether this error includes field validation errors.
   */
  hasValidationErrors(): boolean {
    return this.apiError?.errors !== undefined && Object.keys(this.apiError.errors).length > 0;
  }

  /**
   * Gets validation errors for a specific field.
   *
   * @param field - Field name to get errors for
   * @returns Array of error messages for the field, or empty array if none
   */
  getFieldErrors(field: string): string[] {
    return this.apiError?.errors?.[field] ?? [];
  }

  /**
   * Returns whether the error indicates the resource was not found.
   */
  isNotFound(): boolean {
    return this.status === 404;
  }

  /**
   * Returns whether the error indicates unauthorized access.
   */
  isUnauthorized(): boolean {
    return this.status === 401;
  }

  /**
   * Returns whether the error indicates forbidden access.
   */
  isForbidden(): boolean {
    return this.status === 403;
  }

  /**
   * Returns whether the error indicates a rate limit was exceeded.
   */
  isRateLimited(): boolean {
    return this.status === 429;
  }

  /**
   * Converts the error to a plain object for serialization.
   */
  toJSON(): {
    name: string;
    message: string;
    status: number;
    apiError?: ApiError;
  } {
    const result: {
      name: string;
      message: string;
      status: number;
      apiError?: ApiError;
    } = {
      name: this.name,
      message: this.message,
      status: this.status,
    };
    if (this.apiError !== undefined) {
      result.apiError = this.apiError;
    }
    return result;
  }
}

/**
 * Error thrown when a network request times out.
 */
export class TimeoutError extends Error {
  override readonly name = 'TimeoutError';

  /**
   * Creates a new timeout error.
   *
   * @param message - Human-readable error message
   * @param timeoutMs - The timeout duration that was exceeded
   */
  constructor(
    message: string,
    public readonly timeoutMs: number,
  ) {
    super(message);

    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, TimeoutError);
    }
  }
}

/**
 * Error thrown when a network request fails (e.g., DNS failure, connection refused).
 */
export class NetworkError extends Error {
  override readonly name = 'NetworkError';

  /** The underlying error that caused this failure */
  readonly underlyingError: Error | undefined;

  /**
   * Creates a new network error.
   *
   * @param message - Human-readable error message
   * @param underlyingError - The underlying error that caused this failure
   */
  constructor(message: string, underlyingError: Error | undefined = undefined) {
    super(message, underlyingError !== undefined ? { cause: underlyingError } : undefined);
    this.underlyingError = underlyingError;

    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, NetworkError);
    }
  }
}

/**
 * A delivery the server answered with `200 { accepted: false, ... }`: the
 * request was well-formed but the answer did not reach the agent (a native
 * TUI session with no recorder to take it, a question no longer held, an
 * answer the recorder could not drive). It is a failure, never a success:
 * the caller shows the server's `message` and keeps the answer for a retry
 * (specs/Agent-Question-Automation.md § Human Fallback; the WebUI's
 * FB-6 "Not sent: <reason>").
 */
export class AnswerNotAcceptedError extends Error {
  override readonly name = 'AnswerNotAcceptedError';

  constructor(
    message: string,
    /** The server's machine-readable reason (`reason`, else `stopReason`); absent when it sent none. */
    public readonly reason: string | undefined,
    /** The response body as the server sent it. */
    public readonly body: Record<string, unknown>,
  ) {
    super(message);
    if (Error.captureStackTrace) {
      Error.captureStackTrace(this, AnswerNotAcceptedError);
    }
  }
}

/**
 * Throws {@link AnswerNotAcceptedError} when a 2xx delivery body says
 * `accepted: false`; any other body (no `accepted` field, `accepted: true`,
 * no body) is a delivery the server took. The message is the server's
 * `message` (or `detail`), else a sentence naming the reason.
 */
export function assertDeliveryAccepted(body: unknown, what = 'The answer'): void {
  if (body === null || typeof body !== 'object') return;
  const record = body as Record<string, unknown>;
  if (record['accepted'] !== false) return;
  const text = (key: string) => {
    const value = record[key];
    return typeof value === 'string' && value.trim() !== '' ? value.trim() : undefined;
  };
  const reason = text('reason') ?? text('stopReason');
  const said = text('message') ?? text('detail');
  const message =
    said ??
    (reason
      ? `${what} was not accepted (${reason.replace(/_/g, ' ')}).`
      : `${what} was not accepted by the server.`);
  throw new AnswerNotAcceptedError(message, reason, record);
}
