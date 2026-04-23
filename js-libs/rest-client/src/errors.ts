/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Error types for the Agent Harbor REST API client.
 *
 * Provides structured error handling for API operations.
 */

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
    const ErrorWithStackTrace = Error as ErrorConstructor & {
      captureStackTrace?: (target: object, constructor: NewableFunction) => void;
    };
    if (ErrorWithStackTrace.captureStackTrace) {
      ErrorWithStackTrace.captureStackTrace(this, ApiClientError);
    }
  }

  /**
   * Creates an ApiClientError from a failed fetch response.
   *
   * Attempts to parse the response body as JSON to extract error details.
   *
   * @param response - The failed fetch Response object
   * @returns ApiClientError instance
   */
  static async fromResponse(response: Response): Promise<ApiClientError> {
    let apiError: ApiError | undefined;

    try {
      apiError = (await response.json()) as ApiError;
    } catch {
      // Response body is not JSON, create a generic error
      apiError = {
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

    const ErrorWithStackTrace = Error as ErrorConstructor & {
      captureStackTrace?: (target: object, constructor: NewableFunction) => void;
    };
    if (ErrorWithStackTrace.captureStackTrace) {
      ErrorWithStackTrace.captureStackTrace(this, TimeoutError);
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

    const ErrorWithStackTrace = Error as ErrorConstructor & {
      captureStackTrace?: (target: object, constructor: NewableFunction) => void;
    };
    if (ErrorWithStackTrace.captureStackTrace) {
      ErrorWithStackTrace.captureStackTrace(this, NetworkError);
    }
  }
}
