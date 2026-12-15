/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Error handling for the chat service adapter system.
 * Provides a structured error class with error codes and factory methods
 * for common error scenarios.
 *
 * @see docs/ChatServiceAdapter.design.md for the historical design.
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current milestones.
 */

import { ChatFeature, type CapabilityNotice } from './types.js';
import type { AutomationBrowserRuntime, BrowserMajorRange } from './runtime.js';
import { buildUnsupportedBrowserVersionMessage, formatBrowserMajorRange } from './runtime.js';

/**
 * Error codes for chat service adapter errors.
 * Each code represents a specific category of error that can occur
 * during chat automation.
 */
export type ChatErrorCode =
  /** A requested feature is not supported by the service */
  | 'FeatureNotSupported'
  /** A method is not implemented (abstract method called on base class) */
  | 'NotImplemented'
  /** User is not authenticated with the service */
  | 'NotAuthenticated'
  /** User's session has expired */
  | 'SessionExpired'
  /** Request was rate limited by the service */
  | 'RateLimited'
  /** A required DOM element was not found */
  | 'ElementNotFound'
  /** The live Chromium/Electron runtime fell outside the supported range */
  | 'UnsupportedBrowserVersion'
  /** Provider usage DOM/API shape drifted from the expected usage collector contract */
  | 'USAGE_DOM_DRIFT'
  /** An operation timed out */
  | 'Timeout'
  /** Page navigation failed */
  | 'NavigationFailed'
  /** Error during streaming response */
  | 'StreamingError'
  /** JavaScript error occurred on the page */
  | 'PageError'
  /** Generic service error from the chat provider */
  | 'ServiceError'
  /**
   * The account cannot use a requested capability (plan, quota, usage limit),
   * and there is nothing to fall back to. `details` carries a
   * {@link CapabilityNotice}-shaped `notice`.
   */
  | 'CapabilityUnavailable';

/**
 * Structured error class for chat service adapter errors.
 * Extends Error with an error code and optional details for debugging.
 *
 * @example
 * ```typescript
 * throw new ChatError('Timeout', 'Streaming did not complete in time', {
 *   timeout: 120000,
 *   elapsed: 125000,
 * });
 * ```
 */
export class ChatError extends Error {
  /** Error code categorizing the type of error */
  readonly code: ChatErrorCode;

  /** Additional details about the error for debugging */
  readonly details?: Record<string, unknown>;

  /**
   * Create a new ChatError.
   *
   * @param code - Error code categorizing the type of error
   * @param message - Human-readable error message
   * @param details - Optional additional details for debugging
   */
  constructor(code: ChatErrorCode, message: string, details?: Record<string, unknown>) {
    super(message);
    this.name = 'ChatError';
    this.code = code;
    this.details = details;

    // Ensure proper prototype chain for instanceof checks
    // https://www.typescriptlang.org/docs/handbook/release-notes/typescript-2-2.html#support-for-newtarget
    Object.setPrototypeOf(this, ChatError.prototype);
  }

  /**
   * Create an error for an unsupported feature.
   *
   * @param feature - The feature that is not supported
   * @returns A ChatError with code 'FeatureNotSupported'
   */
  static featureNotSupported(feature: ChatFeature): ChatError {
    return new ChatError('FeatureNotSupported', `Feature not supported: ${feature}`, { feature });
  }

  /**
   * Create an error for a not-implemented method.
   *
   * @param methodName - Name of the method that is not implemented
   * @returns A ChatError with code 'NotImplemented'
   */
  static notImplemented(methodName: string): ChatError {
    return new ChatError('NotImplemented', `Method not implemented: ${methodName}`, { methodName });
  }

  /**
   * Create an error for unauthenticated state.
   *
   * @param serviceId - Optional service identifier
   * @returns A ChatError with code 'NotAuthenticated'
   */
  static notAuthenticated(serviceId?: string): ChatError {
    const message = serviceId ? `Not authenticated with ${serviceId}` : 'Not authenticated';
    return new ChatError('NotAuthenticated', message, serviceId ? { serviceId } : undefined);
  }

  /**
   * Create an error for expired session.
   *
   * @param serviceId - Optional service identifier
   * @returns A ChatError with code 'SessionExpired'
   */
  static sessionExpired(serviceId?: string): ChatError {
    const message = serviceId ? `Session expired for ${serviceId}` : 'Session expired';
    return new ChatError('SessionExpired', message, serviceId ? { serviceId } : undefined);
  }

  /**
   * Create an error for rate limiting.
   *
   * @param retryAfterMs - Optional time in milliseconds until retry is allowed
   * @returns A ChatError with code 'RateLimited'
   */
  static rateLimited(retryAfterMs?: number): ChatError {
    const message = retryAfterMs
      ? `Rate limited, retry after ${Math.ceil(retryAfterMs / 1000)} seconds`
      : 'Rate limited';
    return new ChatError('RateLimited', message, retryAfterMs ? { retryAfterMs } : undefined);
  }

  /**
   * Create an error for a timeout.
   *
   * @param operation - Description of the operation that timed out
   * @param timeoutMs - Optional timeout value in milliseconds
   * @returns A ChatError with code 'Timeout'
   */
  static timeout(operation: string, timeoutMs?: number): ChatError {
    return new ChatError(
      'Timeout',
      `Timeout waiting for ${operation}`,
      timeoutMs ? { operation, timeoutMs } : { operation },
    );
  }

