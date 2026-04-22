/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Error types for the Agent Harbor REST API client.
 *
 * Provides structured error handling for API operations.
 */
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
    status;
    apiError;
    /** Error name for instanceof checks */
    name = 'ApiClientError';
    /**
     * Creates a new API client error.
     *
     * @param message - Human-readable error message
     * @param status - HTTP status code
     * @param apiError - Parsed API error response (if available)
     */
    constructor(message, status, apiError) {
        super(message);
        this.status = status;
        this.apiError = apiError;
        // Maintains proper stack trace for where error was thrown (V8 engines)
        const ErrorWithStackTrace = Error;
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
    static async fromResponse(response) {
        let apiError;
        try {
            apiError = (await response.json());
        }
        catch {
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
    isClientError() {
        return this.status >= 400 && this.status < 500;
    }
    /**
     * Returns whether this error is due to a server-side issue (5xx status).
     */
    isServerError() {
        return this.status >= 500;
    }
    /**
     * Returns whether this error includes field validation errors.
     */
    hasValidationErrors() {
        return this.apiError?.errors !== undefined && Object.keys(this.apiError.errors).length > 0;
    }
    /**
     * Gets validation errors for a specific field.
     *
     * @param field - Field name to get errors for
     * @returns Array of error messages for the field, or empty array if none
     */
    getFieldErrors(field) {
        return this.apiError?.errors?.[field] ?? [];
    }
    /**
     * Returns whether the error indicates the resource was not found.
     */
    isNotFound() {
        return this.status === 404;
    }
    /**
     * Returns whether the error indicates unauthorized access.
     */
    isUnauthorized() {
        return this.status === 401;
    }
    /**
     * Returns whether the error indicates forbidden access.
     */
    isForbidden() {
        return this.status === 403;
    }
    /**
     * Returns whether the error indicates a rate limit was exceeded.
     */
    isRateLimited() {
        return this.status === 429;
    }
    /**
     * Converts the error to a plain object for serialization.
     */
    toJSON() {
        const result = {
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
    timeoutMs;
    name = 'TimeoutError';
    /**
     * Creates a new timeout error.
     *
     * @param message - Human-readable error message
     * @param timeoutMs - The timeout duration that was exceeded
     */
    constructor(message, timeoutMs) {
        super(message);
        this.timeoutMs = timeoutMs;
        const ErrorWithStackTrace = Error;
        if (ErrorWithStackTrace.captureStackTrace) {
            ErrorWithStackTrace.captureStackTrace(this, TimeoutError);
        }
    }
}
/**
 * Error thrown when a network request fails (e.g., DNS failure, connection refused).
 */
export class NetworkError extends Error {
    name = 'NetworkError';
    /** The underlying error that caused this failure */
    underlyingError;
    /**
     * Creates a new network error.
     *
     * @param message - Human-readable error message
     * @param underlyingError - The underlying error that caused this failure
     */
    constructor(message, underlyingError = undefined) {
        super(message, underlyingError !== undefined ? { cause: underlyingError } : undefined);
        this.underlyingError = underlyingError;
        const ErrorWithStackTrace = Error;
        if (ErrorWithStackTrace.captureStackTrace) {
            ErrorWithStackTrace.captureStackTrace(this, NetworkError);
        }
    }
}
//# sourceMappingURL=errors.js.map