  /**
   * Create an error for a missing DOM element.
   *
   * @param selector - The selector that did not match any element
   * @param description - Optional description of what element was expected
   * @returns A ChatError with code 'ElementNotFound'
   */
  static elementNotFound(
    selector: string,
    description?: string,
    extraDetails?: Record<string, unknown>,
  ): ChatError {
    const message = description
      ? `Element not found: ${description} (${selector})`
      : `Element not found: ${selector}`;
    return new ChatError('ElementNotFound', message, { selector, description, ...extraDetails });
  }

  /**
   * Create an error for a capability the account cannot use, with nothing to
   * fall back to (e.g. Claude's "Usage limit reached").
   *
   * @param notice - What was unavailable and why
   * @returns A ChatError with code 'CapabilityUnavailable'
   */
  static capabilityUnavailable(notice: CapabilityNotice): ChatError {
    return new ChatError('CapabilityUnavailable', notice.message, { notice });
  }

  /**
   * Create an error for an unsupported live browser runtime.
   *
   * @param runtime - Detected runtime browser versions
   * @param supportedRange - Supported Chromium major range
   * @returns A ChatError with code 'UnsupportedBrowserVersion'
   */
  static unsupportedBrowserVersion(
    runtime: AutomationBrowserRuntime,
    supportedRange: BrowserMajorRange,
  ): ChatError {
    return new ChatError(
      'UnsupportedBrowserVersion',
      buildUnsupportedBrowserVersionMessage(runtime, supportedRange),
      {
        browserFamily: runtime.browserFamily,
        chromiumVersion: runtime.chromium.raw,
        chromiumMajor: runtime.chromium.major,
        electronVersion: runtime.electron?.raw,
        supportedChromiumMajorRange: formatBrowserMajorRange(supportedRange),
      },
    );
  }

  /**
   * Create an error for provider usage page/API drift.
   *
   * The usage collector must never silently return zero when the provider stops
   * exposing the expected data shape; callers depend on this typed failure to
   * avoid making account-selection decisions from fabricated limits.
   *
   * @param provider - Provider identifier
   * @param message - Human-readable drift description
   * @param details - Optional additional details for debugging
   * @returns A ChatError with code 'USAGE_DOM_DRIFT'
   */
  static usageDomDrift(
    provider: string,
    message: string,
    details?: Record<string, unknown>,
  ): ChatError {
    return new ChatError('USAGE_DOM_DRIFT', message, { provider, ...details });
  }

  /**
   * Create an error for failed navigation.
   *
   * @param url - The URL that failed to load
   * @param reason - Optional reason for the failure
   * @returns A ChatError with code 'NavigationFailed'
   */
  static navigationFailed(url: string, reason?: string): ChatError {
    const message = reason
      ? `Navigation to ${url} failed: ${reason}`
      : `Navigation to ${url} failed`;
    return new ChatError('NavigationFailed', message, { url, reason });
  }

  /**
   * Create an error for streaming failures.
   *
   * @param message - Description of the streaming error
   * @param recoverable - Whether the error is recoverable (can retry)
   * @returns A ChatError with code 'StreamingError'
   */
  static streamingError(message: string, recoverable: boolean = false): ChatError {
    return new ChatError('StreamingError', message, { recoverable });
  }

  /**
   * Create an error for page JavaScript errors.
   *
   * @param pageError - The error from the page
   * @returns A ChatError with code 'PageError'
   */
  static pageError(pageError: Error | string): ChatError {
    const message = typeof pageError === 'string' ? pageError : pageError.message;
    const stack = typeof pageError === 'string' ? undefined : pageError.stack;
    return new ChatError('PageError', `Page error: ${message}`, { originalError: message, stack });
  }

  /**
   * Create an error for service-side errors.
   *
   * @param message - Error message from the service
   * @param statusCode - Optional HTTP status code
   * @returns A ChatError with code 'ServiceError'
   */
  static serviceError(message: string, statusCode?: number): ChatError {
    return new ChatError('ServiceError', message, statusCode ? { statusCode } : undefined);
  }

  /**
   * Check if an error is a ChatError.
   *
   * @param error - The error to check
   * @returns True if the error is a ChatError
   */
  static isChatError(error: unknown): error is ChatError {
    return error instanceof ChatError;
  }

  /**
   * Check if an error is a ChatError with a specific code.
   *
   * @param error - The error to check
   * @param code - The error code to check for
   * @returns True if the error is a ChatError with the specified code
   */
  static hasCode(error: unknown, code: ChatErrorCode): boolean {
    return ChatError.isChatError(error) && error.code === code;
  }

  /**
   * Convert the error to a JSON-serializable object.
   *
   * @returns A plain object representation of the error
   */
  toJSON(): Record<string, unknown> {
    return {
      name: this.name,
      code: this.code,
      message: this.message,
      details: this.details,
      stack: this.stack,
    };
  }

  /**
   * Create a ChatError from a JSON object.
   *
   * @param json - The JSON object to convert
   * @returns A new ChatError instance
   */
  static fromJSON(json: Record<string, unknown>): ChatError {
    const code = json.code as ChatErrorCode;
    const message = json.message as string;
    const details = json.details as Record<string, unknown> | undefined;
    return new ChatError(code, message, details);
  }
}
